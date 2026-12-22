//! This PC's login to the service: where its tokens are kept, and how a call gets a fresh access
//! token. The tokens go in the OS keychain, or where there's none (WSL, a server) in a file only
//! the user can read; which one was chosen at login is noted in the client's folder (`Login`).
//!
//! The service replaces the refresh token at each use, and logs a login out if an old one comes
//! back more than 30 seconds after it was replaced. So a refresh takes one file lock shared by
//! every `taskman remote` on this PC, reads the stored tokens again under it, and writes the new
//! pair back before letting go: a long attach and a second terminal never send an old one. Saving
//! a login and forgetting one take the same lock, so neither lands in the middle of a refresh.

use super::api::{OAuthError, Secret, Tokens};
use super::client::{self, Answer, Body, Client, Missed, Request};
use super::{Failure, exit};
use crate::keychain::{Keychain, Reach};
use crate::{proc, store, token_file, untrusted, util};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The file the tokens are saved in where there's no keychain, and the start of the keychain
/// item's name (`item_name`).
pub const ITEM: &str = "remote";

/// What to do about a login that can't be read, after the message: not said inside a logout,
/// which is what it says to run (`without_advice`).
pub const AGAIN: &str = ": run `taskman remote logout`, then log in again";

/// What to do with no login, or no service set.
pub const LOG_IN: &str = ": run `taskman remote login`";

/// `message` without `AGAIN` or `LOG_IN`, for a logout.
pub fn without_advice(message: &str) -> &str {
    message.strip_suffix(AGAIN).or_else(|| message.strip_suffix(LOG_IN)).unwrap_or(message)
}

/// The keychain item the login of the client's folder `dir` keeps its tokens in: `remote-` and 12
/// hex digits of a hash of the config folder, as the system resolves it, so each profile has its
/// own (`TASKMAN_CONFIG`, `XDG_CONFIG_HOME`, another HOME): a login in one would otherwise replace
/// another's tokens, and purging one would delete another's login. The same however the folder is
/// spelled (through a link, with `..`, relative), as the item can only be found again by it; a
/// folder the system can't resolve has none, rather than one another could share.
pub fn item_name(dir: &Path) -> Result<String, Failure> {
    let config = match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let config = std::fs::canonicalize(config).map_err(|e| {
        Failure::from(format!(
            "couldn't find the config folder {} to name this PC's login in the keychain: {e}",
            store::tilde(config)
        ))
    })?;
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(config.as_os_str().as_encoded_bytes());
    let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
    Ok(format!("{ITEM}-{hex}"))
}

/// The file in the client's folder that says where the tokens are.
const LOGIN_FILE: &str = "login.json";

/// The lock every refresh, save and forget on this PC takes.
const LOCK_FILE: &str = "refresh.lock";

/// What to do about a client folder that's refused (a link, a file, another user's).
pub const MOVE_AWAY: &str = "move it out of the way, then try again";

/// The lock a login holds while it waits for the code to be approved, and a logout takes first:
/// never waited for, as an approval can take minutes.
const LOGIN_LOCK: &str = "login.lock";

/// The files the login keeps in the client's folder: the note, the tokens where there's no
/// keychain, and the locks. `ssh::FILES` are the key's.
pub const FILES: [&str; 4] = [LOGIN_FILE, ITEM, LOCK_FILE, LOGIN_LOCK];

/// An access token with less than this left is refreshed before it's used, so it can't run out
/// on the way.
const MARGIN_SECONDS: i64 = 60;

/// How long a refresh waits for another process's to finish: long enough for a keychain to be
/// unlocked in its own window.
const LOCK_WAIT: Duration = Duration::from_secs(90);

/// The client's own folder, beside config.json: the login, its lock, and (`ssh`) the PC's key,
/// the box's certificate and host keys and the ssh config. The user's alone.
pub fn dir() -> PathBuf {
    store::config_path().parent().unwrap_or(Path::new(".")).join("remote")
}

/// Whether a login is or was kept in `dir`: its note is there, or a lock, which outlasts it. The
/// tokens' file is left out, as its name could be anyone's.
pub fn been_in(dir: &Path) -> bool {
    [LOGIN_FILE, LOCK_FILE, LOGIN_LOCK].iter().any(|f| dir.join(f).exists())
}

/// The files in `dir` by names the client writes, when nothing shows the client has been there: the
/// user's own, which a login would replace and a logout delete. Every login takes a lock first, and
/// the lock files stay, so they tell its leftovers apart whatever it was stopped at; a login's note
/// or a key with the client's comment does too, should the locks be gone.
pub fn anothers_files(dir: &Path) -> Vec<PathBuf> {
    // Looked for before the locks: a login running alongside makes its lock first, so whatever is
    // seen of it here, its lock is seen after.
    let names = FILES.iter().chain(&super::ssh::FILES);
    let there: Vec<PathBuf> =
        names.map(|f| dir.join(f)).filter(|p| std::fs::symlink_metadata(p).is_ok()).collect();
    let locked = [LOCK_FILE, LOGIN_LOCK].iter().any(|f| dir.join(f).exists());
    if locked || matches!(Login::read(dir), Ok(Some(_))) || super::ssh::made_key(dir) {
        return Vec::new();
    }
    there
}

/// The names of the files in `dir` that are the user's own (`anothers_files`). None through a link,
/// or in a folder of another user's: the locks refuse those, saying so.
pub fn others_files(dir: &Path) -> Vec<String> {
    if token_file::check_dir(dir, MOVE_AWAY).is_err() {
        return Vec::new();
    }
    let name = |p: PathBuf| Some(p.file_name()?.to_string_lossy().into_owned());
    anothers_files(dir).into_iter().filter_map(name).collect()
}

/// Why the client doesn't use `dir`, if files there are the user's own.
pub fn not_ours(dir: &Path) -> Option<Failure> {
    let others = others_files(dir);
    (!others.is_empty()).then(|| {
        Failure::from(format!(
            "{} holds files that aren't taskman's, by names it would use: {}. Move them out of the \
             way, then try again",
            store::tilde(dir),
            others.join(", ")
        ))
    })
}

pub fn not_logged_in() -> Failure {
    Failure::new(exit::NOT_LOGGED_IN, format!("this PC isn't logged in{LOG_IN}"))
}

/// The tokens as kept: both, and when the access token runs out (unix seconds).
#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Stored {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    /// How long the access token lasted as the service sent it (`expires_in`); 0 when it isn't
    /// noted.
    #[serde(default)]
    lasts: i64,
    /// The address of the service they're from, saved in one go with them: `login.json` is a file
    /// of its own, which a save stopped part-way leaves beside another login's tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service: Option<String>,
}

/// Without the tokens.
impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored").field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl Stored {
    fn from(t: &Tokens, service: Option<&str>, now: i64) -> Self {
        Self {
            access_token: t.access_token.expose().to_string(),
            refresh_token: t.refresh_token.expose().to_string(),
            expires_at: now.saturating_add(i64::try_from(t.expires_in).unwrap_or(i64::MAX)),
            lasts: i64::try_from(t.expires_in).unwrap_or(i64::MAX),
            service: service.map(str::to_string),
        }
    }

    fn fresh(&self, now: i64) -> bool {
        self.expires_at - now > MARGIN_SECONDS
    }
}

/// Where the tokens are kept.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kept {
    Keychain,
    File,
}

/// What `login.json` says.
#[derive(Debug, Deserialize, Serialize)]
struct LoginFile {
    tokens: Kept,
    /// The address of the service it's a login to (`Client::service`), the only one its tokens
    /// are sent to. Without one, only a logout uses the login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service: Option<String>,
    /// The service's whole address, for `login` to offer when config.json has lost it; none when
    /// it's the same as `service`, having no path. For that only: `service` is what's checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

/// This PC's login, as far as the client's folder `dir` holds one.
pub struct Login {
    dir: PathBuf,
    kept: Kept,
    service: Option<String>,
    url: Option<String>,
    keychain: Keychain,
}

impl Login {
    /// The login noted in `dir`, if there is one.
    pub fn read(dir: &Path) -> Result<Option<Self>, Failure> {
        let path = dir.join(LOGIN_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("couldn't read {}: {e}", store::tilde(&path)).into()),
        };
        let file: LoginFile = serde_json::from_str(&text)
            .map_err(|_| format!("couldn't read {}{AGAIN}", store::tilde(&path)))?;
        Ok(Some(Self { service: file.service, url: file.url, ..Self::new(dir, file.tokens) }))
    }

    /// The login noted in `dir`, if there is one, for calls to the service at `address` (`check`).
    pub fn to(dir: &Path, address: &str) -> Result<Option<Self>, Failure> {
        // A file of the user's by the note's name isn't a login to log out of.
        let read = Self::read(dir).map_err(|f| not_ours(dir).unwrap_or(f))?;
        let Some(login) = read else { return Ok(None) };
        login.check(address)?;
        Ok(Some(login))
    }

    /// The address of the service this is a login to, for messages, if it's noted.
    pub fn service(&self) -> Option<String> {
        self.service.as_deref().map(untrusted::line)
    }

    /// Whether this is a login to another service than the one at `address`, as far as is noted.
    pub fn is_elsewhere(&self, address: &str) -> bool {
        self.service.as_deref().is_some_and(|s| s != address)
    }

    /// Refuses a login to another service than the one at `address`, and one that doesn't say:
    /// its tokens could be any service's.
    pub fn check(&self, address: &str) -> Result<(), Failure> {
        let why = match self.service() {
            Some(_) if !self.is_elsewhere(address) => return Ok(()),
            Some(own) => format!("this PC is logged in to {own}, and remote_url names {address}"),
            None => "this PC's login doesn't say which service it's to".to_string(),
        };
        Err(Failure::new(
            exit::NOT_LOGGED_IN,
            format!("{why}: run `taskman remote logout`, then `taskman remote login`"),
        ))
    }

    /// A login in `dir` keeping its tokens as `kept`, not yet saved.
    pub fn new(dir: &Path, kept: Kept) -> Self {
        Self { dir: dir.to_path_buf(), kept, service: None, url: None, keychain: Keychain::os() }
    }

    /// This login as one to the service at `address`.
    pub fn at(self, address: &str) -> Self {
        Self { service: Some(address.to_string()), ..self }
    }

    /// This login as one whose service is reached at `url`, its path with it.
    pub fn reached_at(self, url: &str) -> Self {
        let url = Some(url.to_string()).filter(|u| self.service.as_ref() != Some(u));
        Self { url, ..self }
    }

    /// The service's whole address, if it's noted: `service`'s with its path.
    pub fn url(&self) -> Option<String> {
        let own = self.service()?;
        let url = self.url.as_deref().map(untrusted::line);
        Some(url.filter(|u| super::login::address(u) == own).unwrap_or(own))
    }

    /// Where a new login on this PC keeps its tokens: the keychain if there's one. Runs a
    /// program.
    pub fn choose() -> Kept {
        if Keychain::os().probe() { Kept::Keychain } else { Kept::File }
    }

    /// Notes where `tokens` go, then saves them, under the lock (which makes the folder, the user's
    /// alone, whichever way the tokens are kept).
    #[cfg(test)]
    pub fn save(&self, tokens: &Tokens) -> Result<(), Failure> {
        let lock = lock(&self.dir)?;
        self.save_locked(tokens, &lock)
    }

    /// `save`, for a caller holding the lock (`hold`). The note goes first, so that wherever a save
    /// stops, a logout and a purge find the tokens by it; and whatever was kept there goes before
    /// it, so that it never vouches for another login's tokens.
    pub fn save_locked(&self, tokens: &Tokens, held: &RefreshLock) -> Result<(), Failure> {
        held.check(&self.dir);
        let unsaved = |e: String| Failure::from(format!("couldn't save the login: {e}"));
        let before = match self.kept {
            Kept::File => true,
            // One that can't say may hold another login's, which this note would name as its own.
            Kept::Keychain => self
                .keychain
                .find(&item_name(&self.dir)?)
                .map_err(|e| {
                    unsaved(format!(
                        "{} Unlock your {}, then run `taskman remote login` again",
                        util::sentence(&e),
                        self.keychain.label()
                    ))
                })?
                .is_some(),
        };
        if before {
            self.forget_files().map_err(|f| unsaved(f.message))?;
        }
        let note =
            LoginFile { tokens: self.kept, service: self.service.clone(), url: self.url.clone() };
        let note = serde_json::to_vec(&note).unwrap_or_default();
        store::write_atomic(&self.dir.join(LOGIN_FILE), &note)
            .map_err(|e| unsaved(e.to_string()))?;
        let stored = Stored::from(tokens, self.service.as_deref(), util::now());
        self.store(&stored).map_err(|f| match self.forget_tokens() {
            Ok(()) => {
                let _ = remove(&self.dir.join(LOGIN_FILE));
                f
            }
            Err(_) => Failure::from(format!(
                "{} Part of it may be in {}: run `taskman remote logout` before you log in again",
                util::sentence(&f.message),
                self.place()
            )),
        })
    }

    /// Forgets the tokens and the note, under the lock; what's already gone is fine.
    #[cfg(test)]
    pub fn forget(&self) -> Result<(), Failure> {
        // Nothing to forget, and no folder to make for the lock.
        if !self.dir.exists() {
            return Ok(());
        }
        let lock = lock(&self.dir)?;
        self.forget_locked(&lock)
    }

    /// `forget`, for a caller holding the lock: the note and what a save stopped part-way left go
    /// whatever happens to the tokens; a keychain item that can't be deleted says how to by hand.
    pub fn forget_locked(&self, held: &RefreshLock) -> Result<(), Failure> {
        held.check(&self.dir);
        self.forget_files()
    }

    fn forget_files(&self) -> Result<(), Failure> {
        let deleted = self.forget_tokens();
        remove(&self.dir.join(LOGIN_FILE))?;
        deleted
    }

    fn forget_tokens(&self) -> Result<(), Failure> {
        token_file::remove_leftovers(&self.dir, ITEM);
        match self.kept {
            Kept::Keychain => item_name(&self.dir).and_then(|item| {
                self.keychain.delete(&item).map_err(|e| {
                    Failure::from(format!(
                        "{} Delete it by hand with: {}",
                        util::sentence(&e),
                        self.keychain.delete_command(&item)
                    ))
                })
            }),
            Kept::File => remove(&self.dir.join(ITEM)),
        }
    }

    /// Where the tokens are, for messages.
    pub fn place(&self) -> String {
        match self.kept {
            Kept::Keychain => format!("your {}", self.keychain.label()),
            Kept::File => store::tilde(&self.dir.join(ITEM)),
        }
    }

    /// The stored tokens, refused unless they're from the service this is a login to.
    fn load(&self) -> Result<Stored, Failure> {
        self.stored().and_then(|s| self.own(s))
    }

    /// `stored`, if they're from the service this is a login to: they're sent to no other.
    fn own(&self, stored: Stored) -> Result<Stored, Failure> {
        if stored.service == self.service {
            return Ok(stored);
        }
        let whose = match &stored.service {
            Some(s) => format!("is to {}", untrusted::line(s)),
            None => "doesn't say which service it's to".to_string(),
        };
        Err(format!("the login saved in {} {whose}{AGAIN}", self.place()).into())
    }

    /// The stored tokens, whichever service they're from. None stored is not logged in; a keychain that says it can't be read
    /// (locked, its prompt cancelled, not there over ssh) says so, as logging in again wouldn't
    /// help, and so do tokens that aren't what taskman saves. Linux's secret-tool can't tell a
    /// dismissed prompt from no item, so that message names both.
    fn stored(&self) -> Result<Stored, Failure> {
        let text = match self.kept {
            Kept::Keychain => self
                .keychain
                .find(&item_name(&self.dir)?)
                .map_err(Failure::from)?
                .ok_or_else(|| {
                    Failure::new(
                        exit::NOT_LOGGED_IN,
                        format!(
                            "no login found in your {}: if it's locked, unlock it and try again; \
                             otherwise run `taskman remote login`",
                            self.keychain.label()
                        ),
                    )
                })?,
            Kept::File => read_private(&self.dir.join(ITEM))?,
        };
        serde_json::from_str(text.trim()).map_err(|_| {
            Failure::from(format!(
                "the login saved in {} isn't one taskman can read{AGAIN}",
                self.place()
            ))
        })
    }

    /// Why the login's tokens can't be read, if they can't: a save stopped part-way leaves a note
    /// without any.
    pub fn unread(&self) -> Option<Failure> {
        self.load().err()
    }

    /// Whether a load that found no tokens means none are saved (`Keychain::none_is_sure`).
    fn none_is_sure(&self) -> bool {
        self.kept == Kept::File || self.keychain.none_is_sure()
    }

    fn store(&self, s: &Stored) -> Result<(), Failure> {
        let text = serde_json::to_string(s).unwrap_or_default();
        match self.kept {
            Kept::Keychain => self.keychain.store(&item_name(&self.dir)?, &text),
            Kept::File => token_file::store_in(&self.dir, ITEM, &text),
        }
        .map_err(|e| Failure::from(format!("couldn't save the login: {e}")))
    }

    /// Moves the saved access token's end to `left` seconds from now, as one saved a while ago.
    #[cfg(test)]
    pub fn runs_out_in(&self, left: i64) {
        let mut stored = self.stored().unwrap();
        stored.expires_at = util::now() + left;
        self.store(&stored).unwrap();
    }

    /// The access and refresh tokens saved.
    #[cfg(test)]
    pub fn tokens(&self) -> Result<(Secret, Secret), Failure> {
        let s = self.stored()?;
        Ok((Secret::new(s.access_token), Secret::new(s.refresh_token)))
    }
}

/// What `taskman uninstall --purge` does about the keychain item of the login in `dir`, this
/// profile's only (`item_name`).
#[derive(Debug, PartialEq)]
pub enum PurgeItem {
    /// The note says the tokens are there: delete it.
    Delete(String),
    /// The folder doesn't say: delete it if it's there (`look_for`). `unsure` when it couldn't be
    /// read (a link, through which nothing is read, or a note that can't be read), so that none
    /// found may be a keychain that couldn't tell, rather than a login that isn't there.
    LookFor { name: String, unsure: bool },
}

/// `PurgeItem` for `dir`: none when there's no folder, its note says a file, or there's no note
/// and no ssh key, which is a profile that logged out (the key is made before a login is approved
/// and deleted at logout), so an unreachable keychain doesn't fail its purge.
pub fn purge_item(dir: &Path) -> Result<Option<PurgeItem>, Failure> {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return Ok(None) };
    let name = item_name(dir)?;
    if meta.file_type().is_symlink() {
        return Ok(Some(PurgeItem::LookFor { name, unsure: true }));
    }
    Ok(match Login::read(dir) {
        Ok(None) if !super::ssh::has_key(dir) => None,
        Ok(None) => Some(PurgeItem::LookFor { name, unsure: false }),
        Ok(Some(login)) if login.kept == Kept::File => None,
        Ok(Some(_)) => Some(PurgeItem::Delete(name)),
        Err(_) => Some(PurgeItem::LookFor { name, unsure: true }),
    })
}

/// Whether `keychain` has item `name` (`PurgeItem::LookFor`).
#[derive(Debug, PartialEq)]
pub enum Found {
    /// There, or the keychain couldn't say: deleting it is the way to be sure.
    Yes,
    /// Not there, as far as the keychain says. secret-tool says the same for a dismissed unlock
    /// prompt (`Keychain::none_is_sure`), which matters only where the folder couldn't be read
    /// (`PurgeItem::LookFor`'s `unsure`).
    No,
    /// The keychain's program is installed, but no keychain answers it.
    Unreachable,
    /// The keychain's program isn't installed, so nothing could be looked for: a login can have
    /// been kept there only while it was.
    NoProgram,
}

/// Looks for item `name` in `keychain`.
pub fn look_for(keychain: &Keychain, name: &str) -> Found {
    match keychain.reach() {
        Reach::Missing => return Found::NoProgram,
        Reach::Silent => return Found::Unreachable,
        Reach::Answers => {}
    }
    match keychain.find(name) {
        Ok(None) => Found::No,
        Ok(Some(_)) | Err(_) => Found::Yes,
    }
}

/// Whether `keychain` says it has item `name`. One that can't say has none, for a caller with
/// nothing that points to a login there.
pub fn has_item(keychain: &Keychain, name: &str) -> bool {
    keychain.reach() == Reach::Answers && matches!(keychain.find(name), Ok(Some(_)))
}

/// Forgets tokens in `dir` that no note names: the token file and what a save left and, with this
/// PC's key still there (a logout deletes it), the keychain's item. Whether there were any, and
/// each failure.
pub fn forget_unnoted(dir: &Path, held: &RefreshLock) -> (bool, Vec<Failure>) {
    token_file::remove_leftovers(dir, ITEM);
    let mut kept = Vec::new();
    if std::fs::symlink_metadata(dir.join(ITEM)).is_ok() {
        kept.push(Kept::File);
    }
    if super::ssh::has_key(dir) && item_name(dir).is_ok_and(|n| has_item(&Keychain::os(), &n)) {
        kept.push(Kept::Keychain);
    }
    let forget = |k: &Kept| Login::new(dir, *k).forget_locked(held).err();
    (!kept.is_empty(), kept.iter().filter_map(forget).collect())
}

/// Forgets whatever login `dir` may hold, when its note can't be read: the token file, the
/// keychain item where there's a keychain (or says how to delete it where one doesn't answer;
/// where none is installed, no login was kept in one), what a save left, and the note. Each
/// failure is returned; what's already gone is fine.
pub fn forget_whatever(dir: &Path, held: &RefreshLock) -> Vec<Failure> {
    let mut failed = Vec::new();
    failed.extend(Login::new(dir, Kept::File).forget_locked(held).err());
    let keychain = Keychain::os();
    match keychain.reach() {
        Reach::Answers => failed.extend(Login::new(dir, Kept::Keychain).forget_locked(held).err()),
        Reach::Silent => failed.push(match item_name(dir) {
            Ok(item) => Failure::from(format!(
                "your {} couldn't be reached: if the login was kept there, delete it with: {}",
                keychain.label(),
                keychain.delete_command(&item)
            )),
            Err(f) => f,
        }),
        Reach::Missing => {}
    }
    failed
}

/// The lock every refresh, save and forget takes, for a caller that reads, then saves or forgets,
/// with nothing landing between (`Login::save_locked`, `Login::forget_locked`,
/// `Session::sign_out`).
pub fn hold(dir: &Path) -> Result<RefreshLock, Failure> {
    lock(dir)
}

/// `hold`, failing with `busy` if another holds it too long.
pub fn hold_or(dir: &Path, busy: &str) -> Result<RefreshLock, Failure> {
    take(dir, LOCK_FILE, LOCK_WAIT, busy).map(|lock| RefreshLock { lock })
}

/// The login's own lock, never waited for: a login holds it while the code waits for approval,
/// which can take minutes, and a logout while it tells the service, so a second login or logout
/// meanwhile says so at once rather than wait or take the key from under it.
pub fn login_lock(dir: &Path) -> Result<LoginLock, Failure> {
    let busy = "another `taskman remote` login or logout is running: finish or stop it first";
    take(dir, LOGIN_LOCK, Duration::ZERO, busy).map(|lock| LoginLock { _held: lock })
}

fn remove(path: &Path) -> Result<(), Failure> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("couldn't delete {}: {e}", store::tilde(path)).into())
        }
        _ => Ok(()),
    }
}

/// The token file, read without following a link. Missing is not logged in.
fn read_private(path: &Path) -> Result<String, Failure> {
    use std::io::Read;
    let opened = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path);
    let mut text = String::new();
    match opened.and_then(|mut f| f.read_to_string(&mut text)) {
        Ok(_) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_logged_in()),
        Err(e) => Err(format!("couldn't read the login from {}: {e}", store::tilde(path)).into()),
    }
}

/// Calls to the service as this PC's login.
pub struct Session<'a> {
    pub client: &'a Client,
    pub login: Login,
    renewals: Renewals,
}

/// How a session's renewals of the login went since one was last saved.
#[derive(Default)]
struct Renewals {
    /// Whether one may have reached the service, which may have renewed the login and spent the
    /// stored token: only another within the service's grace keeps the login, and a failure says
    /// it may have ended.
    taken: Cell<bool>,
    /// Whether the user was told one is tried again.
    told: Cell<bool>,
    /// The refresh token last sent. Another stored since is a pair another process saved.
    sent: RefCell<Option<Secret>>,
    /// None ahead of need before this, as the last one failed or the service asked for a pause.
    rest: Cell<Option<Instant>>,
}

/// How long after one failed a renewal ahead of need isn't tried again, unless the service asks
/// for longer.
const REST: Duration = Duration::from_secs(10);

/// The longest pause taken from the service: a `Retry-After` past any clock is no time at all.
const REST_MOST: Duration = Duration::from_secs(3600);

impl Renewals {
    /// One may have reached the service. A signal that ends the command between the tries, with
    /// none held, says so too.
    fn may_be_taken(&self) {
        self.taken.set(true);
        proc::say_if_ended(ENDED);
    }

    /// The stored pair is `stored`. Where it isn't the one last sent, another process renewed the
    /// login and saved it, which stands as one of this process's would.
    fn stored(&self, stored: &Stored) {
        if self.sent.borrow().as_ref().is_some_and(|s| s.expose() != stored.refresh_token) {
            self.sent.take();
            self.saved();
        }
    }

    /// One was saved: whatever an earlier try may have renewed is spent, and this pair stands.
    fn saved(&self) {
        self.taken.set(false);
        self.told.set(false);
        proc::say_if_ended("");
    }

    /// One ahead of need failed as `failed`: whether the call can go on with the token it has, good
    /// for now. Not once one may have reached the service, as the token may be spent, nor when the
    /// login has ended or the call's time is up. Another such waits a while, as the service asked.
    fn can_wait(&self, failed: &Called) -> bool {
        let after = match failed {
            Called::Late(_) => return false,
            Called::Other(f) if f.code == exit::NOT_LOGGED_IN => return false,
            Called::Busy(_, after) => REST.max(*after),
            Called::Network(_) | Called::Unsent(_) | Called::Other(_) => REST,
        };
        if self.taken.get() {
            return false;
        }
        self.rest.set(Some(Instant::now() + after.min(REST_MOST)));
        true
    }

    fn resting(&self) -> bool {
        self.rest.get().is_some_and(|until| Instant::now() < until)
    }

    /// Says `line` as one is tried again, the first time, so the tries don't look like a hang:
    /// each pause is short of `NOTICE`.
    fn trying_again(&self, line: &str) {
        if !self.told.replace(true) {
            eprintln!("{line}");
        }
    }
}

/// How many times the new pair a refresh brought is saved before giving up: the old one is spent.
const SAVE_TRIES: u32 = 3;

/// Why a call (`Session::call_keeping`) got no answer to act on.
#[derive(Debug)]
pub enum Called {
    /// The network, after the request went out, before its answer came: another try may pass.
    Network(Failure),
    /// The network, before the request went out (no route, nothing listening, no such name): a
    /// blip in a wait passes, but a call that can't reach the service at all says so at once.
    Unsent(Failure),
    /// The service was too busy to renew the login, and asked for this long before another try.
    Busy(Failure, Duration),
    /// The call's time (`Request::by`) ran out first.
    Late(Failure),
    Other(Failure),
}

impl Called {
    pub fn failure(self) -> Failure {
        match self {
            Called::Network(f)
            | Called::Unsent(f)
            | Called::Busy(f, _)
            | Called::Late(f)
            | Called::Other(f) => f,
        }
    }
}

/// Which part of a call failed (`Session::try_call`).
enum Failed {
    /// Renewing the login.
    Renewal(Called),
    /// The request itself.
    Request(Called),
}

impl Failed {
    fn called(self) -> Called {
        match self {
            Failed::Renewal(c) | Failed::Request(c) => c,
        }
    }
}

impl From<client::NoAnswer> for Called {
    fn from(n: client::NoAnswer) -> Self {
        match n.kind {
            Missed::Unsent => Called::Unsent(n.failure),
            Missed::Lost => Called::Network(n.failure),
            Missed::Late => Called::Late(n.failure),
            Missed::Unreadable | Missed::Other => Called::Other(n.failure),
        }
    }
}

/// Said after a failure once a renewal may have reached the service and none was saved since.
pub const MAY_HAVE_ENDED: &str =
    "your login may have ended: if the next command says so, run `taskman remote login`";

impl<'a> Session<'a> {
    pub fn new(client: &'a Client, login: Login) -> Self {
        Self { client, login, renewals: Renewals::default() }
    }

    /// Whether a renewal may have reached the service, with none saved since (`Renewals::taken`).
    pub fn renewal_taken(&self) -> bool {
        self.renewals.taken.get()
    }

    /// `f`, with `MAY_HAVE_ENDED` on a line of its own after it while a renewal may have been
    /// taken; not after a login that has ended, which says what to do already.
    pub fn may_have_ended(&self, f: Failure) -> Failure {
        if !self.renewal_taken()
            || f.code == exit::NOT_LOGGED_IN
            || f.message.ends_with(MAY_HAVE_ENDED)
        {
            return f;
        }
        Failure::new(f.code, format!("{}\n{MAY_HAVE_ENDED}", f.message))
    }

    /// Sends `r` with a fresh access token; after a 401, refreshes once and sends it again. The
    /// answer is whatever came, but a 401 after the refresh is a login that has ended.
    ///
    /// With a time to keep to (`Request::by`), a repeatable call whose renewal of the login the
    /// network lost on its way, or a busy service refused, is tried again, as a wait on an
    /// operation does, until that time is up (exit 7, in the last failure's words): the renewal
    /// may have reached the service, and only another within its grace keeps the login. One that
    /// never went out had its own tries (`refresh`), and the request's own failures are the
    /// client's to try again (`Client::send`): both come back as they are, so a service out of
    /// reach says so at once.
    pub fn call(&self, r: &Request) -> Result<Answer, Failure> {
        // A token refused with a 401 stays refused from one round to the next.
        let mut refused = None;
        let retries = r.by.is_some() && r.repeatable;
        // Once a renewal may have reached the service (`renewal_taken`), one that can't go out is
        // tried again too, and past the service's grace as well, till the deadline: the stored
        // token is sent each time, and either the lost one never reached the service and this one
        // works, or the service spent it and says the login has ended (exit 3), which stopping
        // sooner would only leave for the next command to find.
        loop {
            let (failure, after) = match self.try_call(r, &mut refused, false) {
                Ok(answer) => return Ok(answer),
                Err(Failed::Renewal(Called::Network(f) | Called::Unsent(f)))
                    if retries && self.renewal_taken() =>
                {
                    self.renewals.trying_again(RETRYING);
                    (f, Duration::from_secs(1))
                }
                Err(Failed::Renewal(Called::Busy(f, after))) if retries => {
                    // Asked to wait past the time there is: what it said, at once.
                    if after >= client::time_left(r.by) {
                        return Err(self.may_have_ended(f));
                    }
                    self.renewals.trying_again(RETRYING_BUSY);
                    (f, after)
                }
                Err(failed) => return Err(self.may_have_ended(failed.called().failure())),
            };
            let left = client::time_left(r.by);
            if after >= left {
                return Err(self.may_have_ended(Failure::new(
                    exit::TIMED_OUT,
                    format!("taskman stopped waiting: {}", failure.message),
                )));
            }
            self.client.wait(after);
        }
    }

    /// `call`, keeping whether a failure was the network's, for a caller that tries again itself.
    /// With a time to keep to (`Request::by`), a token that would run out before it, give or take
    /// the margin, is renewed at once: the action's first call renews what the action needs, with
    /// all its time, so none falls in the middle of a wait. A renewal under way is never cut
    /// short by that time, which it can outrun (`refresh`).
    /// Should one ahead of need fail, with the token good for now, the request goes with that
    /// (`Renewals::can_wait`): a busy login service then doesn't hold up a wait.
    /// A token the service refused is left in `refused`, for the caller's next call to renew
    /// before sending again.
    pub fn call_keeping(
        &self,
        r: &Request,
        refused: &mut Option<Secret>,
    ) -> Result<Answer, Called> {
        self.try_call(r, refused, true).map_err(Failed::called)
    }

    /// One round of `call`: the token, renewed if need be (and if `refused` names it), the
    /// request, and after a 401 the same again. A token the service refused is left in `refused`
    /// for the next round, whose renewal it then forces.
    /// With `spare`, a renewal ahead of need that fails isn't the round's failure.
    fn try_call(
        &self,
        r: &Request,
        refused: &mut Option<Secret>,
        spare: bool,
    ) -> Result<Answer, Failed> {
        let renewed = refused.is_some();
        let token = self.access(refused.as_ref(), r.by, spare).map_err(Failed::Renewal)?;
        let answer = self.send_with(r, &token)?;
        if answer.status != 401 {
            return Ok(answer);
        }
        if renewed {
            return Err(Failed::Request(Called::Other(ended(&answer.problem().message()))));
        }
        let token = refused.insert(token).clone();
        let token = self.access(Some(&token), r.by, spare).map_err(Failed::Renewal)?;
        let answer = self.send_with(r, &token)?;
        if answer.status == 401 {
            return Err(Failed::Request(Called::Other(ended(&answer.problem().message()))));
        }
        Ok(answer)
    }

    fn send_with(&self, r: &Request, token: &Secret) -> Result<Answer, Failed> {
        self.client
            .send(&Request { token: Some(token), ..*r })
            .map_err(|n| Failed::Request(n.into()))
    }

    /// Logs this login out on the service with `r` (the revoke) and forgets it here, under one
    /// hold of the lock (`held`), so no refresh lands between the two: a token renewed meanwhile
    /// would be left behind, alive. The tokens are read once (a keychain may ask to unlock for
    /// each read). What the service said, then whether forgetting worked.
    pub fn sign_out(&self, r: &Request, held: &RefreshLock) -> (Told, Result<(), Failure>) {
        let told = match self.login.load() {
            Err(f) if f.code == exit::NOT_LOGGED_IN && self.login.none_is_sure() => Told::NoTokens,
            Err(f) if f.code == exit::NOT_LOGGED_IN => Told::Unread(Failure::from(format!(
                "your {} gave none, which it also does when its unlock prompt is dismissed",
                self.login.keychain.label()
            ))),
            Err(f) => Told::Unread(f),
            Ok(stored) => match self.call_from(stored, r) {
                Ok(a) if a.ok() => Told::Yes,
                Ok(a) => Told::Failed(a.problem().into()),
                Err(f) if f.code == exit::NOT_LOGGED_IN => Told::Ended,
                Err(f) => Told::Failed(f),
            },
        };
        (told, self.login.forget_locked(held))
    }

    /// `call` with the tokens `stored`, for a caller holding the lock.
    fn call_from(&self, stored: Stored, r: &Request) -> Result<Answer, Failure> {
        let token = self.renew_from(stored, None, None, false).map_err(Called::failure)?;
        let answer = self.client.send(&Request { token: Some(&token), ..*r })?;
        if answer.status != 401 {
            return Ok(answer);
        }
        // The first may have renewed them. Not `load`, which refuses a login that doesn't say its
        // service: a logout tells the one there is.
        let stored = self.login.load()?;
        self.renewals.stored(&stored);
        let token = self.renew_from(stored, Some(&token), None, false).map_err(Called::failure)?;
        let answer = self.client.send(&Request { token: Some(&token), ..*r })?;
        if answer.status == 401 {
            return Err(ended(&answer.problem().message()));
        }
        Ok(answer)
    }

    /// A fresh access token: the stored one while it has time left, till `by` too, and the service
    /// hasn't `refused` it, else a new one, by a refresh under the lock.
    fn access(
        &self,
        refused: Option<&Secret>,
        by: Option<Instant>,
        spare: bool,
    ) -> Result<Secret, Called> {
        // From the keychain, where the login is kept there, on each call, and not within `by`: a
        // keychain that locked meanwhile asks to be unlocked, which is the user's time, as a
        // question's is.
        let stored = self.load()?;
        if good(&stored, refused, by)
            || spare && self.renewals.resting() && good(&stored, refused, None)
        {
            return Ok(Secret::new(stored.access_token));
        }
        let wait = LOCK_WAIT.min(client::time_left(by));
        let _lock =
            take(&self.login.dir, LOCK_FILE, wait, &format!("{BUSY}; try again")).map_err(|f| {
                if client::time_left(by).is_zero() {
                    Called::Late(no_time_to_renew())
                } else {
                    Called::Other(f)
                }
            })?;
        self.renew(refused, by, spare)
    }

    /// The stored tokens, which may be another process's since the last look.
    fn load(&self) -> Result<Stored, Called> {
        let stored = self.login.stored().map_err(Called::Other)?;
        // Since this command began, the PC may have been logged out and in to another service.
        // The note is read after the tokens, as a login deletes the old ones, writes its note, then
        // saves its own, and a logout leaves neither: tokens of a new login never pass for the old
        // one's.
        let noted = Login::read(&self.login.dir).map_err(Called::Other)?;
        noted
            .ok_or_else(not_logged_in)
            .and_then(|login| login.check(self.client.service()))
            .map_err(Called::Other)?;
        let stored = self.login.own(stored).map_err(Called::Other)?;
        self.renewals.stored(&stored);
        Ok(stored)
    }

    /// `access`, for a caller holding the lock.
    fn renew(
        &self,
        refused: Option<&Secret>,
        by: Option<Instant>,
        spare: bool,
    ) -> Result<Secret, Called> {
        // Another process may have refreshed while this one waited: its tokens are the ones to
        // use, and the refresh token read before is spent.
        self.renew_from(self.load()?, refused, by, spare)
    }

    /// `renew` with the tokens `stored`, read under the lock.
    fn renew_from(
        &self,
        stored: Stored,
        refused: Option<&Secret>,
        by: Option<Instant>,
        spare: bool,
    ) -> Result<Secret, Called> {
        if good(&stored, refused, by) {
            return Ok(Secret::new(stored.access_token));
        }
        let good_now = spare && good(&stored, refused, None);
        self.renewals.sent.replace(Some(Secret::new(stored.refresh_token.clone())));
        let refreshed =
            refresh(self.client, &Secret::new(stored.refresh_token), by, &self.renewals);
        // Ahead of need, for a token that lasts but not till `by`: the call can go without it.
        if let Err(failed) = &refreshed
            && good_now
            && self.renewals.can_wait(failed)
        {
            return Ok(Secret::new(stored.access_token));
        }
        if let Err(Called::Other(f)) = &refreshed
            && f.code == exit::NOT_LOGGED_IN
        {
            // Under the lock the caller holds: forgetting takes none of its own.
            let _ = self.login.forget_files();
        }
        // Signals held from the answer until the new pair is saved (`held`, let go on return).
        let (tokens, held) = refreshed?;
        // The stored refresh token is spent now: losing the new pair would end the login.
        let renewed = Stored::from(&tokens, self.login.service.as_deref(), util::now());
        let mut saved = self.login.store(&renewed);
        for _ in 1..SAVE_TRIES {
            if saved.is_ok() {
                break;
            }
            self.client.wait(Duration::from_secs(1));
            saved = self.login.store(&renewed);
        }
        saved.map_err(|e| {
            // A signal held ends the command before this failure is printed.
            held.ending(UNSAVED);
            Called::Other(Failure::from(format!(
                "{}. The service renewed this PC's login, so the saved one stops working within a \
                 minute{AGAIN}",
                e.message
            )))
        })?;
        self.renewals.saved();
        Ok(tokens.access_token)
    }
}

/// Whether `s` has time left, and isn't the token the service `refused`. Time left till `by` too,
/// where a token the service sends lasts that long: one that doesn't would be renewed at every
/// call, so it's renewed near its end, as without `by`.
fn good(s: &Stored, refused: Option<&Secret>, by: Option<Instant>) -> bool {
    let ahead = by.map_or(0, |by| by.saturating_duration_since(Instant::now()).as_secs());
    let ahead = i64::try_from(ahead).unwrap_or(i64::MAX);
    let ahead = if s.lasts > ahead.saturating_add(MARGIN_SECONDS) { ahead } else { 0 };
    s.fresh(util::now().saturating_add(ahead))
        && refused.is_none_or(|r| r.expose() != s.access_token)
}

/// What a command says when it stopped waiting rather than start renewing the login.
fn no_time_to_renew() -> Failure {
    Failure::new(
        exit::TIMED_OUT,
        "taskman stopped waiting: no time was left to renew this PC's login; run the command \
         again",
    )
}

/// What the service made of a logout.
#[derive(Debug, PartialEq)]
pub enum Told {
    Yes,
    /// It had ended the login already.
    Ended,
    /// There were no tokens here to tell it with, so it wasn't told.
    NoTokens,
    /// The tokens here couldn't be read (a keychain locked, or not there), so it wasn't told.
    Unread(Failure),
    /// It couldn't be told.
    Failed(Failure),
    /// remote_url no longer names it, so it wasn't told.
    Elsewhere,
}

/// A login the service has ended, with what it said.
fn ended(said: &str) -> Failure {
    let said = untrusted::line(said);
    let said = if said.is_empty() { String::new() } else { format!(" ({said})") };
    Failure::new(
        exit::NOT_LOGGED_IN,
        format!("this PC's login has ended{said}: run `taskman remote login`"),
    )
}

/// How many times a refresh is sent with the same token: once more when the first may not have
/// reached the service, if the second can still come within its grace (`resend_after`).
const REFRESH_TRIES: u32 = 2;

/// How long a refresh that may be followed by another may take: short, so that after one whose
/// reply was lost, the second still comes within the service's 30 seconds' grace. The last try
/// has the usual limit: nothing comes after it, and cutting it short would only lose an answer
/// on its way.
const REFRESH_LIMIT: Duration = Duration::from_secs(10);

/// How long after the first was sent a second refresh with the same token must have gone: well
/// within the service's 30 seconds, as the clocks and the network add their own.
const RESEND_BY: Duration = Duration::from_secs(20);

/// How a refresh ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Refreshed {
    /// It never reached the service: the token isn't spent.
    Unsent,
    /// It reached the service, or may have, which may have replaced the token and lost the
    /// reply, or sent one that couldn't be read.
    Lost,
    /// The service was busy or failing (429 or 5xx), asking for a wait, or not.
    Busy(Option<u64>),
    /// An answer to go by, or a failure no second try would change.
    Done,
}

/// How long to wait before sending the same refresh token again, after a try that took `took`
/// and ended as `how`; none when it mustn't go again. One the service may have taken goes again
/// only if it can still be there within the grace; one that never went out may go at any time.
fn resend_after(took: Duration, how: Refreshed) -> Option<Duration> {
    let wait = match how {
        Refreshed::Unsent => return Some(Duration::from_secs(1)),
        Refreshed::Lost => Duration::from_secs(1),
        // Any number the header held: past the window, it's past.
        Refreshed::Busy(asked) => Duration::from_secs(asked.unwrap_or(1).min(RESEND_BY.as_secs())),
        Refreshed::Done => return None,
    };
    (took.saturating_add(wait) < RESEND_BY).then_some(wait)
}

/// What taskman says to a ctrl+c that comes while it renews the login (`proc::hold`).
const HELD: &str = "taskman remote: renewing this PC's login first, so it isn't lost; taskman \
                    stops once it's saved (ctrl+c again, a second later, stops it now)";

/// What taskman says as a second ctrl+c stops it during a renewal (`proc::hold`).
const FORCED: &str = "taskman remote: stopped before the renewed login was saved: if the next \
                      command says you're logged out, run `taskman remote login`";

/// Said the first time a renewal the service may have taken is tried again.
const RETRYING: &str =
    "taskman remote: renewing this PC's login: the service didn't answer, trying again";

/// The same after the service answered, but couldn't renew it then (429 or 5xx).
const RETRYING_BUSY: &str =
    "taskman remote: renewing this PC's login: the service is busy or failing, trying again";

/// Said when a held signal ends the command after the service renewed the login and the new pair
/// couldn't be saved.
const UNSAVED: &str = "taskman remote: stopped: the service renewed this PC's login, but it \
                       couldn't be saved, so the old one stops working within a minute: run \
                       `taskman remote logout`, then log in again";

/// Said when a held signal ends the command after a renewal the service may have taken, with
/// none saved.
const ENDED: &str = "taskman remote: stopped while renewing this PC's login: your login may have \
                     ended: if the next command says so, run `taskman remote login`";

/// Swaps `refresh_token` for a new pair, with signals held from each try on (`proc::hold`),
/// for the caller to keep held until the pair is saved: a ctrl+c then would lose it, and the
/// spent token ends the login. A failure the network or a busy service caused is
/// `Called::Network`, `Called::Unsent` or `Called::Busy`, for a caller that tries again: the
/// same token goes again, which the service takes within its grace, or which never reached it.
///
/// None starts once `by` has passed; one that has started is never cut short by it, as a reply
/// lost to a cut, past the grace, ends the login: each try has its own limit, and the second
/// goes within the grace (`resend_after`), whatever `by` says.
fn refresh(
    client: &Client,
    refresh_token: &Secret,
    by: Option<Instant>,
    renewals: &Renewals,
) -> Result<(Tokens, proc::Held), Called> {
    if by.is_some() && client::time_left(by).is_zero() {
        return Err(Called::Late(no_time_to_renew()));
    }
    let fields = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.expose()),
        ("client_id", "taskman"),
    ];
    let request = Request { body: Body::Form(&fields), ..Request::once("POST", "/v1/auth/token") };
    let first = Instant::now();
    let mut tries = 0;
    // `Renewals::taken`: whether a try, this time or before, may have reached the service, which
    // may have renewed the login and spent the token. Then a later try that couldn't go out, or a
    // failure of the service's, mustn't end the trying as if none had.
    // The hold of a try that may have been taken, kept over the resend: one ctrl+c then waits
    // for the resend too, which alone keeps the login, as `HELD` says.
    let mut _kept: Option<proc::Held> = None;
    let (answer, held) = loop {
        tries += 1;
        let limit = if tries < REFRESH_TRIES { REFRESH_LIMIT } else { client::TIMEOUT };
        // From before it's sent: a signal while the service renews would lose what it sends. One
        // then waits at most this try's limit, and the save.
        let held = proc::hold(HELD, FORCED);
        let result = client.send(&Request { limit, ..request });
        let how = match &result {
            Ok(a) if client::retryable(a.status) || a.status >= 500 => {
                Refreshed::Busy(a.retry_after)
            }
            Err(e) if e.kind == Missed::Unsent => Refreshed::Unsent,
            Err(e) if matches!(e.kind, Missed::Lost | Missed::Unreadable | Missed::Late) => {
                Refreshed::Lost
            }
            _ => Refreshed::Done,
        };
        if how == Refreshed::Lost {
            renewals.may_be_taken();
        }
        if renewals.taken.get() {
            // A signal held that ends the command before a renewal is saved.
            held.ending(ENDED);
        }
        match resend_after(first.elapsed(), how) {
            Some(wait) if tries < REFRESH_TRIES => {
                match how {
                    Refreshed::Lost => renewals.trying_again(RETRYING),
                    Refreshed::Busy(_) => renewals.trying_again(RETRYING_BUSY),
                    // Never went out: a service out of reach says so in a second.
                    Refreshed::Unsent | Refreshed::Done => {}
                }
                if how == Refreshed::Lost {
                    _kept = Some(held);
                } else {
                    drop(held);
                }
                client.wait(wait);
            }
            _ => match result {
                Ok(answer) => break (answer, held),
                Err(e) if renewals.taken.get() && e.kind != Missed::Other => {
                    return Err(Called::Network(e.failure));
                }
                Err(e) => return Err(e.into()),
            },
        }
    };
    if answer.ok() {
        return match client::parse(&answer.body) {
            Ok(tokens) => {
                // Renewed: a signal held ends the command once it's saved, with nothing to say.
                held.ending("");
                Ok((tokens, held))
            }
            Err(f) => {
                // The service renewed the login, and what it sent is lost.
                renewals.may_be_taken();
                held.ending(ENDED);
                Err(Called::Other(f))
            }
        };
    }
    let failure = oauth_failure(&answer, "while renewing this PC's login");
    if client::retryable(answer.status) {
        // As long as it asked, at the least, before the next renewal.
        let after = Duration::from_secs(answer.retry_after.unwrap_or(1).max(1));
        return Err(Called::Busy(failure, after));
    }
    if renewals.taken.get() && answer.status >= 500 {
        // Tried again within the time, as a lost answer is: the one lost may have renewed it.
        return Err(Called::Network(failure));
    }
    Err(Called::Other(failure))
}

/// The failure a login call's error `answer` describes; `during` says which call, for a failure
/// the service gave no words for, such as "to the login".
pub fn oauth_failure(answer: &Answer, during: &str) -> Failure {
    let (status, e) = (answer.status, OAuthError::read(&answer.body));
    let said = e.error_description.as_deref().map(untrusted::line).unwrap_or_default();
    let or = |fallback: &str| if said.is_empty() { fallback.to_string() } else { said.clone() };
    match e.error.as_str() {
        "invalid_grant" | "expired_token" => ended(&said),
        "client_too_old" => Failure::new(
            exit::TOO_OLD,
            or("this taskman is too old for the service: run `taskman update`"),
        ),
        "from_box" => {
            Failure::from(or("logging in from a box isn't allowed: run it on your own computer"))
        }
        _ => Failure::from(or(&format!(
            "the service answered {status} {during}; {}",
            answer.try_again()
        ))),
    }
}

/// A lock file, held until it's dropped. An advisory lock: the system lets it go when the
/// process ends, however it ends.
#[derive(Debug)]
struct Lock {
    file: std::fs::File,
    path: PathBuf,
}

impl Drop for Lock {
    /// Lets go before the file closes: a program another thread is starting meanwhile has the
    /// file open too until it runs (close-on-exec), and closing only this copy would leave the
    /// lock held that long. An unlock on any copy lets go for all of them.
    fn drop(&mut self) {
        // SAFETY: flock on a descriptor this lock owns; it reads or writes no memory.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The lock every refresh, save and forget on this PC takes (`hold`): what the functions that
/// read, then save or forget, take as proof that it's held.
#[derive(Debug)]
pub struct RefreshLock {
    lock: Lock,
}

impl RefreshLock {
    /// Panics in debug builds when the lock isn't the one of `dir`.
    fn check(&self, dir: &Path) {
        debug_assert_eq!(self.lock.path, dir.join(LOCK_FILE), "the lock of another folder");
    }
}

/// The login's own lock (`login_lock`).
#[derive(Debug)]
pub struct LoginLock {
    _held: Lock,
}

/// What a lock held too long by another is, before what to do about it.
pub const BUSY: &str = "another taskman remote has been using the login for too long \
                        (logging in or out, or renewing it)";

fn lock(dir: &Path) -> Result<RefreshLock, Failure> {
    hold_or(dir, &format!("{BUSY}; try again"))
}

/// Takes lock file `name` in `dir`, waiting up to `wait` while another holds it, then failing
/// with `busy`.
fn take(dir: &Path, name: &str, wait: Duration, busy: &str) -> Result<Lock, Failure> {
    let path = dir.join(name);
    let failed = |what: &str, e: std::io::Error| {
        Failure::from(format!("couldn't {what} {}: {e}", store::tilde(&path)))
    };
    token_file::make_dir(dir, MOVE_AWAY).map_err(Failure::from)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => {
                Failure::from(format!("{} is a link: {MOVE_AWAY}", store::tilde(&path)))
            }
            _ => failed("open", e),
        })?;
    let start = Instant::now();
    // SAFETY: flock on a descriptor this function owns; it reads or writes no memory.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        // Held by another, or a signal came: anything else (a filesystem without locks) won't
        // pass by waiting.
        if !held(&e) {
            return Err(failed("lock", e));
        }
        if start.elapsed() >= wait {
            return Err(Failure::from(busy));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(Lock { file, path })
}

/// Whether a lock failed with `e` only because it's held, or a signal came meanwhile.
fn held(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK | libc::EINTR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay;

    fn tokens(access: &str, refresh: &str, expires_in: u64) -> Tokens {
        serde_json::from_value(serde_json::json!({
            "access_token": access, "refresh_token": refresh, "expires_in": expires_in,
            "token_type": "Bearer"
        }))
        .unwrap()
    }

    fn pair(access: &str, refresh: &str) -> String {
        format!(
            r#"{{"access_token": "{access}", "token_type": "Bearer", "expires_in": 3600,
                "refresh_token": "{refresh}"}}"#
        )
    }

    /// A login kept in a file in a folder of its own, its access token `expires_in` seconds from
    /// running out.
    fn logged_in(expires_in: u64) -> (tempdir::Dir, Login) {
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::File).at(ONE);
        login.save(&tokens("secret_a1", "secret_r1", expires_in)).unwrap();
        (dir, login)
    }

    const ONE: &str = "https://api.example.com";
    const OTHER: &str = "https://box.example.org";

    /// A login that doesn't say which service it's to.
    fn with_no_service(expires_in: u64) -> (tempdir::Dir, Login) {
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::File);
        login.save(&tokens("secret_a1", "secret_r1", expires_in)).unwrap();
        (dir, login)
    }

    #[test]
    fn a_login_with_no_service_noted_is_refused() {
        let (dir, login) = with_no_service(3600);
        let note = || std::fs::read_to_string(dir.path().join(LOGIN_FILE)).unwrap();
        assert_eq!(note(), r#"{"tokens":"file"}"#);
        let server = serve(vec![]);
        let c = client(&server.url);
        let refused = Login::to(dir.path(), ONE).err().unwrap();
        // Nor one saved as a command went on.
        let called = Session::new(&c, login).call(&Request::repeatable("GET", "/v1/boxes"));
        for e in [refused, called.unwrap_err()] {
            assert_eq!(e.code, exit::NOT_LOGGED_IN);
            assert_eq!(
                e.message,
                "this PC's login doesn't say which service it's to: run `taskman remote logout`, \
                 then `taskman remote login`"
            );
        }
        assert!(server.requests().is_empty());
        assert_eq!(note(), r#"{"tokens":"file"}"#);
        assert!(dir.path().join(ITEM).exists());
    }

    #[test]
    fn a_login_is_for_its_own_service() {
        let (dir, login) = logged_in(3600);
        assert!(Login::to(dir.path(), ONE).unwrap().is_some());
        let e = Login::to(dir.path(), OTHER).err().unwrap();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert!(e.message.contains(&format!("logged in to {ONE}, and remote_url names {OTHER}")));
        login.forget().unwrap();
        assert!(Login::to(dir.path(), ONE).unwrap().is_none());
    }

    /// Another login can land while a command waits for the lock to renew its own.
    #[test]
    fn a_new_login_elsewhere_is_not_renewed_once_the_lock_is_had() {
        let (dir, login) = logged_in(0);
        let server = serve(vec![]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        Login::new(dir.path(), Kept::File)
            .at(OTHER)
            .save(&tokens("secret_a2", "secret_r2", 0))
            .unwrap();
        let _held = hold(dir.path()).unwrap();
        let e = s.renew(None, None, false).unwrap_err().failure();
        assert!(e.message.contains(&format!("logged in to {OTHER}")), "{}", e.message);
        assert!(server.requests().is_empty());
    }

    #[test]
    fn tokens_whose_note_cant_be_written_are_not_left_behind() {
        let dir = tempdir::Dir::new();
        // In the note's place, where nothing can be renamed over it.
        std::fs::create_dir_all(dir.path().join(LOGIN_FILE).join("x")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let login = Login::new(dir.path(), Kept::File).at(ONE);
        let e = login.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap_err();
        assert!(e.message.starts_with("couldn't save the login: "), "{}", e.message);
        assert!(!dir.path().join(ITEM).exists());
    }

    /// The note goes first, so tokens never stay where nothing names them.
    #[test]
    fn a_save_that_fails_leaves_nothing_a_logout_cant_find() {
        let stub = crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::Keychain).at(ONE);
        let item = stub.join(format!("items/taskman-{}", {
            drop(lock(dir.path()).unwrap());
            item_name(dir.path()).unwrap()
        }));
        // The keychain's program stops working once it has the tokens, before they're read back.
        let tool = stub.join(login.keychain.tool());
        std::fs::rename(&tool, stub.join("real")).unwrap();
        let program = "#!/bin/sh\ndir=$(dirname \"$0\")\n\
             [ ! -e \"$dir/noted\" ] || { echo locked >&2; exit 1; }\n\
             case \"$1\" in store | -i) [ ! -e \"$NOTE\" ] || : >\"$dir/noted\"; \
             cat >\"$ITEM\" ;; default-keychain) ;; find-*) exit 44 ;; *) exit 1 ;; esac\n"
            .replace("$NOTE", &dir.path().join(LOGIN_FILE).to_string_lossy())
            .replace("$ITEM", &item.to_string_lossy());
        crate::keychain::replace_stub(&tool, &program);
        let e = login.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap_err();
        assert!(stub.join("noted").exists(), "the tokens went before their note");
        assert!(e.message.contains("run `taskman remote logout` before"), "{}", e.message);
        assert!(item.exists());
        assert_eq!(Login::read(dir.path()).unwrap().unwrap().kept, Kept::Keychain);
        // The keychain answers again: a logout deletes them.
        std::fs::rename(stub.join("real"), &tool).unwrap();
        Login::read(dir.path()).unwrap().unwrap().forget().unwrap();
        assert!(!item.exists() && Login::read(dir.path()).unwrap().is_none());
    }

    #[test]
    fn a_note_never_vouches_for_tokens_from_before_it() {
        let (dir, _login) = logged_in(3600);
        std::fs::remove_file(dir.path().join(LOGIN_FILE)).unwrap();
        // In the note's place, where nothing can be renamed over it: the save stops there.
        std::fs::create_dir_all(dir.path().join(LOGIN_FILE).join("x")).unwrap();
        let login = Login::new(dir.path(), Kept::File).at(OTHER);
        login.save(&tokens("secret_a2", "secret_r2", 3600)).unwrap_err();
        assert!(!dir.path().join(ITEM).exists());
    }

    /// A command that waits for minutes reads the tokens again at each call: by then they may be
    /// another service's.
    #[test]
    fn a_new_login_elsewhere_meanwhile_is_never_sent() {
        // The new tokens good, and to be renewed.
        for expires_in in [3600, 0] {
            let dir = tempdir::Dir::new();
            let save = |at, access, refresh, expires_in| {
                let login = Login::new(dir.path(), Kept::File).at(at);
                login.save(&tokens(access, refresh, expires_in)).unwrap();
            };
            save(ONE, "secret_a1", "secret_r1", 3600);
            let server = replay::serve_answers(vec![replay::Answer::new(200, "{}")]);
            let c = Client::without_waits(&server.url);
            let s = Session::new(&c, Login::to(dir.path(), c.service()).unwrap().unwrap());
            let read = Request::repeatable("GET", "/v1/boxes");
            assert!(s.call(&read).unwrap().ok());
            s.login.forget().unwrap();
            assert_eq!(s.call(&read).unwrap_err().code, exit::NOT_LOGGED_IN);
            save(OTHER, "secret_a2", "secret_r2", expires_in);
            let e = s.call(&read).unwrap_err();
            assert!(e.message.contains(&format!("logged in to {OTHER}")), "{}", e.message);
            assert_eq!(server.requests().len(), 1);
            let kept = Login::read(dir.path()).unwrap().unwrap().tokens().unwrap();
            assert_eq!(kept.0.expose(), "secret_a2", "the new login is left alone");
        }
    }

    /// A scratch folder of the test's own, removed afterwards.
    mod tempdir {
        pub struct Dir(std::path::PathBuf);

        impl Dir {
            pub fn new() -> Self {
                static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = crate::store::scratch::dir().join(format!("remote-{n}"));
                let _ = std::fs::remove_dir_all(&p);
                Self(p)
            }

            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn serve(answers: Vec<(u16, &str)>) -> replay::Server {
        replay::serve_answers(answers.into_iter().map(|(s, b)| replay::Answer::new(s, b)).collect())
    }

    fn client(url: &str) -> Client {
        Client::without_waits(url)
    }

    const BOXES: &str = r#"{"boxes": []}"#;

    #[test]
    fn keeps_the_tokens_in_a_private_file_and_notes_where() {
        use std::os::unix::fs::MetadataExt;
        let (dir, login) = logged_in(3600);
        let file = dir.path().join(ITEM);
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dir.path()).unwrap().mode() & 0o777, 0o700);
        let read = Login::read(dir.path()).unwrap().unwrap();
        assert_eq!(read.kept, Kept::File);
        assert_eq!(read.tokens().unwrap().0.expose(), "secret_a1");
        login.forget().unwrap();
        assert!(Login::read(dir.path()).unwrap().is_none());
        assert!(!file.exists());
        login.forget().unwrap();
    }

    #[test]
    fn keeps_the_tokens_in_the_keychain_when_there_is_one() {
        let stub = crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::Keychain);
        login.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap();
        assert!(!dir.path().join(ITEM).exists());
        let read = Login::read(dir.path()).unwrap().unwrap();
        assert_eq!(read.tokens().unwrap().1.expose(), "secret_r1");
        // The token went to the stub on stdin, never as an argument.
        let calls = std::fs::read_to_string(stub.join("calls")).unwrap_or_default();
        assert!(!calls.contains("secret_"), "{calls}");
        login.forget().unwrap();
        assert!(read.tokens().is_err());
    }

    #[test]
    fn no_login_is_not_logged_in() {
        let dir = tempdir::Dir::new();
        assert!(Login::read(dir.path()).unwrap().is_none());
        let login = Login::new(dir.path(), Kept::File);
        assert_eq!(login.tokens().unwrap_err().code, exit::NOT_LOGGED_IN);
    }

    #[test]
    fn uses_a_token_with_time_left_as_it_is() {
        let (_dir, login) = logged_in(3600);
        let server = serve(vec![(200, BOXES)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        assert_eq!(s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap().status, 200);
        let got = server.requests();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].header("authorization"), Some("Bearer secret_a1"));
    }

    #[test]
    fn refreshes_a_token_about_to_run_out_first_and_saves_the_new_pair() {
        let (dir, login) = logged_in(30);
        let server = serve(vec![(200, &pair("secret_a2", "secret_r2")), (200, BOXES)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap();
        let got = server.requests();
        assert_eq!(got[0].line, "POST /v1/auth/token HTTP/1.1");
        assert_eq!(
            got[0].body,
            "grant_type=refresh_token&refresh_token=secret_r1&client_id=taskman"
        );
        assert_eq!(got[1].header("authorization"), Some("Bearer secret_a2"));
        let saved = Login::read(dir.path()).unwrap().unwrap().tokens().unwrap();
        assert_eq!((saved.0.expose(), saved.1.expose()), ("secret_a2", "secret_r2"));
    }

    #[test]
    fn refreshes_once_after_a_401_then_sends_again() {
        let (_dir, login) = logged_in(3600);
        let invalid = r#"{"code": "token_invalid", "detail": "Log in again."}"#;
        let server =
            serve(vec![(401, invalid), (200, &pair("secret_a2", "secret_r2")), (200, BOXES)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        assert_eq!(s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap().status, 200);
        let auth: Vec<_> =
            server.requests().iter().map(|r| r.header("authorization").map(String::from)).collect();
        assert_eq!(auth, [Some("Bearer secret_a1".into()), None, Some("Bearer secret_a2".into())]);
    }

    #[test]
    fn a_second_401_is_a_login_that_has_ended() {
        let (_dir, login) = logged_in(3600);
        let invalid = r#"{"code": "token_invalid", "detail": "Revoked."}"#;
        let server =
            serve(vec![(401, invalid), (200, &pair("secret_a2", "secret_r2")), (401, invalid)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let e = s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert!(e.message.contains("Revoked.") && e.message.contains("login"), "{}", e.message);
    }

    #[test]
    fn a_refused_refresh_forgets_the_login() {
        let (dir, login) = logged_in(30);
        let server = serve(vec![(
            400,
            r#"{"error": "invalid_grant", "error_description": "The login is over."}"#,
        )]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let e = s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert!(e.message.contains("The login is over."), "{}", e.message);
        assert!(Login::read(dir.path()).unwrap().is_none());
    }

    #[test]
    fn a_pair_another_process_saved_clears_a_renewal_that_was_lost() {
        let (dir, login) = logged_in(30);
        // Every try of this one's renewal lost, then the box list.
        let mut answers = vec![(replay::DROP, ""); REFRESH_TRIES as usize];
        answers.push((200, "{}"));
        let server = serve(answers);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let read = Request::once("GET", "/v1/boxes");
        assert!(s.call_keeping(&read, &mut None).is_err());
        assert!(s.renewal_taken());
        let other = Login::new(dir.path(), Kept::File).at(ONE);
        other.save(&tokens("secret_a2", "secret_r2", 3600)).unwrap();
        assert_eq!(s.call_keeping(&read, &mut None).unwrap().status, 200);
        assert!(!s.renewal_taken());
        let f = s.may_have_ended(Failure::from("x"));
        assert_eq!(f.message, "x");
    }

    #[test]
    fn takes_an_absurd_pause_between_renewals_as_a_long_one() {
        let renewals = Renewals::default();
        let busy = Called::Busy(Failure::from("Busy."), Duration::from_secs(u64::MAX));
        assert!(renewals.can_wait(&busy) && renewals.resting());
    }

    #[test]
    fn sends_the_same_refresh_token_again_after_a_lost_reply() {
        let (_dir, login) = logged_in(30);
        let server =
            serve(vec![(replay::DROP, ""), (200, &pair("secret_a2", "secret_r2")), (200, BOXES)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap();
        let got = server.requests();
        assert_eq!(got[0].body, got[1].body);
        assert!(got[1].body.contains("refresh_token=secret_r1"));
        assert_eq!(got[2].header("authorization"), Some("Bearer secret_a2"));
    }

    #[test]
    fn two_processes_refresh_once_between_them() {
        let (dir, _login) = logged_in(30);
        // One refresh, then each process's call.
        let server =
            serve(vec![(200, &pair("secret_a2", "secret_r2")), (200, BOXES), (200, BOXES)]);
        let url = server.url.clone();
        let path = dir.path().to_path_buf();
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (url, path) = (url.clone(), path.clone());
                std::thread::spawn(move || {
                    let c = client(&url);
                    let s = Session::new(&c, Login::new(&path, Kept::File).at(ONE));
                    s.call(&Request::repeatable("GET", "/v1/boxes")).map(|a| a.status)
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), Ok(200));
        }
        let got = server.requests();
        let refreshes = got.iter().filter(|r| r.line.starts_with("POST /v1/auth/token")).count();
        assert_eq!(refreshes, 1);
        assert!(got.iter().skip(1).all(|r| r.header("authorization") == Some("Bearer secret_a2")));
    }

    #[test]
    fn login_errors_say_what_to_do() {
        let answer = |status, body: &str, retry_after| Answer {
            status,
            body: body.into(),
            etag: None,
            retry_after,
            date: None,
        };
        let f = |body: &str| oauth_failure(&answer(400, body, None), "to the login");
        assert_eq!(f(r#"{"error": "client_too_old"}"#).code, exit::TOO_OLD);
        assert!(f(r#"{"error": "client_too_old"}"#).message.contains("taskman update"));
        let e = f(r#"{"error": "client_too_old", "error_description": "Run X.\nfake"}"#);
        assert_eq!(e.message, "Run X. fake");
        assert_eq!(f(r#"{"error": "expired_token"}"#).code, exit::NOT_LOGGED_IN);
        assert_eq!(f(r#"{"error": "from_box"}"#).code, exit::FAILED);
        let renewing = "while renewing this PC's login";
        assert_eq!(
            oauth_failure(&answer(502, "<html>", None), renewing).message,
            "the service answered 502 while renewing this PC's login; try again later"
        );
        assert_eq!(
            oauth_failure(&answer(429, "", Some(90)), renewing).message,
            "the service answered 429 while renewing this PC's login; try again in 90s"
        );
    }

    #[test]
    fn a_keychain_login_keeps_its_folder_private_and_refreshes() {
        use std::os::unix::fs::MetadataExt;
        let _stub = crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::Keychain).at(ONE);
        login.save(&tokens("secret_a1", "secret_r1", 30)).unwrap();
        assert_eq!(std::fs::metadata(dir.path()).unwrap().mode() & 0o777, 0o700);
        let server = serve(vec![(200, &pair("secret_a2", "secret_r2")), (200, BOXES)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        assert_eq!(s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap().status, 200);
        assert_eq!(s.login.tokens().unwrap().1.expose(), "secret_r2");
    }

    #[test]
    fn a_keychain_that_cant_be_read_says_so() {
        let stub = crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::Keychain);
        login.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap();
        std::fs::write(stub.join("fail"), "The keychain is locked.").unwrap();
        let e = login.tokens().unwrap_err();
        std::fs::remove_file(stub.join("fail")).unwrap();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.contains("The keychain is locked."), "{}", e.message);
        // An item that isn't there is a login that isn't.
        login.forget().unwrap();
        assert_eq!(login.tokens().unwrap_err().code, exit::NOT_LOGGED_IN);
    }

    /// A folder made read-only until it's dropped, even by a failed assert, so it can be removed.
    struct ReadOnly<'a>(&'a Path);

    impl<'a> ReadOnly<'a> {
        fn new(dir: &'a Path) -> Self {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            Self(dir)
        }
    }

    impl Drop for ReadOnly<'_> {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn says_to_log_in_again_when_the_renewed_login_cant_be_saved() {
        // SAFETY: geteuid only returns the process's user id.
        if unsafe { libc::geteuid() } == 0 {
            // Root writes to a read-only folder all the same.
            return;
        }
        let (dir, login) = logged_in(30);
        drop(lock(dir.path()).unwrap());
        // A folder the tokens can be read from, and the lock taken in, but nothing written to.
        let read_only = ReadOnly::new(dir.path());
        let server = serve(vec![(200, &pair("secret_a2", "secret_r2"))]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let e = s.call(&Request::repeatable("GET", "/v1/boxes")).unwrap_err();
        drop(read_only);
        assert!(e.message.starts_with("couldn't save the login: "), "{}", e.message);
        assert!(e.message.ends_with(AGAIN), "{}", e.message);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn saving_and_forgetting_wait_for_a_refresh() {
        let (dir, login) = logged_in(3600);
        let held = lock(dir.path()).unwrap();
        let path = dir.path().to_path_buf();
        let forgot = std::thread::spawn(move || Login::new(&path, Kept::File).forget());
        std::thread::sleep(Duration::from_millis(300));
        assert!(Login::read(dir.path()).unwrap().is_some(), "forgot while the lock was held");
        drop(held);
        forgot.join().unwrap().unwrap();
        assert!(Login::read(dir.path()).unwrap().is_none());
        let held = lock(dir.path()).unwrap();
        let path = dir.path().to_path_buf();
        let saved = std::thread::spawn(move || {
            Login::new(&path, Kept::File).save(&tokens("secret_a3", "secret_r3", 3600))
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(Login::read(dir.path()).unwrap().is_none(), "saved while the lock was held");
        drop(held);
        saved.join().unwrap().unwrap();
        assert_eq!(login.tokens().unwrap().0.expose(), "secret_a3");
    }

    #[test]
    fn sends_a_refresh_again_only_while_the_service_would_still_take_it() {
        let s = Duration::from_secs;
        assert_eq!(resend_after(s(1), Refreshed::Lost), Some(s(1)));
        assert_eq!(resend_after(s(10), Refreshed::Lost), Some(s(1)));
        // A refresh that ran to its limit, or near the grace, could only end the login.
        assert_eq!(resend_after(s(19), Refreshed::Lost), None);
        assert_eq!(resend_after(s(2), Refreshed::Busy(Some(5))), Some(s(5)));
        assert_eq!(resend_after(s(2), Refreshed::Busy(Some(30))), None);
        assert_eq!(resend_after(s(2), Refreshed::Busy(None)), Some(s(1)));
        // Whatever number the header held.
        assert_eq!(resend_after(s(2), Refreshed::Busy(Some(u64::MAX))), None);
        assert_eq!(resend_after(s(0), Refreshed::Busy(Some(u64::MAX - 1))), None);
        // One that never went out spent nothing.
        assert_eq!(resend_after(s(25), Refreshed::Unsent), Some(s(1)));
        assert_eq!(resend_after(s(1), Refreshed::Done), None);
        assert!(REFRESH_LIMIT + s(1) < RESEND_BY);
        // A connection that's never made fails as not sent, before the first try's limit would
        // make it a try that may have been taken.
        assert!(client::CONNECT_TIMEOUT + s(2) <= REFRESH_LIMIT);
    }

    #[test]
    fn only_a_held_lock_is_waited_for() {
        assert!(held(&std::io::Error::from_raw_os_error(libc::EWOULDBLOCK)));
        assert!(held(&std::io::Error::from_raw_os_error(libc::EINTR)));
        assert!(!held(&std::io::Error::from_raw_os_error(libc::ENOLCK)));
        assert!(!held(&std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)));
    }

    fn sign_out(s: &Session) -> (Told, Result<(), Failure>) {
        let held = hold(&s.login.dir).unwrap();
        s.sign_out(&Request::repeatable("POST", "/v1/auth/revoke"), &held)
    }

    #[test]
    fn signs_out_and_forgets_under_one_lock() {
        // About to run out: the revoke needs a refresh first, under the lock sign_out holds.
        let (dir, login) = logged_in(30);
        std::fs::write(dir.path().join(".remote.1-0.tmp"), "left by a save").unwrap();
        let server = serve(vec![(200, &pair("secret_a2", "secret_r2")), (204, "")]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let (told, forgot) = sign_out(&s);
        assert_eq!(told, Told::Yes);
        forgot.unwrap();
        let got = server.requests();
        assert_eq!(got[1].line, "POST /v1/auth/revoke HTTP/1.1");
        assert_eq!(got[1].header("authorization"), Some("Bearer secret_a2"));
        assert!(Login::read(dir.path()).unwrap().is_none());
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["refresh.lock"]);
    }

    #[test]
    fn signs_out_with_no_tokens_here_without_telling_the_service() {
        let (dir, login) = logged_in(3600);
        std::fs::remove_file(dir.path().join(ITEM)).unwrap();
        let server = serve(vec![]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let (told, forgot) = sign_out(&s);
        assert_eq!(told, Told::NoTokens);
        forgot.unwrap();
        assert!(server.requests().is_empty());
        // Tokens that aren't what taskman saves are there, but can't be read.
        let (dir, login) = logged_in(3600);
        std::fs::write(dir.path().join(ITEM), "{").unwrap();
        let s = Session::new(&c, login);
        let Told::Unread(f) = sign_out(&s).0 else { panic!("a corrupt file is unread") };
        assert!(f.message.contains("isn't one taskman can read"), "{}", f.message);
        assert_ne!(f.code, exit::NOT_LOGGED_IN);
        // A keychain that gave none: not there, or, with secret-tool, its prompt dismissed.
        crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let s = Session::new(&c, Login::new(dir.path(), Kept::Keychain));
        match sign_out(&s).0 {
            Told::NoTokens => assert!(Keychain::os().none_is_sure()),
            Told::Unread(f) => {
                assert!(!Keychain::os().none_is_sure());
                assert!(f.message.contains("prompt is dismissed"), "{}", f.message);
            }
            told => panic!("{told:?}"),
        }
        assert!(server.requests().is_empty());
        // A login the service ended already.
        let (_dir, login) = logged_in(3600);
        let invalid = r#"{"code": "token_invalid"}"#;
        let refused = r#"{"error": "invalid_grant"}"#;
        let server = serve(vec![(401, invalid), (400, refused)]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let (told, forgot) = sign_out(&s);
        assert_eq!(told, Told::Ended);
        forgot.unwrap();
    }

    #[test]
    fn signs_out_saying_the_tokens_couldnt_be_read() {
        let stub = crate::keychain::stub();
        let dir = tempdir::Dir::new();
        let login = Login::new(dir.path(), Kept::Keychain);
        login.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap();
        std::fs::remove_file(stub.join("calls")).unwrap();
        std::fs::write(stub.join("fail"), "The keychain is locked.").unwrap();
        let server = serve(vec![]);
        let c = client(&server.url);
        let s = Session::new(&c, login);
        let (told, _) = sign_out(&s);
        std::fs::remove_file(stub.join("fail")).unwrap();
        let Told::Unread(f) = told else { panic!("{told:?}") };
        assert!(f.message.contains("The keychain is locked."), "{}", f.message);
        assert!(server.requests().is_empty());
        // Read once: one unlock asked for, not two.
        let calls = std::fs::read_to_string(stub.join("calls")).unwrap();
        let reads = calls.lines().filter(|l| l.contains("lookup") || l.contains("find-")).count();
        assert_eq!(reads, 1, "{calls}");
    }

    #[test]
    fn a_login_waiting_for_approval_is_said_at_once() {
        let dir = tempdir::Dir::new();
        let waiting = login_lock(dir.path()).unwrap();
        let start = Instant::now();
        let e = login_lock(dir.path()).unwrap_err();
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(e.message.contains("login or logout is running"), "{}", e.message);
        // The refresh lock is another.
        drop(hold(dir.path()).unwrap());
        drop(waiting);
        login_lock(dir.path()).unwrap();
    }

    #[test]
    fn a_lock_let_go_is_free_while_a_copy_of_it_is_still_open() {
        let dir = tempdir::Dir::new();
        let lock = login_lock(dir.path()).unwrap();
        // A copy of its descriptor open in another program, as one that another thread is starting
        // has it until it runs.
        // SAFETY: dup and close on a descriptor the lock owns, and on the copy made here.
        let copy = unsafe { libc::dup(lock._held.file.as_raw_fd()) };
        assert!(copy >= 0);
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        // SAFETY: as above.
        unsafe { libc::close(copy) };
        drop(lock);
        let taken = login_lock(dir.path());
        let _ = child.kill();
        let _ = child.wait();
        taken.unwrap();
    }

    #[test]
    fn locks_follow_no_link() {
        let dir = tempdir::Dir::new();
        let elsewhere = dir.path().join("elsewhere");
        token_file::make_dir(dir.path(), MOVE_AWAY).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join(LOGIN_LOCK)).unwrap();
        let e = login_lock(dir.path()).unwrap_err();
        assert!(
            e.message.ends_with(&format!("login.lock is a link: {MOVE_AWAY}")),
            "{}",
            e.message
        );
        assert!(!elsewhere.exists());
    }

    #[test]
    fn forgets_nothing_where_there_is_nothing() {
        let dir = tempdir::Dir::new();
        Login::new(dir.path(), Kept::File).forget().unwrap();
        assert!(!dir.path().exists());
    }

    #[test]
    fn forgets_whatever_an_unreadable_note_was_for() {
        let (dir, _login) = logged_in(3600);
        std::fs::write(dir.path().join(LOGIN_FILE), r#"{"tokens": "elsewhere"}"#).unwrap();
        assert!(Login::read(dir.path()).is_err());
        let held = hold(dir.path()).unwrap();
        // With no keychain installed, none can hold a login.
        assert!(forget_whatever(dir.path(), &held).is_empty());
        assert!(!dir.path().join(ITEM).exists());
        assert!(Login::read(dir.path()).unwrap().is_none());
        // With one that doesn't answer, it says how to delete the item that may be there.
        let stub = crate::keychain::stub();
        std::fs::write(stub.join("fail"), "No keyring.").unwrap();
        let failed = forget_whatever(dir.path(), &held);
        std::fs::remove_file(stub.join("fail")).unwrap();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].message.contains("couldn't be reached"), "{}", failed[0].message);
        let item = item_name(dir.path()).unwrap();
        assert!(failed[0].message.contains(&Keychain::os().delete_command(&item)));
        // With one that answers, it deletes it.
        std::fs::create_dir_all(stub.join("items")).unwrap();
        let file = stub.join(format!("items/taskman-{item}"));
        std::fs::write(&file, "secret_mock").unwrap();
        assert!(forget_whatever(dir.path(), &held).is_empty());
        assert!(!file.exists());
    }

    #[test]
    fn each_config_folder_has_an_item_of_its_own_however_spelled() {
        let base = tempdir::Dir::new();
        let config = |p: &str| {
            let d = base.path().join(p);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let name = |config: &Path| item_name(&config.join("remote")).unwrap();
        let (a, b) = (config("a"), config("b"));
        // A hash of the folder as the system resolves it: fixed, as a login is found again by it.
        use sha2::{Digest, Sha256};
        let real = std::fs::canonicalize(&a).unwrap();
        let hash = Sha256::digest(real.as_os_str().as_encoded_bytes());
        let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
        assert_eq!(name(&a), format!("remote-{hex}"));
        assert!(crate::keychain::is_name(&name(&a)));
        assert_ne!(name(&a), name(&b));
        // The same through a link, or with `..`.
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert_eq!(name(&link), name(&a));
        assert_eq!(name(&b.join("..").join("a")), name(&a));
        // A relative TASKMAN_CONFIG names the current folder: not one every folder shares.
        let here = std::env::current_dir().unwrap();
        assert_eq!(item_name(Path::new("remote")).unwrap(), name(&here));
        // The default folder under two homes: two profiles.
        assert_ne!(name(&config("h1/.config/taskman")), name(&config("h2/.config/taskman")));
        // A folder the system can't resolve gets no name another could share.
        let e = item_name(&base.path().join("gone/remote")).unwrap_err();
        assert!(e.message.contains("couldn't find the config folder"), "{}", e.message);
        // Two profiles logged in on one PC: each keeps its own tokens, and forgets only its own.
        crate::keychain::stub();
        // Each a `remote` folder in a config folder of its own.
        let (a, b) = (tempdir::Dir::new(), tempdir::Dir::new());
        let (a_dir, b_dir) = (a.path().join("remote"), b.path().join("remote"));
        let (login_a, login_b) =
            (Login::new(&a_dir, Kept::Keychain), Login::new(&b_dir, Kept::Keychain));
        login_a.save(&tokens("secret_a1", "secret_r1", 3600)).unwrap();
        login_b.save(&tokens("secret_a2", "secret_r2", 3600)).unwrap();
        assert_eq!(login_a.load().unwrap().access_token, "secret_a1");
        assert_eq!(login_b.load().unwrap().access_token, "secret_a2");
        login_a.forget().unwrap();
        assert_eq!(login_b.load().unwrap().access_token, "secret_a2");
    }

    #[test]
    fn a_purge_deletes_only_what_this_folder_names_and_looks_where_it_cant_say() {
        let base = tempdir::Dir::new();
        token_file::make_dir(base.path(), MOVE_AWAY).unwrap();
        let dir = base.path().join("remote");
        let name = item_name(&dir).unwrap();
        let purge_item = |dir: &Path| purge_item(dir).unwrap();
        assert_eq!(purge_item(&dir), None, "no folder, no login");
        let look = |unsure| Some(PurgeItem::LookFor { name: name.clone(), unsure });
        std::fs::create_dir(&dir).unwrap();
        // No note and no key: logged out, so nothing to look for.
        std::fs::write(dir.join(LOCK_FILE), "").unwrap();
        assert_eq!(purge_item(&dir), None, "logged out");
        // A key and no note: a login under way, or a save cut short.
        std::fs::write(dir.join("id_ed25519"), "PRIVATE KEY FOR TESTS").unwrap();
        assert_eq!(purge_item(&dir), look(false), "no note");
        std::fs::write(dir.join(LOGIN_FILE), r#"{"tokens": "file"}"#).unwrap();
        assert_eq!(purge_item(&dir), None);
        std::fs::write(dir.join(LOGIN_FILE), r#"{"tokens": "keychain"}"#).unwrap();
        assert_eq!(purge_item(&dir), Some(PurgeItem::Delete(name.clone())));
        // What can't be read can't vouch.
        std::fs::write(dir.join(LOGIN_FILE), "{").unwrap();
        assert_eq!(purge_item(&dir), look(true));
        let link = base.path().join("linked");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert_eq!(purge_item(&link), look(true));
        // Looking: none installed, one that doesn't answer, none there, there.
        let keychain = Keychain::os();
        assert_eq!(look_for(&keychain, &name), Found::NoProgram);
        let stub = crate::keychain::stub();
        std::fs::write(stub.join("fail"), "No keyring.").unwrap();
        assert_eq!(look_for(&keychain, &name), Found::Unreachable);
        std::fs::remove_file(stub.join("fail")).unwrap();
        assert_eq!(look_for(&keychain, &name), Found::No);
        std::fs::create_dir_all(stub.join("items")).unwrap();
        std::fs::write(stub.join(format!("items/taskman-{name}")), "secret_mock").unwrap();
        assert_eq!(look_for(&keychain, &name), Found::Yes);
    }

    #[test]
    fn a_login_with_no_lifetime_noted_loads_and_renews_near_its_end() {
        let (_dir, login) = logged_in(3600);
        let now = util::now();
        let old = serde_json::json!({"access_token": "secret_a", "refresh_token": "secret_r",
            "expires_at": now + 150, "service": ONE});
        token_file::store_in(&login.dir, ITEM, &old.to_string()).unwrap();
        let stored = login.load().unwrap();
        assert_eq!(stored.lasts, 0);
        let by = Some(Instant::now() + Duration::from_secs(120));
        // Not renewed ahead of the wait, as one that lasts that long would be.
        assert!(good(&stored, None, by));
        assert!(!good(&Stored { lasts: 3600, ..stored }, None, by));
    }

    #[test]
    fn a_logout_is_not_told_to_run_itself() {
        let (dir, login) = logged_in(3600);
        std::fs::write(dir.path().join(ITEM), "{").unwrap();
        let message = login.load().unwrap_err().message;
        assert!(message.ends_with(AGAIN), "{message}");
        assert!(!without_advice(&message).contains("remote logout"), "{message}");
        std::fs::write(dir.path().join(LOGIN_FILE), "{").unwrap();
        let message = Login::read(dir.path()).err().unwrap().message;
        assert!(!without_advice(&message).contains("remote logout"), "{message}");
    }

    #[test]
    fn stored_tokens_never_print() {
        let s = Stored::from(&tokens("secret_a1", "secret_r1", 3600), None, 0);
        let shown = format!("{s:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }
}
