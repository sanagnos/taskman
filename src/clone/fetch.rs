//! Bringing a sandboxed session's work into the user's repository: its branch fetched from the
//! clone (`fetch`), through `git-upload-pack` in taskman's jail, into the record's `import` ref,
//! and the user's branch following it (`follow`) when it's still where taskman last set it. At
//! each turn's end (the sandboxed session's hook), when the user asks (a refresh), and before the
//! ticket's clone is removed. Every git here is a host command on the user's repository
//! (`make::user_git`); none runs in the clone, which only the jail reads.

use super::import::On;
use super::make::{checked_out_by, origin_default, ran, said, user_git};
use super::refs::{self, Op};
use super::{Found, Record};
use crate::git::NO_UPKEEP;
use crate::jail::{self, GitDir, Host};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a fetch the user asked for, or the one before removal, may take.
pub const FETCH_LIMIT: Duration = Duration::from_secs(120);

/// How much a ticket's fetches may bring in all, but the one before its clone is removed, which
/// mustn't be held back or the work could never come across; and how much a clone's objects may
/// take when they're measured, as a multiple of the user's own repository's past that.
const MAX_OBJECTS: u64 = if cfg!(test) { 1 << 20 } else { 2 << 30 };
const MAX_TIMES_OWN: u64 = 10;

/// The most memory the fetch's git, and what it runs, may take (`RLIMIT_AS`): index-pack sizes
/// each delta by what its header says, which the clone wrote.
const MAX_MEMORY: u64 = 4 << 30;

/// How long past its fetch's time the record's `import` ref may take to be set, and the least
/// time left the branch's following (`follow`) starts with: a turn's end's hook must end within
/// Claude Code's 5 s.
pub(crate) const IMPORT_GRACE: Duration = Duration::from_millis(300);
const FOLLOW_FLOOR: Duration = Duration::from_millis(300);

/// The most of a listing of the clone's branches that's read (`ls-remote`).
const LISTED_MOST: usize = 64 << 10;

/// What git is told the clone's path is: its jail serves the clone whatever path it's given
/// (`jail::upload_pack`), so this is only for git to have one.
const CLONE_URL: &str = "/taskman/clone";

/// The start of a quarantine folder's name, in the user's repository's `objects`, then the
/// record's id and a random part: what one fetch brings, before it's moved in (`fetch`).
pub(crate) const INCOMING: &str = "taskman-incoming-";

/// The settings every git on the user's repository here runs with. Nothing fetched from anywhere
/// the clone's configuration names: only the local protocol the clone is read by, no bundle or
/// packfile URIs; protocol v2, which serves a commit asked for by its id. And no commit-graph, nor
/// automatic gc or maintenance (`NO_UPKEEP`, which goes with it): each fetch adds a pack, and a
/// repack of the whole repository would run inside the fetch, past a turn's end's time, while the
/// objects aren't in yet. One thread for index-pack, and a bound on the user's packs mapped at
/// once, within `MAX_MEMORY`.
const QUIET: [&str; 18] = [
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.file.allow=always",
    "-c",
    "transfer.bundleURI=false",
    "-c",
    "fetch.uriProtocols=",
    "-c",
    "protocol.version=2",
    "-c",
    "fetch.writeCommitGraph=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "pack.threads=1",
    "-c",
    "core.packedGitLimit=1g",
];

/// Why a fetch is made, which decides what it may take the time to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// At a turn's end, in the hook's little time: the clone's objects aren't measured first, and
    /// the fetches so far count against `MAX_OBJECTS`.
    Turn,
    /// Asked for (a refresh): the clone's objects measured too.
    Asked,
    /// Before the clone is removed, once its session has stopped: measured, and not held back by
    /// what earlier fetches brought.
    Closing,
}

/// What a fetch brought: the commit the clone's branch was at, now at the record's `import` ref,
/// and why the user's branch didn't follow it, if it didn't (`follow`); or, when it did, what it
/// had before the clone that's no longer on it (`dropped`).
#[derive(Debug, PartialEq)]
pub struct Fetched {
    pub commit: String,
    pub kept: Option<String>,
    pub dropped: Option<String>,
}

/// Fetches `record`'s branch from its clone into its project's repository, within `limit` (each
/// git call gets what's left): the commit it's at, asked of the clone first (`ls-remote`), then
/// fetched by its id into a quarantine folder of the repository's objects, with no ref naming it,
/// its objects checked as they come (`fsckObjects`); measured there, and moved in only once under
/// the limit, then the record's `import` ref set to it and the branch following (`follow`). No
/// tag comes across, and nothing is checked out anywhere. The clone is read only by
/// `git-upload-pack` in taskman's jail, which shows it the clone's `.git` alone, bound by a
/// descriptor opened without following a link: a link or an `alternates` the session put there
/// leads only where it could read anyway. One fetch of a clone at a time (`Lock`), so a turn's end
/// and a refresh don't race. Err says why nothing came across.
pub fn fetch(host: &Host, record: &Record, why: Why, limit: Duration) -> Result<Fetched, String> {
    let until = Instant::now() + limit;
    // A turn's end doesn't wait: a refresh's fetch can take minutes. Its branch comes in at a
    // later turn's end, a refresh or the close; the start's sweep takes each lock a moment too.
    let _lock = match why {
        Why::Turn => Lock::try_take(host, &record.id)
            .ok_or("another fetch of its branch is running; it fetches again later")?,
        _ => Lock::take(host, &record.id, until)?,
    };
    settle_record(host, record, until)?;
    bring(host, record, why, until, &|| Ok(()))
}

/// Settles what a fetch of `record`'s stopped part-way left (`settle`), by `until`. The caller
/// holds the record's lock, before it does anything else under it.
pub(super) fn settle_record(host: &Host, record: &Record, until: Instant) -> Result<(), String> {
    let repo = &record.owner.repo;
    let folders = crate::git::project_folders(repo).map_err(|e| e.to_string())?;
    let (counted, reserved) = counter_files(host, &record.id);
    let left = || until.saturating_duration_since(Instant::now());
    // Asked only of a reservation a stop left, so the check that no git of the repository asks
    // for an object from elsewhere is made then; one that fails can't tell, which keeps it.
    let present = |commit: &str| {
        lazy_fetch_off(host, repo, &record.id, left()).ok()?;
        commit_present(host, repo, commit, left())
    };
    settle(&counted, &reserved, &folders.common.join("objects"), &present)
}

/// Record `id`'s byte counter and its reservation (`Reservation`).
fn counter_files(host: &Host, id: &str) -> (PathBuf, PathBuf) {
    let clones = host.state.join("clones");
    (clones.join(format!("{id}.bytes")), clones.join(format!("{id}.reserved")))
}

/// `fetch`'s work, the record's lock held and settled by the caller, by `until`: `still` is asked
/// before each ref is changed, and Err from it stops there, saying why.
pub(super) fn bring(
    host: &Host,
    record: &Record,
    why: Why,
    until: Instant,
    still: &dyn Fn() -> Result<(), String>,
) -> Result<Fetched, String> {
    let left = || until.saturating_duration_since(Instant::now());
    let repo = &record.owner.repo;
    let folders = crate::git::project_folders(repo).map_err(|e| e.to_string())?;
    let objects = folders.common.join("objects");
    // What a fetch of this record's that was stopped part-way left: the lock says none is
    // running.
    clear_quarantines(&objects, &record.id);
    let (counted, reserved) = counter_files(host, &record.id);
    let git_dir = clone_git_dir(record)?;
    // A shallow clone's server says which of its commits have no parents here, which git takes
    // without checking what they lead to; and objects in another folder of its own `.git` aren't
    // counted below. The connectivity check after the fetch is what holds, whatever's put here
    // meanwhile.
    // Empty lists of other folders name none: Claude Code's sandbox leaves an empty `alternates`
    // where it mounts over the path (`GitDir::holds_any`).
    let other = "takes objects from another folder, or its .git/objects can't be looked in";
    for (name, what, there) in [
        ("shallow", "is shallow", GitDir::holds as fn(&GitDir, &str) -> bool),
        ("objects/info/alternates", other, GitDir::holds_any),
        ("objects/info/http-alternates", other, GitDir::holds_any),
    ] {
        if there(&git_dir, name) {
            return Err(format!("its clone {what} (.git/{name}), so its branch isn't fetched"));
        }
    }
    super::make::not_shallow(&folders.common)?;
    if let Some(missing) = jail::missing_within(host, left()) {
        return Err(format!("taskman's jail doesn't run ({missing}), so its branch isn't fetched"));
    }
    lazy_fetch_off(host, repo, &record.id, left())?;
    // No git asks for an object from elsewhere from here on, `present`'s included.
    let present = |commit: &str| commit_present(host, repo, commit, left());
    let so_far = match std::fs::read_to_string(&counted).map(|t| t.trim().parse::<u64>()) {
        Ok(Ok(n)) => n,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        // Never read as none: counted again from what the clone holds now. That's a floor, not
        // what was brought (the session can have shrunk its clone since), and a recount that
        // fails stops the fetch.
        _ => {
            let n = objects_in_clone(host, &git_dir, left())?;
            set_count(&counted, n)?;
            n
        }
    };
    if why != Why::Closing && so_far > MAX_OBJECTS {
        return Err(format!(
            "its fetches have brought {} MiB, over the {} MiB taskman fetches for a ticket; \
             closing it fetches it once more",
            so_far >> 20,
            MAX_OBJECTS >> 20
        ));
    }
    // What this fetch may bring: what's left of the ticket's, or for the last one as much as the
    // clone may take.
    let mut most = MAX_OBJECTS - so_far.min(MAX_OBJECTS);
    if why != Why::Turn {
        let theirs = objects_in_clone(host, &git_dir, left())?;
        let mut own = user_git(host, repo)?;
        own.args(["count-objects", "-v"]);
        let own = ran(&mut own, None, left()).ok().and_then(|o| count(&o.stdout)).unwrap_or(0);
        let clone_most = MAX_OBJECTS.max(own.saturating_mul(MAX_TIMES_OWN));
        if theirs > clone_most {
            return Err(format!(
                "its clone's objects take {} MiB, over the {} MiB taskman fetches",
                theirs >> 20,
                clone_most >> 20
            ));
        }
        if why == Why::Closing {
            most = clone_most;
        }
    }
    let wanted = format!("refs/heads/{}", record.branch);
    let serving = jail::upload_pack(host, &git_dir)?;
    let (ask, branch) = (user_git(host, repo)?, &wanted);
    // Capped, and under the memory limit: since git 2.20 ls-remote sends no prefix for a name it's
    // given, and keeps of what's sent each ref that is the name or ends with it after a slash
    // (`refs/heads/x/refs/heads/eng-52`), of which a clone can hold millions. `--heads` has the
    // clone send only its branches, all the same.
    let listed = serving
        .run(left(), Some(LISTED_MOST), move |words| {
            let mut cmd = ask;
            cmd.args(QUIET)
                .args(NO_UPKEEP)
                .args(["ls-remote", "--heads"])
                .arg(upload_pack_arg(words));
            cmd.arg(CLONE_URL);
            cmd.arg(branch);
            limited(&mut cmd, None);
            cmd
        })
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::FileTooLarge => format!(
                "its clone lists more than {} KiB of branches named like {}; delete those to \
                 fetch it",
                LISTED_MOST >> 10,
                record.branch
            ),
            _ => failed("ls-remote", &e),
        })?;
    if !listed.status.success() {
        return Err(format!("git ls-remote failed: {}", said(&listed)));
    }
    let commit = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(_, name)| *name == wanted)
        .map(|(id, _)| id.to_string())
        .filter(|id| object_id(id))
        .ok_or_else(|| format!("{NO_BRANCH}{}", record.branch))?;
    let incoming = objects.join(format!("{INCOMING}{}-{}", record.id, random()?));
    let brought = (|| {
        std::fs::create_dir_all(incoming.join("pack"))
            .map_err(|e| format!("couldn't make a folder for the fetch: {e}"))?;
        let serving = jail::upload_pack(host, &git_dir)?;
        let mut cmd = user_git(host, repo)?;
        let (into, home, wanted) = (&incoming, &objects, &commit);
        // Stopped as it passed the size (`limited`), or found over it after.
        let over = |stopped: bool| {
            let how = if stopped { "was stopped as it passed" } else { "brought more than" };
            match why {
                Why::Closing => format!("the fetch {how} the {} MiB its clone may", most >> 20),
                _ => format!(
                    "the fetch {how} the {} MiB left of the {} MiB taskman fetches for a ticket; \
                     closing it fetches it once more",
                    most >> 20,
                    MAX_OBJECTS >> 20
                ),
            }
        };
        let got = serving
            .run(left(), None, move |words| {
                // Checked as each object comes. Both unpack limits, as `fetch.unpackLimit`
                // overrides `transfer.unpackLimit`, so what comes is one pack to measure.
                cmd.args(QUIET).args(NO_UPKEEP).args(["-c", "fetch.fsckObjects=true"]);
                cmd.args(["-c", "transfer.fsckObjects=true"]);
                cmd.args(["-c", "transfer.unpackLimit=1", "-c", "fetch.unpackLimit=1"]);
                cmd.args(["fetch", "--quiet", "--no-tags", "--no-recurse-submodules"]);
                cmd.arg("--no-write-fetch-head").arg(upload_pack_arg(words)).arg(CLONE_URL);
                cmd.arg(wanted);
                quarantined(&mut cmd, into, home);
                limited(&mut cmd, Some(most));
                cmd
            })
            .map_err(|e| failed("fetch", &e))?;
        let (brought, largest) =
            size(&incoming).map_err(|e| format!("couldn't measure what the fetch brought: {e}"))?;
        if !got.status.success() {
            // Ended by the file size it may write (`limited`): git says so, and the file is left
            // at that size. The clone can have git print the words (a config value that's wrong
            // says what it is), so not those alone.
            let text = String::from_utf8_lossy(&got.stderr);
            if text.contains("File too large") && largest >= most.max(1) {
                return Err(over(true));
            }
            return Err(format!("git fetch failed: {}", said(&got)));
        }
        if brought > most {
            return Err(over(false));
        }
        whole(host, repo, &commit, &incoming, &objects, left())?;
        let moves =
            moves(&incoming).map_err(|e| format!("couldn't list what the fetch brought: {e}"))?;
        let added = reserve(&reserved, &incoming, &objects, &moves, so_far, &commit)?;
        let total = so_far.saturating_add(added);
        #[cfg(test)]
        tests::dies_at(Step::Reserved);
        if let Err(e) = move_in(&incoming, &objects, &moves) {
            // Some may be in: counted if any is, or the next fetch does it.
            let _ = settle(&counted, &reserved, &objects, &present);
            return Err(e);
        }
        #[cfg(test)]
        tests::dies_at(Step::Moved);
        if added > 0 {
            set_count(&counted, total)?;
            #[cfg(test)]
            tests::dies_at(Step::Counted);
            unreserve(&reserved)?;
            #[cfg(test)]
            tests::dies_at(Step::Unreserved);
        }
        #[cfg(test)]
        if tests::LATE.get() {
            std::thread::sleep(left());
        }
        Ok(brought)
    })();
    let _ = std::fs::remove_dir_all(&incoming);
    brought?;
    // Its own few seconds, not just what's left: once the objects are in, the ref is what keeps
    // them from git's clean-up. A turn's end's hook mustn't pass Claude Code's 5 s, though: the
    // next fetch sets it then.
    let import = record.reference("import");
    let grace = (until + IMPORT_GRACE).saturating_duration_since(Instant::now());
    let by = Instant::now() + Duration::from_secs(5).min(grace);
    let set = || -> Result<(), String> {
        let was = refs::read(host, repo, &[&import], by)?.remove(0);
        let op = match was.as_deref() {
            Some(old) => Op::Update { name: &import, new: &commit, old },
            None => Op::Create { name: &import, new: &commit },
        };
        refs::change(host, repo, &[op], by)
    };
    still()?;
    set().map_err(|e| format!("couldn't set {import}: {e}"))?;
    #[cfg(test)]
    tests::dies_at(Step::Imported);
    // In, at `import`; the branch isn't moved after it.
    still().map_err(|e| format!("{e}; its commits are at {import}"))?;
    let kept = follow(host, record, &commit, until);
    #[cfg(test)]
    tests::dies_at(Step::Followed);
    let dropped = if kept.is_none() { dropped(host, record, &commit, until) } else { None };
    Ok(Fetched { commit, kept, dropped })
}

/// Says so when `commit`, which `record`'s adopted branch is now at, doesn't hold all the branch
/// had when the clone took it over: the session reset or rebased it, say, and those commits,
/// perhaps the user's own and nowhere else, are at the record's `before` ref (`make::branch`).
/// None where there's no such ref, or git can't tell in time.
fn dropped(host: &Host, record: &Record, commit: &str, until: Instant) -> Option<String> {
    let (repo, before) = (&record.owner.repo, record.reference("before"));
    let had = refs::read(host, repo, &[&before], until).ok()?[0].clone()?;
    let mut cmd = super::make::user_git(host, repo).ok()?;
    cmd.args(["merge-base", "--is-ancestor", &had, commit]);
    let o = super::make::ran(&mut cmd, None, until.saturating_duration_since(Instant::now()));
    // 1 is git's no; any other failure isn't an answer.
    (o.ok()?.status.code() == Some(1)).then(|| {
        format!(
            "{} no longer has all the commits it had before its session was sandboxed; they're at \
             {before}",
            record.branch
        )
    })
}

/// The most files a reservation names; past it, settling it counts its bytes whatever's in.
const RESERVED_FILES: usize = 64;

/// What a fetch is about to move in, written durably before it does: the bytes of the files it
/// adds (not those already there, which it leaves), the commit they bring, each file as named
/// under the objects folder with its size, and the counter's total once they're in. The record's
/// lock is held from before it's written to after it's gone, and its next holder settles one a
/// fetch stopped part-way left before anything else (`settle`), so wherever a fetch is stopped,
/// the counter comes to match what it put in the repository, and no fetch goes past its bound.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct Reservation {
    bytes: u64,
    total: u64,
    commit: String,
    files: Option<Vec<(String, u64)>>,
}

/// Writes the reservation for the files of `moves` not yet among `objects`, which bring `commit`,
/// the counter now at `so_far`, and says how many bytes they take: none, and nothing's written.
/// A file whose size can't be read refuses it: it's never counted as none.
fn reserve(
    reserved: &Path,
    incoming: &Path,
    objects: &Path,
    moves: &[PathBuf],
    so_far: u64,
    commit: &str,
) -> Result<u64, String> {
    let (mut files, mut bytes) = (Vec::new(), 0u64);
    for name in moves {
        if there(&objects.join(name))
            .map_err(|e| format!("couldn't see what the repository has: {e}"))?
        {
            continue;
        }
        let size = std::fs::symlink_metadata(incoming.join(name))
            .map_err(|e| format!("couldn't measure what the fetch brought: {e}"))?
            .len();
        bytes = bytes.saturating_add(size);
        files.push((name.to_string_lossy().into_owned(), size));
    }
    if bytes == 0 {
        return Ok(0);
    }
    let files = (files.len() <= RESERVED_FILES).then_some(files);
    let total = so_far.saturating_add(bytes);
    let r = Reservation { bytes, total, commit: commit.to_string(), files };
    let text = serde_json::to_vec(&r).map_err(|e| e.to_string());
    text.and_then(|t| crate::store::write_durable(reserved, &t).map_err(|e| e.to_string()))
        .map_err(|e| format!("couldn't reserve the fetch's bytes: {e}"))?;
    Ok(bytes)
}

/// Whether `id` is an object's id as git writes one: 40 or 64 hex digits, so never an option, a
/// revision's expression or a ref's name.
fn object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `commit` is in the user's repository at `repo`: None when that can't be told.
fn commit_present(host: &Host, repo: &Path, commit: &str, limit: Duration) -> Option<bool> {
    if !object_id(commit) {
        return None;
    }
    let mut cmd = user_git(host, repo).ok()?;
    cmd.args(["cat-file", "-e", commit]);
    limited(&mut cmd, None);
    let o = bounded(&mut cmd, limit).ok()?;
    // Not there: 1, and nothing said but, in a partial clone, that lazy fetching is off; anything
    // else can't be told.
    match o.status.code() {
        Some(0) => Some(true),
        Some(1) if lazy_judged(&String::from_utf8_lossy(&o.stderr)) == Lazy::Off => Some(false),
        _ => None,
    }
}

/// Sets the record's byte counter, durably.
fn set_count(counted: &Path, total: u64) -> Result<(), String> {
    crate::store::write_durable(counted, total.to_string().as_bytes())
        .map_err(|e| format!("couldn't count what the fetch brought: {e}"))
}

fn unreserve(reserved: &Path) -> Result<(), String> {
    match std::fs::remove_file(reserved) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("couldn't remove {}: {e}", reserved.display()))
        }
        _ => Ok(()),
    }
}

/// Settles the reservation a fetch stopped part-way left, if there is one. The counter is set to
/// its total when its commit is in the repository, as `present` says, or that can't be told:
/// whatever's become of its files since (the user's git may have repacked them). Else to its
/// total less the sizes of its files not among `objects`, so a move stopped part-way counts
/// only what got in. Values, not additions, so settling again, after a stop part-way through
/// this, comes to the same.
fn settle(
    counted: &Path,
    reserved: &Path,
    objects: &Path,
    present: &dyn Fn(&str) -> Option<bool>,
) -> Result<(), String> {
    let text = match std::fs::read(reserved) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("couldn't read {}: {e}", reserved.display())),
    };
    let r: Reservation = serde_json::from_slice(&text).map_err(|e| {
        format!("{} isn't one taskman wrote ({e}); remove it to fetch again", reserved.display())
    })?;
    // A file that can't be looked at isn't gone: the reservation stays for a later settle.
    let out = |files: &Vec<(String, u64)>| -> Result<u64, String> {
        let mut gone = 0u64;
        for (f, size) in files {
            let path = objects.join(f);
            if !there(&path).map_err(|e| format!("couldn't look at {}: {e}", path.display()))? {
                gone = gone.saturating_add(*size);
            }
        }
        Ok(gone)
    };
    let total = match (present(&r.commit), &r.files) {
        (Some(false), Some(files)) => r.total.saturating_sub(out(files)?),
        _ => r.total,
    };
    set_count(counted, total)?;
    #[cfg(test)]
    tests::dies_at(Step::Settled);
    unreserve(reserved)
}

/// Whether there's a file at `path`: only its absence is no, and anything else that stops it
/// being looked at is an error, never taken for either.
fn there(path: &Path) -> std::io::Result<bool> {
    let looked = std::fs::symlink_metadata(path);
    #[cfg(test)]
    let looked = match tests::STAT_FAILS
        .with_borrow_mut(|f| f.take_if(|end| path.to_string_lossy().ends_with(*end)).is_some())
    {
        true => Err(std::io::Error::from_raw_os_error(libc::EIO)),
        false => looked,
    };
    match looked {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The durable writes of a fetch's count, where a test can have it stop as a kill would.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    Reserved,
    Partly,
    Moved,
    Counted,
    Unreserved,
    Settled,
    Imported,
    Followed,
    Published,
}

/// Has `cmd`, git on the user's repository, write the objects it gets into `into`, a quarantine
/// folder, reading the repository's own from `objects` too, and look for no object anywhere else
/// (no lazy fetch from a promisor remote, for ids the clone chose; `lazy_fetch_off`).
fn quarantined(cmd: &mut std::process::Command, into: &Path, objects: &Path) {
    cmd.env("GIT_OBJECT_DIRECTORY", into);
    cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", quote_c(objects));
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
}

/// A path as git reads an entry of `GIT_ALTERNATE_OBJECT_DIRECTORIES`: in double quotes,
/// C-style, so a `:` in it doesn't split it.
fn quote_c(path: &Path) -> std::ffi::OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut out = vec![b'"'];
    for &b in path.as_os_str().as_bytes() {
        match b {
            b'"' | b'\\' => out.extend([b'\\', b]),
            0..0x20 | 0x7f => out.extend(format!("\\{b:03o}").bytes()),
            _ => out.push(b),
        }
    }
    out.push(b'"');
    std::ffi::OsString::from_vec(out)
}

/// Holds git on the user's repository, and what it runs, to `MAX_MEMORY`, and with `most` to
/// writing no file bigger than that many bytes (a fetch's pack): past either, it's ended. git
/// reads objects a clone chose, a tree of tens of millions of entries say, so each git that does
/// runs so. Each limit, soft and hard, is the stricter of taskman's and the one taskman was given:
/// a process may lower its hard limit but never raise it, so taskman's alone would fail under a
/// lower one, and a soft limit set lower than taskman's is kept.
fn limited(cmd: &mut std::process::Command, most: Option<u64>) {
    use std::os::unix::process::CommandExt;
    let size = most.map(|m| (libc::RLIMIT_FSIZE, stricter(libc::RLIMIT_FSIZE, m.max(1))));
    let memory = (libc::RLIMIT_AS, stricter(libc::RLIMIT_AS, MAX_MEMORY));
    let file_limited = most.is_some();
    // SAFETY: the closure runs in the child between fork and exec, and calls only signal, which
    // is async-signal-safe, and setrlimit, which glibc and musl make a bare prlimit64 system call,
    // taking no lock and allocating nothing; `last_os_error` doesn't allocate either.
    unsafe {
        cmd.pre_exec(move || {
            // A write past the size then fails with EFBIG, "File too large", which git says,
            // where SIGXFSZ would end index-pack with only "invalid index-pack output" from fetch.
            if file_limited && libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            for (what, lim) in size.into_iter().chain([memory]) {
                if libc::setrlimit(what, &lim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// The limit on `what` at `to`, its soft and hard limits each no higher than this process's,
/// which its children inherit; `to` for both when they can't be read.
fn stricter(what: Resource, to: u64) -> libc::rlimit {
    let mut now = libc::rlimit { rlim_cur: to, rlim_max: to };
    // SAFETY: getrlimit writes only the struct it's given.
    if unsafe { libc::getrlimit(what, &mut now) } != 0 {
        return libc::rlimit { rlim_cur: to, rlim_max: to };
    }
    libc::rlimit { rlim_cur: to.min(now.rlim_cur), rlim_max: to.min(now.rlim_max) }
}

/// What setrlimit and getrlimit take for a resource: an enum on glibc, an int elsewhere.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
type Resource = libc::__rlimit_resource_t;
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
type Resource = libc::c_int;

/// Checks that what a fetch brought into `incoming` makes `commit` whole in the user's
/// repository: a commit, every object it leads to there. git's own check after a fetch is
/// skipped when the clone says it's shallow, taking its word for which commits have no parents.
fn whole(
    host: &Host,
    repo: &Path,
    commit: &str,
    incoming: &Path,
    objects: &Path,
    limit: Duration,
) -> Result<(), String> {
    let until = Instant::now() + limit;
    let left = || until.saturating_duration_since(Instant::now());
    let mut kind = user_git(host, repo)?;
    kind.args(["cat-file", "-t", commit]);
    quarantined(&mut kind, incoming, objects);
    limited(&mut kind, None);
    let o = bounded(&mut kind, left())?;
    if !o.status.success() || o.stdout != b"commit\n" {
        return Err("its branch doesn't name a commit".into());
    }
    let mut walk = user_git(host, repo)?;
    walk.args(["rev-list", "--objects", "--quiet", commit, "--not", "--all"]);
    quarantined(&mut walk, incoming, objects);
    limited(&mut walk, None);
    let o = bounded(&mut walk, left())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!("its clone's history is incomplete (a shallow clone?): {}", said(&o)))
    }
}

/// `cmd`, a git reading what the clone chose (its objects), with what it writes bounded
/// (`proc::run_bounded`).
fn bounded(
    cmd: &mut std::process::Command,
    limit: Duration,
) -> Result<std::process::Output, String> {
    crate::proc::run_bounded(cmd, limit, None).map_err(|e| format!("could not run git: {e}"))
}

/// Ok when nothing a fetch or a check asks of the user's repository at `repo` can be fetched
/// from anywhere: it isn't a partial clone, or its git honours `GIT_NO_LAZY_FETCH`
/// (`probe_lazy_fetch`). A git that ignores the variable would ask the promisor remote for ids the
/// clone chose. Within `limit`, the probe's calls included.
pub(super) fn lazy_fetch_off(
    host: &Host,
    repo: &Path,
    id: &str,
    limit: Duration,
) -> Result<(), String> {
    let until = Instant::now() + limit;
    let mut cmd = user_git(host, repo)?;
    cmd.args(["config", "--get-regexp", r"^extensions\.partialclone$|^remote\..*\.promisor$"]);
    let o = ran(&mut cmd, None, limit)?;
    let git = crate::untrusted::path(&host.programs.git);
    match o.status.code() {
        Some(1) => Ok(()),
        Some(0) => match probe_lazy_fetch(host, id, until) {
            Lazy::Off => Ok(()),
            Lazy::Fetches(seen) => Err(format!(
                "your repository is a partial clone, and its git ({git}) still tries to fetch a \
                 missing object when told not to ({seen}), so the clone could have it \
                 fetch what it names: use a git that honours GIT_NO_LAZY_FETCH (2.44 or later)"
            )),
            Lazy::Unknown(why) => Err(format!(
                "your repository is a partial clone, and taskman couldn't tell whether its git \
                 ({git}) fetches missing objects when told not to ({why}); it asks again at the \
                 next fetch"
            )),
        },
        _ => Err(format!("git couldn't read your repository's settings: {}", said(&o))),
    }
}

/// What the host's git does for a missing object under `GIT_NO_LAZY_FETCH` (`probe_lazy_fetch`).
#[derive(Clone, Debug, PartialEq)]
enum Lazy {
    /// It says the object is missing and fetches nothing (perhaps with a warning that lazy
    /// fetching is off).
    Off,
    /// It tried to fetch: what it said of it.
    Fetches(String),
    /// The probe couldn't run to the end: why.
    Unknown(String),
}

/// The warning git prints when it honours `GIT_NO_LAZY_FETCH` and an object is missing (git 2.44,
/// and distributions' earlier gits with the change).
const LAZY_OFF_WARNING: &str = "lazy fetching disabled";

/// What the host's git does for a missing object under `GIT_NO_LAZY_FETCH`, by `until`: asked of a
/// partial clone of taskman's own whose promisor remote isn't there, with every transport
/// refused. Judged by what it does, not its version: one that honours the variable says only that
/// the object is missing (and may warn that lazy fetching is off); one that doesn't tries the
/// remote, which fails. A definite answer is kept for that git, as it's found (its path, size and
/// time), in the state folder and in memory, by that folder too: a process with another state
/// folder (a test's) has the answer written in its own.
fn probe_lazy_fetch(host: &Host, id: &str, until: Instant) -> Lazy {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(PathBuf, String, bool)>> = Mutex::new(Vec::new());
    let git = &host.programs.git;
    let key = std::fs::metadata(git).ok().map(|m| {
        use std::os::unix::fs::MetadataExt;
        format!("{}\t{}.{}\t{}", m.len(), m.mtime(), m.mtime_nsec(), git.to_string_lossy())
    });
    let saved = host.state.join("clones").join("lazy-fetch-probe");
    if let Some(key) = &key {
        let mine = |(state, k, _): &&(PathBuf, String, bool)| *state == host.state && k == key;
        let known = SEEN.lock().ok().and_then(|s| s.iter().find(mine).map(|e| e.2));
        let known = known.or_else(|| {
            let text = std::fs::read_to_string(&saved).ok()?;
            text.lines().find_map(|l| match l.split_once('\t') {
                Some(("yes", k)) if k == key => Some(true),
                Some(("no", k)) if k == key => Some(false),
                _ => None,
            })
        });
        match known {
            Some(true) => return Lazy::Off,
            Some(false) => {
                return Lazy::Fetches("as it did when taskman last asked it".into());
            }
            None => {}
        }
    }
    let found = lazy_fetch_seen(host, id, until);
    let yes = match &found {
        Lazy::Off => true,
        Lazy::Fetches(_) => false,
        Lazy::Unknown(_) => return found,
    };
    if let Some(key) = key {
        if let Ok(mut s) = SEEN.lock() {
            s.push((host.state.clone(), key.clone(), yes));
        }
        // One line per git, the last found first; a damaged file is only asked again.
        let old = std::fs::read_to_string(&saved).unwrap_or_default();
        let mut lines = vec![format!("{}\t{key}", if yes { "yes" } else { "no" })];
        lines.extend(
            old.lines()
                .filter(|l| l.split_once('\t').is_some_and(|(_, k)| k != key))
                .take(15)
                .map(str::to_string),
        );
        let _ = crate::store::write_unsynced(&saved, (lines.join("\n") + "\n").as_bytes());
    }
    found
}

/// `probe_lazy_fetch`'s look, made each time it's asked, for record `id`'s fetch, which holds its
/// lock.
fn lazy_fetch_seen(host: &Host, id: &str, until: Instant) -> Lazy {
    let left = || until.saturating_duration_since(Instant::now());
    let probe = match Probe::make(&host.state.join("clones"), id) {
        Ok(probe) => probe,
        Err(e) => return Lazy::Unknown(format!("couldn't make a folder to ask it in: {e}")),
    };
    let dir = probe.dir.clone();
    let run = |args: &[&str], input: Option<String>| -> Result<std::process::Output, String> {
        // Named, not found from a working folder: a git that finds bare repositories only when
        // named (`safe.bareRepository=explicit`) finds this one.
        let mut cmd = host.own_git();
        cmd.arg("--git-dir").arg(&dir).args(["-c", "protocol.allow=never"]).args(args);
        cmd.env("GIT_NO_LAZY_FETCH", "1");
        let o = ran(&mut cmd, input, left())?;
        if o.status.success() {
            Ok(o)
        } else {
            Err(format!("git {} failed: {}", args[0], said(&o)))
        }
    };
    let found = (|| -> Result<Lazy, String> {
        run(&["init", "-q", "--bare", "--template=", &dir.to_string_lossy()], None)?;
        let none = dir.join("none").to_string_lossy().into_owned();
        for (k, v) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.url", &none),
            ("remote.origin.promisor", "true"),
        ] {
            run(&["config", k, v], None)?;
        }
        let id = "1".repeat(40);
        let o = run(&["cat-file", "--batch-check"], Some(format!("{id}\n")))?;
        if o.stdout != format!("{id} missing\n").as_bytes() {
            return Err(format!("git said {:?}", String::from_utf8_lossy(&o.stdout)));
        }
        Ok(lazy_judged(&String::from_utf8_lossy(&o.stderr)))
    })();
    drop(probe);
    found.unwrap_or_else(Lazy::Unknown)
}

/// The start of the name of a folder `lazy_fetch_seen` asks git in, in the state's `clones`:
/// `probe-<record's id>-<random>`.
const PROBE: &str = "probe-";

/// The file in a probe's folder that marks it as one, holding its random part: only a folder
/// holding it is ever removed as a probe's.
const PROBE_MARK: &str = "taskman-probe";

/// A probe's folder, made by this process where nothing was, and removed when it's dropped,
/// so nothing of anyone else's is touched: never one that was there before, whatever its name.
struct Probe {
    dir: PathBuf,
    mark: String,
}

impl Probe {
    /// Makes record `id`'s probe folder in `clones`, marked; Err when one can't be made there,
    /// something at its name included.
    fn make(clones: &Path, id: &str) -> std::io::Result<Probe> {
        let mark = crate::util::random_hex()?;
        Probe::make_named(clones, id, &mark)
    }

    fn make_named(clones: &Path, id: &str, mark: &str) -> std::io::Result<Probe> {
        let dir = clones.join(format!("{PROBE}{id}-{mark}"));
        std::fs::create_dir(&dir)?;
        // Made: it's this process's, marked as it to be removed by that mark alone.
        let probe = Probe { dir, mark: mark.to_string() };
        std::fs::write(probe.dir.join(PROBE_MARK), mark)?;
        Ok(probe)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        remove_probe(&self.dir, &self.mark);
    }
}

/// Removes the probe's folder `dir` when it's one marked `mark`, as made, and a folder, not a
/// link to one.
fn remove_probe(dir: &Path, mark: &str) {
    let folder = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    if folder && std::fs::read_to_string(dir.join(PROBE_MARK)).is_ok_and(|m| m == mark) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Removes what probes of records no longer in this state (`ids` are those that are) left in
/// `clones`, ended part-way (a hook killed): each a folder by its name and mark, under its record's
/// lock, so none that may still run is touched; one whose lock is held is left for the next time.
/// A probe of a record that's there stays until its record goes. At taskman's start, on a worker.
pub fn clear_probes(host: &Host, clones: &Path, ids: &[String]) {
    remove_probes(host, clones, |id| !ids.iter().any(|i| i == id));
}

/// Removes what probes of record `id` left, as the record goes (`clear_probes`' rules).
pub fn clear_record_probes(host: &Host, id: &str) {
    remove_probes(host, &host.state.join("clones"), |of| of == id);
}

/// Removes record `id`'s files beside its folder once the record is gone: its byte counter and
/// reservation, its import's generation wanted, outcome and marker (`import`), and what a write of
/// any cut short left (`store::write_atomic`'s `<id>.<pid>.<n>.tmp`). Under its lock: none if a
/// fetch holds it.
pub fn clear_record_files(host: &Host, id: &str) {
    let clones = host.state.join("clones");
    let Some(_held) = Lock::try_take(host, id) else { return };
    for e in std::fs::read_dir(&clones).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(id)?.strip_prefix('.')) else {
            continue;
        };
        let named = ["bytes", "reserved", "wanted", "result", "importing"].contains(&rest);
        if named || rest.ends_with(".tmp") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn remove_probes(host: &Host, clones: &Path, of: impl Fn(&str) -> bool) {
    for e in std::fs::read_dir(clones).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some((id, mark)) = name.to_str().and_then(probe_name) else { continue };
        if of(id)
            && let Some(_held) = Lock::try_take(host, id)
        {
            let path = e.path();
            remove_probe(&path, mark);
            // Ended before it was marked, it's empty: `rmdir` takes only an empty folder, never a
            // link or one holding anything.
            let _ = std::fs::remove_dir(&path);
        }
    }
}

/// A probe folder's name's record id and mark, if it's one's.
fn probe_name(name: &str) -> Option<(&str, &str)> {
    let (id, mark) = name.strip_prefix(PROBE)?.split_once('-')?;
    (hex16(id) && hex16(mark)).then_some((id, mark))
}

/// What git's warnings for a missing object under `GIT_NO_LAZY_FETCH` say it did: nothing but the
/// warning that lazy fetching is off says it fetched nothing, and words of a fetch tried (refused
/// here, as no protocol is allowed) say it did. Anything else is Unknown, which isn't saved: a
/// later git's new notice, or a passing error, is asked about again rather than held against it.
fn lazy_judged(stderr: &str) -> Lazy {
    let other: Vec<&str> =
        stderr.lines().filter(|l| !l.trim().is_empty() && !l.contains(LAZY_OFF_WARNING)).collect();
    let said = || crate::untrusted::line(other.join("; ").trim()).to_string();
    let tried = |l: &&str| {
        let l = l.to_ascii_lowercase();
        ["could not fetch", "not allowed", "fatal:"].iter().any(|sign| l.contains(sign))
    };
    if other.is_empty() {
        Lazy::Off
    } else if other.iter().any(tried) {
        Lazy::Fetches(format!("it said: {}", said()))
    } else {
        Lazy::Unknown(format!("it said: {}", said()))
    }
}

/// The record's clone's `.git`, opened for the jail (`GitDir`), once its folder is seen to be the
/// record's own (`observe`) and the one opened is that folder.
fn clone_git_dir(record: &Record) -> Result<GitDir, String> {
    let shown = crate::untrusted::path(&record.path);
    match super::observe(record).at_path {
        Found::Ours { sealed: false, token } if token || super::has_birth(record) => {}
        Found::Ours { sealed: true, .. } => {
            return Err(format!("its clone at {shown} is closed off, so its branch isn't fetched"));
        }
        Found::Absent => return Err(format!("its clone at {shown} is gone")),
        Found::Unknown(why) => return Err(why),
        _ => return Err(super::not_ours(record, false)),
    }
    let git_dir = GitDir::open(&record.real).map_err(|e| {
        format!("its clone's .git can't be read ({e}), so its branch isn't fetched")
    })?;
    let device = super::boot().map(|boot| super::Device { dev: git_dir.root.0, boot });
    if !reopened(record, git_dir.root.1, device) {
        return Err(format!("the folder at {shown} changed as it was opened; try again"));
    }
    Ok(git_dir)
}

/// Whether the folder reopened (its inode `ino`, and its `device` in this boot) is the one
/// `observe` found `record`'s: the same inode, and the same device in the boot its device was seen
/// in (`same`); its birth time was looked at just before.
fn reopened(record: &Record, ino: u64, device: Option<super::Device>) -> bool {
    let now = super::Identity { ino, birth: None, device };
    record.identity.is_some_and(|id| super::same(&super::Identity { birth: None, ..id }, &now))
}

/// git's `--upload-pack` with the jail's words.
fn upload_pack_arg(words: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut arg = std::ffi::OsString::from("--upload-pack=");
    arg.push(words);
    arg
}

/// What starts the reason when the clone has no ticket branch (the session deleted or renamed
/// it): a try again won't bring it back, unless the session makes it again.
pub(super) const NO_BRANCH: &str = "its clone has no branch ";

/// The longest branch name `head` takes as one: a longer one reads as unknown.
const HEAD_MOST: usize = 256;

/// Where `record`'s clone's HEAD is, as git in taskman's jail reads it (`git_in_clone`), by
/// `until`: on a branch, or detached; None when that can't be told.
pub(super) fn head(host: &Host, record: &Record, until: Instant) -> Option<On> {
    let git_dir = clone_git_dir(record).ok()?;
    let left = until.saturating_duration_since(Instant::now());
    // Capped, as ls-remote is: past a name `on` takes, it's stopped, and can't be told.
    let args = ["symbolic-ref", "-q", "HEAD"];
    let o = jail::git_in_clone(host, &git_dir, &args, left, Some(HEAD_MOST + 16)).ok()?;
    on(o.status.code()?, &o.stdout)
}

/// Where HEAD is, from `git symbolic-ref -q HEAD`'s exit `code` and output, which are the
/// session's: 1 is a detached HEAD; 0 names the ref, a branch shown by its name alone.
fn on(code: i32, out: &[u8]) -> Option<On> {
    match code {
        1 => Some(On::Detached),
        0 => {
            let name = std::str::from_utf8(out).ok()?.strip_suffix('\n')?;
            let fine = !name.is_empty() && name.len() <= HEAD_MOST && !name.contains('\n');
            fine.then(|| On::Branch(name.strip_prefix("refs/heads/").unwrap_or(name).into()))
        }
        _ => None,
    }
}

/// What a git call that couldn't run says.
fn failed(what: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::TimedOut => format!("git {what} took too long"),
        _ => format!("could not run git {what}: {e}"),
    }
}

/// 16 random hex digits, for a quarantine folder's name.
fn random() -> Result<String, String> {
    crate::util::random_hex().map_err(|e| format!("couldn't name a folder for the fetch: {e}"))
}

/// How many bytes the clone's objects take, as git counts them in the jail (`count`).
fn objects_in_clone(host: &Host, git_dir: &GitDir, limit: Duration) -> Result<u64, String> {
    let o = jail::git_in_clone(host, git_dir, &["count-objects", "-v"], limit, None)
        .map_err(|e| failed("count-objects", &e))?;
    match o.status.success().then(|| count(&o.stdout)).flatten() {
        Some(n) => Ok(n),
        None => {
            Err("taskman couldn't measure its clone's objects, so its branch isn't fetched".into())
        }
    }
}

/// The bytes `git count-objects -v` says the objects take: loose, packed and garbage, which it
/// gives in KiB. None when it doesn't say.
fn count(out: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(out);
    let mut total = 0u64;
    let mut seen = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        if matches!(key.trim(), "size" | "size-pack" | "size-garbage") {
            total = total.saturating_add(value.trim().parse::<u64>().ok()?.saturating_mul(1024));
            seen = true;
        }
    }
    seen.then_some(total)
}

/// Bytes in the files under `dir`, a folder taskman made, links not followed: in all, and in the
/// largest. Nothing when there's no `dir`; a folder or file that can't be read or looked at is an
/// error, never a part left out.
pub(crate) fn size(dir: &Path) -> std::io::Result<(u64, u64)> {
    let (mut total, mut largest) = (0u64, 0u64);
    if !there(dir)? {
        return Ok((0, 0));
    }
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d)? {
            let path = e?.path();
            let m = std::fs::symlink_metadata(&path)?;
            if m.is_dir() {
                todo.push(path);
            } else {
                total = total.saturating_add(m.len());
                largest = largest.max(m.len());
            }
        }
    }
    Ok((total, largest))
}

/// What a fetch brought into `incoming` moves to among the repository's objects at `objects`, in
/// order: each pack's index last, so git never sees a pack before it's whole (its data, then its
/// reverse index), and loose objects as they are. Each as named under both folders.
fn moves(incoming: &Path) -> std::io::Result<Vec<PathBuf>> {
    // No pack folder: no packs. One that can't be read entirely is an error, never a list short.
    let mut packs = Vec::new();
    if there(&incoming.join("pack"))? {
        for e in std::fs::read_dir(incoming.join("pack"))? {
            let p = Path::new("pack").join(e?.file_name());
            if p.extension().is_some_and(|x| ["pack", "rev", "idx"].iter().any(|k| x == *k)) {
                packs.push(p);
            }
        }
    }
    let rank = |p: &PathBuf| {
        ["pack", "rev", "idx"].iter().position(|k| p.extension().is_some_and(|x| x == *k))
    };
    packs.sort_by_key(rank);
    for d in std::fs::read_dir(incoming)? {
        let d = d?;
        let name = d.file_name().to_string_lossy().to_string();
        if name.len() != 2 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        for f in std::fs::read_dir(d.path())? {
            packs.push(Path::new(&name).join(f?.file_name()));
        }
    }
    Ok(packs)
}

/// Moves `moves` from `incoming` to `objects`. One already there is left, as its name is its
/// content (`put`).
fn move_in(incoming: &Path, objects: &Path, moves: &[PathBuf]) -> Result<(), String> {
    for name in moves {
        let to = objects.join(name);
        if let Some(dir) = to.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        put(&incoming.join(name), &to)
            .map_err(|e| format!("couldn't move the fetched objects in: {e}"))?;
        #[cfg(test)]
        tests::dies_at(Step::Partly);
    }
    Ok(())
}

/// Puts the file at `from` at `to`, never replacing one there, as git moves an object in
/// (`finalize_object_file`): linked, then its old name dropped; where the drive takes no links
/// (some network and FUSE drives, FAT), renamed without replacing. Where it takes neither, Err:
/// a plain rename once nothing is seen there could still replace a file another fetch put there
/// meanwhile, so the preflight refuses such a drive (`sandbox::layout::moves`).
pub(crate) fn put(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let linked = {
        #[cfg(test)]
        let refused = tests::NO_LINKS.get() > 0;
        #[cfg(not(test))]
        let refused = false;
        if refused {
            Err(std::io::Error::from_raw_os_error(libc::EPERM))
        } else {
            std::fs::hard_link(from, to)
        }
    };
    match linked {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => match rename_new(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {
                return Err(std::io::Error::other(
                    "the drive takes neither a hard link nor a rename that won't replace a file",
                ));
            }
            Err(e) => return Err(e),
        },
    }
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Renames `from` to `to` unless something is there (`RENAME_NOREPLACE`). Through the system
/// call itself, as musl's C library has no `renameat2` to link to; its `syscall`, as glibc's, sets
/// `errno` and returns -1 on failure.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    #[cfg(test)]
    if tests::NO_LINKS.get() > 1 {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    let c =
        |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
    let (from, to) = (c(from)?, c(to)?);
    // `syscall` reads each argument as a long, so the ints are widened here.
    let (here, flags) =
        (libc::c_long::from(libc::AT_FDCWD), libc::c_long::from(libc::RENAME_NOREPLACE));
    // SAFETY: both are NUL-terminated paths that live through the call.
    let r = unsafe {
        libc::syscall(libc::SYS_renameat2, here, from.as_ptr(), here, to.as_ptr(), flags)
    };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Moves `record`'s branch to `commit`, with its `set` ref, in one transaction, by `until`, when
/// it may (docs/design.md): taskman made it (its `set` ref is there), it's where taskman last set
/// it, it isn't the default branch, as saved or as origin's `HEAD` says now (one that can't be
/// read counts as it), and no checkout uses it (`make::checked_out`). Why it didn't, when it
/// didn't: the commits are at the record's `import` ref all the same. One already at `commit` is
/// left as it is, its `set` ref too: only the transaction that moves the branch moves `set`.
pub fn follow(host: &Host, record: &Record, commit: &str, until: Instant) -> Option<String> {
    // Whether it may move isn't known yet, so this says nothing of whether it will.
    let late = |import: &str, b: &str| {
        format!(
            "its commits are at {import}; there wasn't time to move {b}, so the next fetch tries"
        )
    };
    let left = || until.saturating_duration_since(Instant::now());
    let repo = &record.owner.repo;
    let b = &record.branch;
    let heads = format!("refs/heads/{b}");
    let set = record.reference("set");
    let import = record.reference("import");
    // Too late to read the branch, check and move it: a turn's end's hook would pass its time.
    if left() < FOLLOW_FLOOR {
        return Some(late(&import, b));
    }
    let kept = |why: &str| Some(format!("its commits are at {import}, as {b} {why}"));
    // A symbolic one is refused here, as it is by the transaction.
    let (now, last) = match refs::read(host, repo, &[&heads, &set], until) {
        Ok(found) => (found[0].clone(), found[1].clone()),
        Err(why) => return kept(&format!("couldn't be read ({})", String::from(why))),
    };
    // Already there, whoever moved it: `set` stays where taskman last set it, so a branch the user
    // moved is still theirs at the next commit.
    if now.as_deref() == Some(commit) {
        return None;
    }
    let Some(last) = last else { return kept("isn't a branch taskman made for this ticket") };
    let Some(now) = now else { return kept("was deleted since taskman made it") };
    if now != last {
        return kept("moved since taskman last set it");
    }
    if *b == record.default {
        return kept("is the default branch");
    }
    match origin_default(host, repo, left()) {
        Ok(Some(d)) if d == *b => return kept("is origin's default branch"),
        Ok(_) => {}
        Err(why) => return kept(&format!("may be the default branch: {why}")),
    }
    if let Some(why) = checked_out_by(repo, b, left()) {
        return kept(&format!("isn't moved: {why}"));
    }
    #[cfg(test)]
    if tests::SLOW_CHECKS.get() {
        let gate = until.checked_sub(FOLLOW_FLOOR / 2).unwrap_or(until);
        std::thread::sleep(gate.saturating_duration_since(Instant::now()));
    }
    // Again, as the checks took some: a transaction stopped part-way can move the branch and not
    // `set`, which then reads as the user's move.
    if left() < FOLLOW_FLOOR {
        return Some(late(&import, b));
    }
    let moved = [
        Op::Update { name: &heads, new: commit, old: &now },
        Op::Update { name: &set, new: commit, old: &now },
    ];
    match refs::change(host, repo, &moved, until) {
        Ok(()) => None,
        Err(why) => kept(&format!("couldn't be moved ({why}); it's tried again at the next fetch")),
    }
}

/// Clears what fetches of records `ids`, this state's, stopped part-way left in the repository at
/// `repo`: their quarantine folders, each only while no fetch holds its record's lock, so none is
/// cleared under a fetch. Another state folder's records (another taskman's, a test's) have ids
/// of their own, and their locks elsewhere: theirs are left. What's in one no ref names. At
/// taskman's start, on a worker.
pub fn sweep(host: &Host, repo: &Path, ids: &[String]) {
    let Ok(folders) = crate::git::project_folders(repo) else { return };
    let objects = folders.common.join("objects");
    for id in ids {
        // Held while they're deleted, so no fetch starts into one meanwhile.
        if let Some(_held) = Lock::try_take(host, id) {
            clear_quarantines(&objects, id);
        }
    }
}

/// Deletes record `id`'s quarantine folders in `objects`, named as `fetch` names them, never
/// anything else. The caller holds the record's lock.
fn clear_quarantines(objects: &Path, id: &str) {
    for e in std::fs::read_dir(objects).into_iter().flatten().flatten() {
        let name = e.file_name();
        let ours = name.to_str().and_then(|n| n.strip_prefix(INCOMING)).is_some_and(|rest| {
            rest.split_once('-').is_some_and(|(of, random)| of == id && hex16(random))
        });
        // A folder, never what a link leads to.
        if ours && hex16(id) && e.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Whether `s` is 16 lowercase hex digits, as a record's id and a quarantine's random part are.
fn hex16(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One fetch of a clone at a time, across taskman and its hooks: a file lock in taskman's state,
/// by the record's id. Held until it's dropped.
pub(super) struct Lock {
    file: std::fs::File,
}

impl Drop for Lock {
    /// Let go of at once: a child forked meanwhile on another thread holds a copy of the
    /// descriptor until it runs its program, and a flock goes only when every copy is closed, or
    /// one is unlocked.
    fn drop(&mut self) {
        // SAFETY: flock on the descriptor this lock owns; it reads or writes no memory.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Lock {
    fn open(host: &Host, id: &str) -> std::io::Result<std::fs::File> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(std::io::Error::other("not a record's id"));
        }
        let dir = host.state.join("clones");
        std::fs::create_dir_all(&dir)?;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{id}.lock")))
    }

    /// Whether the lock was taken: false when another holds it, Err for any other failure.
    fn try_lock(file: &std::fs::File) -> std::io::Result<bool> {
        // SAFETY: flock on a descriptor the caller owns; it reads or writes no memory.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EWOULDBLOCK) => Ok(false),
            _ => Err(e),
        }
    }

    /// The lock on record `id`'s fetches, if no one holds it now.
    fn try_take(host: &Host, id: &str) -> Option<Lock> {
        let file = Self::open(host, id).ok()?;
        Self::try_lock(&file).ok()?.then_some(Lock { file })
    }

    /// The lock on record `id`'s fetches, waited for until `until` while another holds it; any
    /// other failure is said at once, as no wait would end it.
    pub(super) fn take(host: &Host, id: &str, until: Instant) -> Result<Lock, String> {
        let failed = |e: std::io::Error| format!("couldn't lock its fetches: {e}");
        let file = Self::open(host, id);
        #[cfg(test)]
        let file = file.and_then(|f| tests::lock_fails(host, id).map(|()| f));
        let file = file.map_err(failed)?;
        loop {
            if Self::try_lock(&file).map_err(failed)? {
                return Ok(Lock { file });
            }
            if Instant::now() >= until {
                return Err("another fetch of its branch is running; it fetches again later".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// Has a fetch on this thread take all its time, its objects in only as it runs out.
        pub(crate) static LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Has this thread's moves find no links on the drive (1), and no rename that refuses to
        /// replace either (2).
        pub(crate) static NO_LINKS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
        /// Has `follow`'s checks on this thread end only with half its floor left: what a load
        /// that slows them does, without the timing.
        pub(crate) static SLOW_CHECKS: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
        /// Has this thread's next look (`there`) at a path that ends so fail, once, as an I/O
        /// error: whatever looks came before it.
        pub(crate) static STAT_FAILS: std::cell::RefCell<Option<&'static str>> =
            const { std::cell::RefCell::new(None) };
        /// Has a fetch on this thread stop at this step, once, as a kill would: no clean-up but
        /// the locks, which the kernel lets go of.
        pub(crate) static DIE_AT: std::cell::Cell<Option<Step>> =
            const { std::cell::Cell::new(None) };
    }

    /// Records whose next lock fails once, by their lock file's path: unique to a test's state
    /// folder, so other tests' records are never touched.
    pub(crate) static LOCK_FAILS: std::sync::Mutex<Vec<PathBuf>> =
        std::sync::Mutex::new(Vec::new());

    /// Has record `id`'s next lock, in `host`'s state folder, fail once.
    pub(crate) fn fail_lock(host: &Host, id: &str) {
        let lock = host.state.join("clones").join(format!("{id}.lock"));
        LOCK_FAILS.lock().unwrap().push(lock);
    }

    pub(super) fn lock_fails(host: &Host, id: &str) -> std::io::Result<()> {
        let lock = host.state.join("clones").join(format!("{id}.lock"));
        let mut fails = LOCK_FAILS.lock().unwrap();
        match fails.iter().position(|l| *l == lock) {
            Some(at) => {
                fails.remove(at);
                Err(std::io::Error::other("injected"))
            }
            None => Ok(()),
        }
    }

    pub(crate) fn dies_at(step: Step) {
        if DIE_AT.get() == Some(step) {
            DIE_AT.set(None);
            std::panic::resume_unwind(Box::new(format!("killed at {step:?}")));
        }
    }

    pub(crate) fn counter(host: &Host, r: &Record) -> u64 {
        let counted = counter_files(host, &r.id).0;
        std::fs::read_to_string(counted).map_or(0, |t| t.trim().parse().unwrap())
    }

    /// A commit in `r`'s clone that brings some bytes.
    fn noise(host: &Host, r: &Record, name: &str) -> String {
        use std::io::Read;
        let mut noise = vec![0u8; 64 << 10];
        std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut noise).unwrap();
        std::fs::write(r.path.join(name), noise).unwrap();
        git(host, &r.path, &["add", name]);
        commit_in(host, &r.path, name)
    }

    /// The crash test of a fetch's byte count: a fetch stopped at each durable write, and part-way
    /// through its move, as a kill would, and then one run to its end, leave the counter matching
    /// the bytes fetches put in the repository; a stop while the next one settles what the first
    /// left too. Each starts from a counter a fetch has set.
    #[test]
    fn the_counter_matches_the_disk_wherever_a_fetch_is_stopped() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let stops = [
            vec![Step::Reserved],
            vec![Step::Partly],
            vec![Step::Moved],
            vec![Step::Counted],
            vec![Step::Unreserved],
            vec![Step::Reserved, Step::Settled],
            vec![Step::Partly, Step::Settled],
            vec![Step::Moved, Step::Settled],
            vec![Step::Counted, Step::Settled],
        ];
        for (i, stops) in stops.iter().enumerate() {
            let Some((host, repo, r, _)) = ready(&format!("stop-{i}")) else { return };
            let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
            // Each case's record has the same id, and so the same counter: a new one's, then the
            // first fetch's.
            let _ = std::fs::remove_file(counter_files(&host, &r.id).0);
            noise(&host, &r, "first");
            fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
            let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
            assert!(counted > 0);
            let work = noise(&host, &r, "second");
            for &stop in stops {
                DIE_AT.set(Some(stop));
                let ended =
                    catch_unwind(AssertUnwindSafe(|| fetch(&host, &r, Why::Asked, FETCH_LIMIT)));
                assert!(
                    ended.is_err(),
                    "{stops:?}: it wasn't stopped at {stop:?}: {:?}",
                    ended.ok()
                );
                assert_eq!(DIE_AT.get(), None);
            }
            assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
            let reserved = host.state.join("clones").join(format!("{}.reserved", r.id));
            assert!(!reserved.exists(), "{stops:?}");
            let brought = size(&objects).unwrap().0 - before;
            assert!(brought > 60 << 10, "{stops:?}: {brought}");
            assert_eq!(counter(&host, &r) - counted, brought, "{stops:?}");
        }
    }

    /// A reservation, or a count, written but whose folder couldn't be synced is no success: the
    /// fetch stops there, before moving anything in for a reservation, and the next fetch counts
    /// what came in once.
    #[test]
    fn a_write_that_may_not_last_stops_the_fetch() {
        for (k, end) in [".reserved", ".bytes"].into_iter().enumerate() {
            let Some((host, repo, r, _)) = ready(&format!("unsynced-{k}")) else { return };
            let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
            let _ = std::fs::remove_file(counter_files(&host, &r.id).0);
            noise(&host, &r, "first");
            fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
            let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
            let work = noise(&host, &r, "second");
            crate::store::FAIL_DIR_SYNC.set(Some(end));
            let e = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
            assert!(crate::store::FAIL_DIR_SYNC.with_borrow(|f| f.is_none()), "{end}: not written");
            assert!(e.contains("its folder couldn't be synced"), "{end}: {e}");
            let reserved = counter_files(&host, &r.id).1;
            assert!(reserved.exists(), "{end}: its reservation went");
            if end == ".reserved" {
                assert_eq!(
                    size(&objects).unwrap().0,
                    before,
                    "moved in on a reservation that may not last"
                );
                assert_eq!(counter(&host, &r), counted);
                // Settling it, the count may not last either: the reservation stays for the next.
                crate::store::FAIL_DIR_SYNC.set(Some(".bytes"));
                let e = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
                assert!(crate::store::FAIL_DIR_SYNC.with_borrow(|f| f.is_none()), "not settled");
                assert!(e.contains("its folder couldn't be synced"), "settling: {e}");
                assert!(reserved.exists(), "settled on a count that may not last");
            }
            assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
            assert!(!reserved.exists(), "{end}");
            let brought = size(&objects).unwrap().0 - before;
            assert!(brought > 60 << 10, "{end}: {brought}");
            assert_eq!(counter(&host, &r) - counted, brought, "{end}");
        }
    }

    /// A fetch stopped part-way through its move, and a file its reservation names that can't
    /// be looked at as the next one settles it: not taken for gone. The reservation stays, and
    /// once the file can be seen, what the first moved in is counted once.
    #[test]
    fn a_file_that_cant_be_looked_at_isnt_taken_for_gone() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let Some((host, repo, r, _)) = ready("stat-fails") else { return };
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        noise(&host, &r, "first");
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
        let work = noise(&host, &r, "second");
        DIE_AT.set(Some(Step::Partly));
        let ended = catch_unwind(AssertUnwindSafe(|| fetch(&host, &r, Why::Asked, FETCH_LIMIT)));
        assert!(ended.is_err() && DIE_AT.get().is_none(), "not stopped part-way");
        assert!(size(&objects).unwrap().0 > before, "nothing moved in");
        let reserved = counter_files(&host, &r.id).1;
        // The reservation names the pack first, which the move put in.
        STAT_FAILS.set(Some(".pack"));
        let e = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(STAT_FAILS.with_borrow(|f| f.is_none()), "never looked");
        assert!(e.contains("couldn't look at"), "{e}");
        assert!(reserved.exists(), "settled on what it couldn't see");
        assert_eq!(counter(&host, &r), counted);
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
        assert!(!reserved.exists());
        assert_eq!(counter(&host, &r) - counted, size(&objects).unwrap().0 - before);
    }

    /// What a fetch brought is measured and listed whole, or not at all: a folder that can't be
    /// read is an error, never a part left out.
    #[test]
    fn a_walk_that_cant_be_finished_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::store::scratch::dir().join("incoming");
        std::fs::create_dir_all(dir.join("pack")).unwrap();
        std::fs::write(dir.join("pack/a.pack"), b"x").unwrap();
        std::fs::write(dir.join("pack/a.keep"), b"").unwrap();
        std::fs::create_dir_all(dir.join("ab")).unwrap();
        std::fs::write(dir.join("ab/cdef"), b"yy").unwrap();
        assert_eq!(size(&dir).unwrap(), (3, 2));
        let listed = moves(&dir).unwrap();
        assert_eq!(listed, [Path::new("pack/a.pack"), Path::new("ab/cdef")]);
        assert_eq!(size(&dir.join("none")).unwrap(), (0, 0));
        assert_eq!(moves(&dir.join("none")).ok(), None);
        // A folder that can't be looked at is no folder missing.
        STAT_FAILS.set(Some("/incoming"));
        let sized = size(&dir);
        assert!(STAT_FAILS.with_borrow(|f| f.is_none()) && sized.is_err(), "{sized:?}");
        // SAFETY: geteuid only returns this process's effective user id.
        if unsafe { libc::geteuid() } == 0 {
            assert!(std::env::var_os("CI").is_none(), "root reads any folder");
            return;
        }
        let mode = |m| std::fs::set_permissions(dir.join("ab"), PermissionsExt::from_mode(m));
        mode(0).unwrap();
        let (sized, moved) = (size(&dir), moves(&dir));
        // Its names can be read, but not what they are.
        mode(0o400).unwrap();
        let unsearchable = size(&dir);
        mode(0o700).unwrap();
        assert!(sized.is_err() && moved.is_err(), "{sized:?} {moved:?}");
        assert!(unsearchable.is_err(), "{unsearchable:?}");
    }

    /// A file the repository may have that can't be looked at stops the fetch before its bytes
    /// are reserved, never taken for one there, whose bytes would go uncounted: the next fetch
    /// counts them once.
    #[test]
    fn a_file_that_cant_be_looked_at_isnt_taken_for_one_there() {
        let Some((host, repo, r, _)) = ready("stat-fails-reserve") else { return };
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        noise(&host, &r, "first");
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
        let work = noise(&host, &r, "second");
        // The pack's index, which only the reservation looks for among the objects.
        STAT_FAILS.set(Some(".idx"));
        let e = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(STAT_FAILS.with_borrow(|f| f.is_none()), "never looked");
        assert!(e.contains("couldn't see what the repository has"), "{e}");
        assert!(!counter_files(&host, &r.id).1.exists(), "reserved");
        assert_eq!((size(&objects).unwrap().0, counter(&host, &r)), (before, counted));
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
        assert_eq!(counter(&host, &r) - counted, size(&objects).unwrap().0 - before);
    }

    /// Objects moved in, and the fetch stopped before it counted them: the user's git repacks them
    /// meanwhile, its files gone, their objects kept. The next fetch still counts them, by the
    /// commit they bring, and brings nothing more.
    #[test]
    fn objects_repacked_after_a_stop_are_still_counted() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let Some((host, repo, r, _)) = ready("repacked") else { return };
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let packs = || -> Vec<std::ffi::OsString> {
            let listed = std::fs::read_dir(objects.join("pack")).unwrap().flatten();
            listed.map(|e| e.file_name()).collect()
        };
        let (before, counted, had) = (size(&objects).unwrap().0, counter(&host, &r), packs());
        let work = noise(&host, &r, "work");
        DIE_AT.set(Some(Step::Moved));
        let ended = catch_unwind(AssertUnwindSafe(|| fetch(&host, &r, Why::Asked, FETCH_LIMIT)));
        assert!(ended.is_err());
        let brought = size(&objects).unwrap().0 - before;
        let moved: Vec<_> = packs().into_iter().filter(|p| !had.contains(p)).collect();
        assert!(!moved.is_empty());
        // As a repack leaves them: the pack's files gone, its objects loose.
        let aside = crate::store::scratch::dir().join("aside");
        std::fs::create_dir_all(&aside).unwrap();
        for p in &moved {
            std::fs::rename(objects.join("pack").join(p), aside.join(p)).unwrap();
        }
        let pack = moved.iter().find(|p| p.to_string_lossy().ends_with(".pack")).unwrap();
        let unpacked = std::process::Command::new("git")
            .arg("unpack-objects")
            .arg("-q")
            .current_dir(&repo)
            .stdin(std::fs::File::open(aside.join(pack)).unwrap())
            .status()
            .unwrap();
        assert!(unpacked.success());
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
        assert_eq!(counter(&host, &r) - counted, brought);
    }

    /// Under limits lower than taskman's own, inherited, a fetch still works: each limit set, soft
    /// and hard, is the stricter of the two, so a lower soft limit isn't raised either. Run again
    /// as a child of this test, its limits lowered.
    #[test]
    fn a_fetch_works_under_a_lower_inherited_limit() {
        const CHILD: &str = "TASKMAN_TEST_LOWER_LIMITS";
        let name = "clone::fetch::tests::a_fetch_works_under_a_lower_inherited_limit";
        if std::env::var_os(CHILD).is_some() {
            let Some((host, _, r, _)) = ready("lower-limits") else {
                println!("no jail");
                return;
            };
            let commit = commit_in(&host, &r.path, "small");
            assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, commit);
            let set = stricter(libc::RLIMIT_FSIZE, 1 << 30);
            assert_eq!((set.rlim_cur, set.rlim_max), (900 << 10, 1800 << 10));
            println!("fetched under the lower limits");
            return;
        }
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", name, "--nocapture", "--test-threads", "1"]).env(CHILD, "1");
        // A coverage run's profile, written at exit, passes the lowered size and is cut short,
        // which fails the merge of every profile: the child's goes in this test's own folder,
        // removed with it, never merged.
        if std::env::var_os("LLVM_PROFILE_FILE").is_some() {
            let own = crate::store::scratch::dir().join("lower-limits-child-%p.profraw");
            cmd.env("LLVM_PROFILE_FILE", own);
        }
        // SAFETY: setrlimit is a bare system call, safe between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                // So a write past it fails, rather than end the child.
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                for (what, to) in [(libc::RLIMIT_AS, 3 << 30), (libc::RLIMIT_FSIZE, 900 << 10)] {
                    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                    libc::getrlimit(what, &mut lim);
                    // The file size's soft limit below its hard one.
                    let hard =
                        lim.rlim_max.min(if what == libc::RLIMIT_FSIZE { 2 * to } else { to });
                    let to = libc::rlimit { rlim_cur: hard.min(to), rlim_max: hard };
                    if libc::setrlimit(what, &to) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let out = cmd.output().unwrap();
        let printed = String::from_utf8_lossy(&out.stdout);
        if printed.contains("no jail") {
            return;
        }
        assert!(
            out.status.success() && printed.contains("fetched under the lower limits"),
            "{printed}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A reservation counts only the files a move adds: one already there is left, as its name is
    /// its content. With none to add, none is written.
    #[test]
    fn a_reservation_counts_only_what_the_move_adds() {
        let dir = crate::store::scratch::dir().join("reserve");
        let (incoming, objects) = (dir.join("incoming"), dir.join("objects"));
        for d in [incoming.join("pack"), incoming.join("ab"), objects.join("pack")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(incoming.join("pack/pack-a.pack"), "12345").unwrap();
        std::fs::write(incoming.join("pack/pack-a.idx"), "123").unwrap();
        std::fs::write(incoming.join("ab/cdef"), "12").unwrap();
        std::fs::write(objects.join("pack/pack-a.pack"), "12345").unwrap();
        let reserved = dir.join("r.reserved");
        let moves = moves(&incoming).unwrap();
        let commit = "a".repeat(40);
        assert_eq!(reserve(&reserved, &incoming, &objects, &moves, 100, &commit), Ok(5));
        let r: Reservation = serde_json::from_slice(&std::fs::read(&reserved).unwrap()).unwrap();
        let mut files = r.files.clone().unwrap();
        files.sort();
        assert_eq!(
            (r.bytes, r.total, r.commit.as_str(), files),
            (5, 105, &*commit, vec![("ab/cdef".into(), 2), ("pack/pack-a.idx".into(), 3)])
        );
        std::fs::remove_file(&reserved).unwrap();
        // A file it can't measure: refused, never counted as none.
        let gone = [PathBuf::from("pack/pack-b.pack")];
        let said = reserve(&reserved, &incoming, &objects, &gone, 100, &commit).unwrap_err();
        assert!(said.contains("couldn't measure"), "{said}");
        assert!(!reserved.exists());
        move_in(&incoming, &objects, &moves).unwrap();
        assert_eq!(reserve(&reserved, &incoming, &objects, &moves, 105, &commit), Ok(0));
        assert!(!reserved.exists());
    }

    /// A reservation is kept in full when its commit is in, or that can't be told, whatever's
    /// become of its files; else it counts only its files that are in, or all of them when it
    /// names none. Settled twice, the same. One taskman didn't write stops fetches, saying what
    /// to do.
    #[test]
    fn a_reservation_is_settled_by_its_commit_and_files() {
        let dir = crate::store::scratch::dir().join("settle");
        let objects = dir.join("objects");
        std::fs::create_dir_all(objects.join("pack")).unwrap();
        std::fs::write(objects.join("pack/pack-a.pack"), "x").unwrap();
        let (counted, reserved) = (dir.join("r.bytes"), dir.join("r.reserved"));
        let files = |f: &[(&str, u64)]| Some(f.iter().map(|(n, s)| (n.to_string(), *s)).collect());
        let partly = files(&[("pack/pack-a.pack", 25), ("pack/pack-a.idx", 5)]);
        let none_in = files(&[("pack/pack-b.pack", 25), ("pack/pack-b.idx", 5)]);
        for (present, names, want) in [
            (Some(true), none_in.clone(), 130),
            (None, none_in.clone(), 130),
            (Some(false), partly, 125),
            (Some(false), none_in, 100),
            (Some(false), None, 130),
        ] {
            std::fs::write(&counted, "100").unwrap();
            let commit = "a".repeat(40);
            let r = Reservation { bytes: 30, total: 130, commit, files: names };
            std::fs::write(&reserved, serde_json::to_vec(&r).unwrap()).unwrap();
            let present = |_: &str| present;
            settle(&counted, &reserved, &objects, &present).unwrap();
            assert_eq!(std::fs::read_to_string(&counted).unwrap(), want.to_string(), "{r:?}");
            assert!(!reserved.exists());
            settle(&counted, &reserved, &objects, &present).unwrap();
            assert_eq!(std::fs::read_to_string(&counted).unwrap(), want.to_string());
        }
        std::fs::write(&reserved, "{").unwrap();
        let said = settle(&counted, &reserved, &objects, &|_| Some(false)).unwrap_err();
        assert!(said.contains("remove it to fetch again"), "{said}");
    }

    /// A dropped record's files beside its folder go, and nothing of another record's; not while
    /// a fetch of it holds its lock.
    #[test]
    fn a_dropped_records_files_go_with_it() {
        let Some(host) = jail::require() else { return };
        let clones = host.state.join("clones");
        std::fs::create_dir_all(&clones).unwrap();
        let id = "00112233445566778899";
        let ours = ["bytes", "reserved", "wanted", "result", "importing", "42.0.tmp"]
            .map(|end| format!("{id}.{end}"));
        let kept = [format!("{id}.lock"), "aabbccddeeff.bytes".into(), format!("{id}0.bytes")];
        for f in ours.iter().chain(&kept) {
            std::fs::write(clones.join(f), "1").unwrap();
        }
        let held = Lock::try_take(&host, id).unwrap();
        clear_record_files(&host, id);
        assert!(ours.iter().all(|f| clones.join(f).exists()), "removed under a fetch's lock");
        drop(held);
        clear_record_files(&host, id);
        let left: Vec<_> = ours.iter().filter(|f| clones.join(f).exists()).collect();
        assert!(left.is_empty(), "left: {left:?}");
        assert!(kept.iter().all(|f| clones.join(f).exists()));
    }

    /// A lock is let go of when it's dropped, while a child another thread forked meanwhile holds
    /// a copy of its descriptor, not yet running its program.
    #[test]
    fn a_lock_is_let_go_of_while_a_forked_child_holds_it() {
        use std::os::unix::process::CommandExt;
        let Some(host) = jail::require() else { return };
        let id = "0123456789abcdef";
        let held = Lock::try_take(&host, id).unwrap();
        // One pipe says the child is forked, the other lets it go on. Closed on exec, so no other
        // thread's child takes them.
        let (mut forked, mut go) = ([0; 2], [0; 2]);
        // SAFETY: pipe2 fills the two-int arrays it's given.
        assert!(unsafe {
            libc::pipe2(forked.as_mut_ptr(), libc::O_CLOEXEC) == 0
                && libc::pipe2(go.as_mut_ptr(), libc::O_CLOEXEC) == 0
        });
        let mut cmd = std::process::Command::new("true");
        // SAFETY: close, write and read are bare system calls, safe between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                // Only the test's own `go`: once the test's process ends, the wait does. A test
                // that fails meanwhile under `cargo test` leaves it waiting until then.
                libc::close(go[1]);
                libc::close(forked[0]);
                let mut b = 0u8;
                libc::write(forked[1], (&raw const b).cast(), 1);
                libc::read(go[0], (&raw mut b).cast(), 1);
                Ok(())
            });
        }
        // `spawn` waits for the program to start, which waits for `go`.
        let child = std::thread::spawn(move || cmd.status().unwrap());
        // Forked within a bound: a fork that fails never says so here.
        let mut ready = libc::pollfd { fd: forked[0], events: libc::POLLIN, revents: 0 };
        // SAFETY: polls the one descriptor it's given.
        assert_eq!(unsafe { libc::poll(&raw mut ready, 1, 30_000) }, 1, "no child forked");
        let mut b = 0u8;
        // SAFETY: reads one byte into `b`.
        assert_eq!(unsafe { libc::read(forked[0], (&raw mut b).cast(), 1) }, 1);
        drop(held);
        let again = Lock::try_take(&host, id);
        // SAFETY: writes one byte from `b`, then closes the descriptors this test made.
        unsafe {
            libc::write(go[1], (&raw const b).cast(), 1);
            for fd in forked.into_iter().chain(go) {
                libc::close(fd);
            }
        }
        assert!(child.join().unwrap().success());
        assert!(again.is_some(), "still held by the forked child");
    }

    /// A counter that can't be read is never read as none: it's counted again from the clone,
    /// which holds at least what its fetches brought.
    #[test]
    fn a_damaged_counter_is_counted_again() {
        let Some((host, repo, r, _)) = ready("damaged-counter") else { return };
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let counted = counter_files(&host, &r.id).0;
        std::fs::create_dir_all(counted.parent().unwrap()).unwrap();
        std::fs::write(&counted, "damaged").unwrap();
        let before = size(&objects).unwrap().0;
        noise(&host, &r, "work");
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        let brought = size(&objects).unwrap().0 - before;
        // The clone's own history too, which a counter read as none leaves out.
        assert!(brought > 60 << 10);
        assert!(counter(&host, &r) > brought, "{} for {brought}", counter(&host, &r));
    }

    use crate::clone::folder::{self, Gone};
    use crate::clone::make::tests::{git, setup};
    use crate::clone::{At, Stage, make};

    /// A user's repository with a finished clone of it on `eng-52`, made as taskman makes one,
    /// and a commit of the session's in the clone: a host with a jail, the repository and the
    /// record. None, the test skipped, without a jail (`jail::require`).
    pub(crate) fn ready(name: &str) -> Option<(Host, PathBuf, Record, String)> {
        let host = jail::require()?;
        let (_, repo, mut r) = setup(&format!("fetch-{name}"));
        make::branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        make::repository(&host, &repo, &r).unwrap();
        r.stage = Stage::Ready;
        let work = commit_in(&host, &r.path, "the session's work");
        Some((host, repo, r, work))
    }

    /// A commit in `dir` with message `m`, as the session would make one.
    pub(crate) fn commit_in(host: &Host, dir: &Path, m: &str) -> String {
        git(host, dir, &["commit", "-q", "--allow-empty", "-m", m]);
        git(host, dir, &["rev-parse", "HEAD"])
    }

    pub(crate) fn rev(host: &Host, repo: &Path, name: &str) -> Option<String> {
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(repo).args(["rev-parse", "--verify", "--quiet", name]);
        let o = crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap();
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    fn quarantines(repo: &Path) -> Vec<String> {
        std::fs::read_dir(repo.join(".git/objects"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(INCOMING))
            .collect()
    }

    /// The session's commit comes across to the record's `import` ref, and the branch taskman
    /// made follows it with its `set` ref; a fetch with nothing new changes nothing.
    #[test]
    fn the_sessions_commits_come_across_and_the_branch_follows() {
        let Some((host, repo, r, work)) = ready("follows") else { return };
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!(got, Fetched { commit: work.clone(), kept: None, dropped: None });
        assert_eq!(rev(&host, &repo, &r.reference("import")).as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, &r.reference("set")).as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, "refs/heads/main"), r.start, "the default branch stays");
        assert!(quarantines(&repo).is_empty());
        let again = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap();
        assert_eq!(again, Fetched { commit: work, kept: None, dropped: None });
    }

    /// A branch the clone took over keeps what it had: where the session's history drops commits
    /// from it, they stay at the record's `before` ref, and the fetch says so.
    #[test]
    fn commits_a_session_drops_from_an_adopted_branch_are_kept_and_said() {
        let Some((host, repo, r, work)) = ready("drops") else { return };
        let start = r.start.clone().unwrap();
        // The user's own commit, pushed nowhere, that the branch had as the clone took it over.
        let mine = git(
            &host,
            &repo,
            &["commit-tree", &format!("{start}^{{tree}}"), "-p", &start, "-m", "m"],
        );
        let before = r.reference("before");
        for name in ["refs/heads/eng-52", &r.reference("set"), &before] {
            git(&host, &repo, &["update-ref", name, &mine]);
        }
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!((&got.commit, &got.kept), (&work, &None));
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&work));
        let said = got.dropped.unwrap();
        assert!(said.contains("no longer has all the commits") && said.contains(&before), "{said}");
        assert_eq!(rev(&host, &repo, &before), Some(mine));
        // Nothing to say where they're all still on it.
        git(&host, &repo, &["update-ref", &before, &start]);
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().dropped, None);
    }

    /// The branch stays where the user left it, and says why, when it isn't taskman's to move:
    /// moved since, checked out, or the default branch. The commits are at `import` each time.
    #[test]
    fn the_branch_stays_when_it_isnt_taskmans_to_move() {
        let Some((host, repo, mut r, work)) = ready("stays") else { return };
        let start = r.start.clone().unwrap();
        // The user committed on it.
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        let theirs = commit_in(&host, &repo, "the user's");
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!(got.commit, work);
        let kept = got.kept.unwrap();
        assert!(kept.contains("moved since") && kept.contains(&r.reference("import")), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), Some(theirs));
        // Back where taskman set it, but checked out in the main checkout.
        git(&host, &repo, &["reset", "-q", "--hard", &start]);
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("checked out in the main checkout"), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&start));
        git(&host, &repo, &["checkout", "-q", "main"]);
        // The default branch, as saved.
        r.default = "eng-52".into();
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("is the default branch"), "{kept}");
        r.default = "main".into();
        // And followed once it may be.
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept, None);
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), Some(work.clone()));
        // A branch taskman didn't make (no `set` ref of this record's) is never moved, though its
        // commits come across to the record's own `import`.
        let next = commit_in(&host, &r.path, "the session's next");
        let mut user_s = r.clone();
        user_s.id = "fedcba9876543210".into();
        let kept = fetch(&host, &user_s, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("isn't a branch taskman made"), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, &user_s.reference("import")).as_ref(), Some(&next));
        assert_eq!(rev(&host, &repo, &r.reference("import")).as_ref(), Some(&work));
    }

    /// A branch made an alias of main (a symbolic ref) where taskman last set it isn't followed:
    /// the commits come across to `import`, and main, the alias and `set` stay as they were.
    #[test]
    fn an_alias_of_main_is_never_followed() {
        let Some((host, repo, r)) = ready("alias").map(|(h, p, r, _)| (h, p, r)) else { return };
        let start = r.start.clone().unwrap();
        git(&host, &repo, &["update-ref", "-d", "--no-deref", "refs/heads/eng-52"]);
        git(&host, &repo, &["symbolic-ref", "refs/heads/eng-52", "refs/heads/main"]);
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        let kept = got.kept.unwrap();
        assert!(kept.contains("refs/heads/eng-52 is a symbolic ref, to refs/heads/main"), "{kept}");
        assert_eq!(git(&host, &repo, &["symbolic-ref", "refs/heads/eng-52"]), "refs/heads/main");
        assert_eq!(rev(&host, &repo, "refs/heads/main"), Some(start.clone()));
        assert_eq!(rev(&host, &repo, &r.reference("set")), Some(start));
        assert_eq!(rev(&host, &repo, &r.reference("import")), Some(got.commit));
    }

    /// A branch the user moved onto the session's commit themselves, while taskman couldn't, stays
    /// theirs: `set` isn't moved with it, so the session's next commit doesn't move it either.
    #[test]
    fn a_branch_the_user_moved_to_the_sessions_commit_stays_theirs() {
        let Some((host, repo, r, work)) = ready("theirs") else { return };
        let start = r.start.clone().unwrap();
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("checked out in the main checkout"), "{kept}");
        git(&host, &repo, &["reset", "-q", "--hard", &work]);
        git(&host, &repo, &["checkout", "-q", "main"]);
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept, None);
        assert_eq!(rev(&host, &repo, &r.reference("set")).as_ref(), Some(&start));
        let next = commit_in(&host, &r.path, "the session's next");
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("moved since"), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, &r.reference("set")).as_ref(), Some(&start));
        assert_eq!(rev(&host, &repo, &r.reference("import")), Some(next));
    }

    /// The clone's git folder can't lead the fetch into another repository: an `alternates` naming
    /// another repository's objects, with the clone's branch on a commit only those hold, is
    /// refused, and brings nothing even when it's put there after the look (as the jail shows the
    /// clone's `.git` alone). Without the jail the same fetch gets it.
    #[test]
    fn a_clone_pointing_at_another_repositorys_objects_gets_nothing_of_theirs() {
        let Some((host, repo, r, _)) = ready("alternates") else { return };
        let other = repo.with_file_name("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&host, &other, &["init", "-q", "-b", "main"]);
        let secret = commit_in(&host, &other, "only the other repository's");
        let info = r.path.join(".git/objects/info");
        std::fs::create_dir_all(&info).unwrap();
        let theirs = other.join(".git/objects");
        std::fs::write(info.join("alternates"), format!("{}\n", theirs.display())).unwrap();
        git(&host, &r.path, &["update-ref", "refs/heads/eng-52", &secret]);
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(
            why.contains("takes objects from another folder")
                && why.contains("(.git/objects/info/alternates)")
        );
        // As if put there once the look was over: the jail shows none of theirs.
        std::fs::rename(info.join("alternates"), info.join("later")).unwrap();
        let git_dir = GitDir::open(&r.path).unwrap();
        std::fs::rename(info.join("later"), info.join("alternates")).unwrap();
        let got = upload_pack_fetch(&host, &repo, &git_dir, &secret);
        assert!(!got.status.success(), "the jail served another repository's objects");
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        assert_eq!(rev(&host, &repo, &format!("{secret}^{{commit}}")), None, "it came across");
        // The control: git's own upload-pack, outside the jail, follows the alternates.
        let mut cmd = host.own_git();
        cmd.args(NO_UPKEEP).arg("-C").arg(&repo).args(["fetch", "-q", "--no-tags"]).arg(&r.path);
        cmd.arg("refs/heads/eng-52:refs/control");
        assert!(crate::proc::run(&mut cmd, Duration::from_secs(20)).unwrap().status.success());
        assert_eq!(rev(&host, &repo, "refs/control"), Some(secret));
    }

    /// An empty `alternates`, as Claude Code's sandbox leaves in the clone at a session's start,
    /// names no other folder: the fetch brings the clone's branch. One that's a link, or not a
    /// plain file, is refused as one with content is.
    #[test]
    fn an_empty_alternates_doesnt_stop_the_fetch() {
        let Some((host, repo, r, work)) = ready("empty-alternates") else { return };
        let info = r.path.join(".git/objects/info");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::create_dir(info.join("alternates")).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("(.git/objects/info/alternates)"), "{why}");
        std::fs::remove_dir(info.join("alternates")).unwrap();
        std::os::unix::fs::symlink("/dev/null", info.join("alternates")).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("(.git/objects/info/alternates)"), "{why}");
        std::fs::remove_file(info.join("alternates")).unwrap();
        std::fs::write(info.join("alternates"), "").unwrap();
        std::fs::write(info.join("http-alternates"), "").unwrap();
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!(rev(&host, &repo, &r.reference("import")), Some(work));
    }

    /// A folder at the clone's path that isn't the record's is never read.
    #[test]
    fn a_folder_that_isnt_the_clone_is_not_fetched() {
        let Some((host, repo, r, _)) = ready("replaced") else { return };
        std::fs::rename(&r.path, r.path.with_extension("moved")).unwrap();
        std::fs::create_dir_all(r.path.join(".git")).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("can't tell is its own"), "{why}");
        std::fs::remove_dir_all(&r.path).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("is gone"), "{why}");
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// What a fetch brings is held to `MAX_OBJECTS`, with the fetches so far counted, but for the
    /// one before removal; what's refused is cleared. What the clone takes is measured when there's
    /// time, before removal too, so a clone too big to fetch is kept.
    #[test]
    fn a_fetch_is_held_to_its_size_but_the_last() {
        let Some((host, repo, r, _)) = ready("size") else { return };
        // Random, so it doesn't compress below the limit.
        let mut noise = vec![0u8; usize::try_from(MAX_OBJECTS + (64 << 10)).unwrap()];
        use std::io::Read;
        std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut noise).unwrap();
        std::fs::write(r.path.join("big"), noise).unwrap();
        git(&host, &r.path, &["add", "big"]);
        let work = commit_in(&host, &r.path, "big");
        let why = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("was stopped as it passed the 1 MiB left"), "{why}");
        assert!(quarantines(&repo).is_empty());
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        for why in [Why::Asked, Why::Closing] {
            let said = fetch(&host, &r, why, FETCH_LIMIT).unwrap_err();
            assert!(said.contains("clone's objects take"), "{why:?}: {said}");
        }
        // A small clone after fetches that brought much: only the last fetch takes it.
        git(&host, &r.path, &["reset", "-q", "--hard", "HEAD~"]);
        git(&host, &r.path, &["reflog", "expire", "--expire=now", "--all"]);
        git(&host, &r.path, &["gc", "-q", "--prune=now"]);
        let small = commit_in(&host, &r.path, "small");
        let counted = counter_files(&host, &r.id).0;
        std::fs::create_dir_all(counted.parent().unwrap()).unwrap();
        std::fs::write(&counted, (MAX_OBJECTS + 1).to_string()).unwrap();
        let said = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        assert!(said.contains("fetches have brought"), "{said}");
        assert_eq!(fetch(&host, &r, Why::Closing, FETCH_LIMIT).unwrap().commit, small);
        assert_ne!(small, work);
    }

    /// One fetch of a clone at a time, and the sweep clears only quarantines no fetch holds.
    #[test]
    fn fetches_of_a_clone_take_turns_and_the_sweep_leaves_a_running_ones() {
        let Some((host, repo, r, _)) = ready("lock") else { return };
        let held = Lock::take(&host, &r.id, Instant::now()).unwrap();
        let why = fetch(&host, &r, Why::Turn, Duration::from_millis(200)).unwrap_err();
        assert!(why.contains("another fetch"), "{why}");
        let objects = repo.join(".git/objects");
        let left = objects.join(format!("{INCOMING}{}-0123456789abcdef", r.id));
        // Not the sweep's: names it doesn't make, and another state folder's record's.
        let others = [
            format!("{INCOMING}a-backup"),
            format!("{INCOMING}{}-backup", r.id),
            format!("{INCOMING}fedcba9876543210-0123456789abcdef"),
        ]
        .map(|n| objects.join(n));
        for dir in others.iter().chain([&left]) {
            std::fs::create_dir_all(dir.join("pack")).unwrap();
        }
        let ids = [r.id.clone()];
        sweep(&host, &repo, &ids);
        assert!(left.is_dir(), "swept under a running fetch");
        drop(held);
        // Let go, the lock can still be held a moment: a process another thread forks holds a
        // copy of each descriptor until its exec closes them, and other tests run git meanwhile.
        let until = Instant::now() + Duration::from_secs(10);
        while left.exists() && Instant::now() < until {
            sweep(&host, &repo, &ids);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!left.exists());
        assert!(others.iter().all(|d| d.is_dir()), "swept what isn't its own");
        assert!(Lock::take(&host, "../x", Instant::now()).is_err(), "not a record's id");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// A fetch of `commit` into `repo` served from `git_dir` through the jail, with nothing else of
    /// `fetch` around it.
    fn upload_pack_fetch(
        host: &Host,
        repo: &Path,
        git_dir: &GitDir,
        commit: &str,
    ) -> std::process::Output {
        let serving = jail::upload_pack(host, git_dir).unwrap();
        let mut cmd = user_git(host, repo).unwrap();
        serving
            .run(Duration::from_secs(20), None, move |words| {
                cmd.args(QUIET)
                    .args(NO_UPKEEP)
                    .args(["fetch", "-q", "--no-tags"])
                    .arg(upload_pack_arg(words));
                cmd.arg(CLONE_URL).arg(commit);
                cmd
            })
            .unwrap()
    }

    /// A clone that says its commit has no parents (`.git/shallow`) is refused, and when it says
    /// so only once the look is over, git takes its word and fetches with success, but the check
    /// of what came finds the history incomplete: nothing is moved in, no ref set.
    #[test]
    fn a_clone_cutting_its_history_short_brings_nothing() {
        let Some((host, repo, r, first)) = ready("shallow") else { return };
        let second = commit_in(&host, &r.path, "on the first");
        // The first commit gone from the clone, its id named as having no parents.
        let shallow = r.path.join(".git/shallow");
        std::fs::write(&shallow, format!("{second}\n")).unwrap();
        git(&host, &r.path, &["reflog", "expire", "--expire=now", "--all"]);
        git(&host, &r.path, &["repack", "-adq"]);
        assert!(!git(&host, &r.path, &["cat-file", "--batch-check"]).contains(&first));
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("is shallow (.git/shallow)"), "{why}");
        // Past the look: git itself fetches with success, and it's the check that holds.
        std::fs::rename(&shallow, r.path.join(".git/later")).unwrap();
        let git_dir = GitDir::open(&r.path).unwrap();
        std::fs::rename(r.path.join(".git/later"), &shallow).unwrap();
        let objects = repo.join(".git/objects");
        let incoming = objects.join(format!("{INCOMING}{}-test", r.id));
        std::fs::create_dir_all(incoming.join("pack")).unwrap();
        let serving = jail::upload_pack(&host, &git_dir).unwrap();
        let mut cmd = user_git(&host, &repo).unwrap();
        let (into, home, wanted) = (incoming.clone(), objects.clone(), second.clone());
        let got = serving
            .run(Duration::from_secs(20), None, move |words| {
                cmd.args(QUIET).args(NO_UPKEEP).args([
                    "-c",
                    "transfer.unpackLimit=1",
                    "-c",
                    "fetch.unpackLimit=1",
                ]);
                cmd.args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"]);
                cmd.arg(upload_pack_arg(words)).arg(CLONE_URL).arg(&wanted);
                quarantined(&mut cmd, &into, &home);
                cmd
            })
            .unwrap();
        assert!(got.status.success(), "{}", String::from_utf8_lossy(&got.stderr));
        let why = whole(&host, &repo, &second, &incoming, &objects, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("history is incomplete"), "{why}");
        std::fs::remove_dir_all(&incoming).unwrap();
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        assert_eq!(rev(&host, &repo, &format!("{second}^{{commit}}")), None, "it came across");
        assert!(quarantines(&repo).is_empty());
    }

    /// A branch in the clone that names something other than a commit (a tree) brings nothing,
    /// and the `import` an earlier fetch set, the only name the user's repository may have for
    /// that work, stays as it was.
    #[test]
    fn a_branch_naming_no_commit_leaves_the_last_import() {
        let Some((host, repo, r, work)) = ready("not-a-commit") else { return };
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        let tree = git(&host, &r.path, &["rev-parse", "HEAD^{tree}"]);
        std::fs::write(r.path.join(".git/refs/heads/eng-52"), format!("{tree}\n")).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("doesn't name a commit"), "{why}");
        assert_eq!(rev(&host, &repo, &r.reference("import")), Some(work));
        assert!(quarantines(&repo).is_empty());
    }

    /// A fetch is held to what it may bring as it writes, not only once it's done: with little of
    /// the ticket's allowance left, a pack bigger than that is stopped part-way.
    #[test]
    fn a_fetch_is_stopped_as_it_passes_what_it_may_bring() {
        let Some((host, repo, r, _)) = ready("in-flight") else { return };
        let mut noise = vec![0u8; 300 << 10];
        use std::io::Read;
        std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut noise).unwrap();
        std::fs::write(r.path.join("big"), noise).unwrap();
        git(&host, &r.path, &["add", "big"]);
        commit_in(&host, &r.path, "big");
        let counted = counter_files(&host, &r.id).0;
        std::fs::create_dir_all(counted.parent().unwrap()).unwrap();
        std::fs::write(&counted, (MAX_OBJECTS - (100 << 10)).to_string()).unwrap();
        let why = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("was stopped as it passed the 0 MiB left"), "{why}");
        assert!(quarantines(&repo).is_empty());
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// Only a fetch its limit stopped says so: git's words for it aren't enough, as the clone can
    /// have git print them (a config value that's wrong is said as it is). Which step fails depends
    /// on git's version: 2.56's upload-pack reads that value as it lists the branches, 2.43's only
    /// as it sends.
    #[test]
    fn a_clone_saying_its_fetch_was_too_large_isnt_taken_at_its_word() {
        let Some((host, _, r, _)) = ready("says-too-large") else { return };
        git(&host, &r.path, &["config", "uploadpack.keepAlive", "File too large"]);
        commit_in(&host, &r.path, "more");
        let why = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        let step = ["git fetch failed", "git ls-remote failed"].iter().any(|s| why.starts_with(s));
        assert!(step && why.contains("File too large"), "{why}");
        for limit in ["was stopped as it passed", "brought more than", "lists more than"] {
            assert!(!why.contains(limit), "{why}");
        }
    }

    /// What a fetch of the record's that was stopped part-way left is cleared as the next starts,
    /// another record's left for its own.
    #[test]
    fn a_fetch_clears_what_its_records_last_left() {
        let Some((host, repo, r, _)) = ready("leftovers") else { return };
        let objects = repo.join(".git/objects");
        let own = objects.join(format!("{INCOMING}{}-0123456789abcdef", r.id));
        let other = objects.join(format!("{INCOMING}fedcba9876543210-0123456789abcdef"));
        for q in [&own, &other] {
            std::fs::create_dir_all(q.join("pack")).unwrap();
        }
        fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert!(!own.exists() && other.is_dir());
    }

    /// With too little time left, the branch isn't read or moved, and the next fetch tries.
    #[test]
    fn a_late_fetch_leaves_the_branch_for_the_next() {
        let Some((host, repo, r, work)) = ready("late") else { return };
        let said = follow(&host, &r, &work, Instant::now()).unwrap();
        assert!(said.ends_with("time to move eng-52, so the next fetch tries"), "{said}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), r.start);
    }

    /// What the fetch's git runs may write no file past its limit: the write is stopped there.
    #[test]
    fn a_fetch_writes_no_file_past_its_limit() {
        let dir = crate::store::scratch::dir().join("fetch-limited");
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("head -c 4096 /dev/zero > big").current_dir(&dir);
        limited(&mut cmd, Some(1000));
        let o = crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap();
        assert!(!o.status.success());
        assert_eq!(std::fs::metadata(dir.join("big")).unwrap().len(), 1000);
    }

    /// A partial clone's repository is fetched into only by a git that fetches nothing for a
    /// missing object under `GIT_NO_LAZY_FETCH`, as found by asking it; with another, nothing is.
    #[test]
    fn a_partial_clone_is_fetched_into_only_by_a_git_that_wont_fetch() {
        let Some((host, repo, r, work)) = ready("partial") else { return };
        git(&host, &repo, &["config", "core.repositoryformatversion", "1"]);
        git(&host, &repo, &["config", "extensions.partialClone", "origin"]);
        git(&host, &repo, &["remote", "add", "origin", "/nonexistent/acme"]);
        git(&host, &repo, &["config", "remote.origin.promisor", "true"]);
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT);
        let probed = probe_lazy_fetch(&host, &r.id, Instant::now() + FETCH_LIMIT);
        // Judged by what git does: 2.44 and later honour the variable (as do some distributions'
        // earlier gits, which warn as they do), so there the fetch must go through.
        if git_at_least(&host, 2, 44) {
            assert_eq!(probed, Lazy::Off);
        }
        if probed == Lazy::Off {
            assert_eq!(got.unwrap().commit, work);
        } else {
            assert!(got.unwrap_err().contains("partial clone"));
            assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        }
        // Kept for that git, in the state folder too, as a hook is a process of its own.
        let saved = std::fs::read_to_string(host.state.join("clones/lazy-fetch-probe")).unwrap();
        let yes = if probed == Lazy::Off { "yes\t" } else { "no\t" };
        assert!(saved.starts_with(yes), "{saved}");
    }

    /// In a partial clone, a fetch stopped after its reservation is counted once: git's warning
    /// that lazy fetching is off, beside an absent commit, still says it's absent.
    #[test]
    fn a_partial_clones_stopped_fetch_is_counted_once() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let Some((host, repo, r, _)) = ready("partial-stop") else { return };
        // Where the record's lock is, as a fetch has it before it asks.
        std::fs::create_dir_all(host.state.join("clones")).unwrap();
        match probe_lazy_fetch(&host, &r.id, Instant::now() + FETCH_LIMIT) {
            Lazy::Off => {}
            // A git that would fetch: a partial clone isn't fetched into at all.
            Lazy::Fetches(_) => return,
            Lazy::Unknown(why) => panic!("{why}"),
        }
        git(&host, &repo, &["config", "core.repositoryformatversion", "1"]);
        git(&host, &repo, &["config", "extensions.partialClone", "origin"]);
        git(&host, &repo, &["remote", "add", "origin", "/nonexistent/acme"]);
        git(&host, &repo, &["config", "remote.origin.promisor", "true"]);
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
        let work = noise(&host, &r, "work");
        DIE_AT.set(Some(Step::Reserved));
        let ended = catch_unwind(AssertUnwindSafe(|| fetch(&host, &r, Why::Asked, FETCH_LIMIT)));
        assert!(ended.is_err());
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().commit, work);
        assert_eq!(counter(&host, &r) - counted, size(&objects).unwrap().0 - before);
    }

    /// git's words on a missing object: the warning a git honouring `GIT_NO_LAZY_FETCH` prints is
    /// no fetch; a transport refused, or any other line, is one tried.
    #[test]
    fn a_lazy_fetch_is_told_by_what_git_says() {
        assert_eq!(lazy_judged(""), Lazy::Off);
        let warned = "warning: lazy fetching disabled; some objects may not be available\n";
        assert_eq!(lazy_judged(warned), Lazy::Off);
        assert!(matches!(lazy_judged("fatal: transport 'file' not allowed\n"), Lazy::Fetches(_)));
        let both = format!("{warned}error: could not fetch 1111 from promisor remote\n");
        assert!(matches!(lazy_judged(&both), Lazy::Fetches(s) if s.contains("could not fetch")));
        // Neither: asked again, not held against it.
        let stray = format!("{warned}hint: something new\n");
        assert!(matches!(lazy_judged(&stray), Lazy::Unknown(s) if s.contains("something new")));
    }

    /// A probe's folder is made only where nothing is, and removed by its mark alone: a folder
    /// already at its name (with a sentinel in it) stays, as does one whose mark was changed.
    /// What probes ended part-way left stays while its record is there, and goes at the next
    /// start once the record is gone, never while a fetch holds its lock; nothing else does,
    /// whatever its age.
    #[test]
    fn a_probe_removes_only_the_folder_it_made_and_marked() {
        let host = make::tests::host();
        let clones = host.state.join("clones");
        std::fs::create_dir_all(&clones).unwrap();
        let (id, gone) = ("0123456789abcdef", "fedcba9876543210");
        let taken = clones.join(format!("{PROBE}{id}-1111111111111111"));
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(taken.join("sentinel"), "the user's").unwrap();
        assert!(Probe::make_named(&clones, id, "1111111111111111").is_err());
        assert!(taken.join("sentinel").exists(), "a folder it didn't make was touched");
        let made = Probe::make_named(&clones, id, "2222222222222222").unwrap();
        let dir = made.dir.clone();
        assert!(dir.join(PROBE_MARK).exists());
        drop(made);
        assert!(!dir.exists());
        // Its mark changed while it ran: not its own any more, left.
        let made = Probe::make_named(&clones, id, "3333333333333333").unwrap();
        std::fs::write(made.dir.join(PROBE_MARK), "4444444444444444").unwrap();
        let dir = made.dir.clone();
        drop(made);
        assert!(dir.is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
        // Left by ended probes, made long ago: a record's that's there stays, as does an unmarked
        // one with something in it; a gone record's goes, unless a fetch of it holds its lock, as
        // does an empty one (a probe ended before it was marked).
        let mut left = Vec::new();
        for (rec, mark) in [(id, "5555555555555555"), (gone, "6666666666666666")] {
            let p = Probe::make_named(&clones, rec, mark).unwrap();
            left.push(p.dir.clone());
            std::mem::forget(p);
        }
        let unmarked = clones.join(format!("{PROBE}{gone}-7777777777777777"));
        std::fs::create_dir_all(&unmarked).unwrap();
        std::fs::write(unmarked.join("sentinel"), "not a probe's").unwrap();
        let empty = clones.join(format!("{PROBE}{gone}-9999999999999999"));
        std::fs::create_dir_all(&empty).unwrap();
        let past = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        for d in left.iter().chain([&unmarked, &empty]) {
            std::fs::File::open(d).unwrap().set_modified(past).unwrap();
        }
        let held = Lock::try_take(&host, gone).unwrap();
        clear_probes(&host, &clones, &[id.to_string()]);
        assert!(left[1].is_dir() && empty.is_dir(), "removed under a running fetch's lock");
        drop(held);
        clear_probes(&host, &clones, &[id.to_string()]);
        assert!(left[0].is_dir() && !left[1].exists() && !empty.exists());
        assert!(unmarked.join("sentinel").is_file() && taken.join("sentinel").is_file());
        // As its record goes: its own, and no other record's.
        let other = Probe::make_named(&clones, gone, "8888888888888888").unwrap();
        let other_dir = other.dir.clone();
        std::mem::forget(other);
        clear_record_probes(&host, id);
        assert!(!left[0].exists() && other_dir.is_dir() && unmarked.is_dir());
    }

    /// The folder reopened for a fetch must be the one observed: by its inode, and by its device
    /// within the boot the record's was seen in.
    #[test]
    fn the_folder_reopened_is_the_one_observed() {
        use crate::clone::{Device, Identity};
        let then = Device { dev: 7, boot: [1, 2] };
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        r.identity = Some(Identity { ino: 2, birth: Some((3, 4)), device: Some(then) });
        assert!(reopened(&r, 2, Some(then)));
        assert!(!reopened(&r, 5, Some(then)));
        assert!(!reopened(&r, 2, Some(Device { dev: 8, ..then })), "another device, this boot");
        assert!(reopened(&r, 2, Some(Device { dev: 8, boot: [1, 3] })), "after a reboot");
        assert!(reopened(&r, 2, None));
        r.identity = None;
        assert!(!reopened(&r, 2, Some(then)));
    }

    /// Whether the host's git is at least `major.minor`.
    fn git_at_least(host: &Host, major: u32, minor: u32) -> bool {
        let o = host.own_git().arg("version").output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout);
        let v: Vec<u32> = (text.split_whitespace().nth(2).unwrap_or(""))
            .split('.')
            .take(2)
            .filter_map(|n| n.parse().ok())
            .collect();
        v.len() == 2 && (v[0], v[1]) >= (major, minor)
    }

    /// A clone listing more branches named like the ticket's than taskman reads is stopped as it
    /// passes that, and nothing comes: ls-remote prints each ref that ends with the name it's
    /// given after a slash (`refs/heads/eng-52-1/refs/heads/eng-52`).
    #[test]
    fn a_clone_listing_too_much_is_stopped() {
        let Some((host, repo, r, work)) = ready("listing") else { return };
        let line = |n| format!("create refs/heads/eng-52-{n}/refs/heads/eng-52 {work}\n");
        let lines: String = (0..2000).map(line).collect();
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(&r.path).args(["update-ref", "--stdin"]);
        let o = crate::proc::run_with_input(&mut cmd, lines.into_bytes(), Duration::from_secs(30));
        assert!(o.unwrap().status.success());
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("lists more than 64 KiB of branches"), "{why}");
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// A shallow repository of the user's isn't fetched into: what comes can't be checked whole
    /// against commits it lacks.
    #[test]
    fn a_shallow_project_isnt_fetched_into() {
        let Some((host, repo, r, _)) = ready("shallow-project") else { return };
        std::fs::write(repo.join(".git/shallow"), r.start.clone().unwrap() + "\n").unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert_eq!(why, super::super::make::SHALLOW_PROJECT);
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// A git that hangs as `import` is set is ended at the fetch's end and `IMPORT_GRACE`, never
    /// let run its 5 s: a turn's end's hook mustn't pass Claude Code's.
    #[test]
    fn a_hung_import_is_ended_in_its_grace() {
        let Some((host, repo, r, _)) = ready("hung-import") else { return };
        let stub = host.state.join("hanging-git");
        let real = host.programs.git.to_str().unwrap().to_string();
        let script = format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = update-ref ] && exec sleep 30; done\n\
             exec '{real}' \"$@\"\n"
        );
        std::fs::write(&stub, script).unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        // Time enough for all before the import on a slow machine; `LATE` has the fetch end
        // only as it runs out, so the import has its grace alone.
        let limit = Duration::from_secs(6);
        LATE.set(true);
        make::tests::USER_GIT.set(Some(stub));
        let until = Instant::now() + limit;
        let got = fetch(&host, &r, Why::Turn, limit);
        let ended = Instant::now();
        make::tests::USER_GIT.set(None);
        LATE.set(false);
        let why = got.unwrap_err();
        assert!(why.starts_with(&format!("couldn't set {}", r.reference("import"))), "{why}");
        let bound = until + IMPORT_GRACE + crate::proc::STOP_GRACE + Duration::from_millis(400);
        assert!(
            ended < bound,
            "ended {:?} after the fetch's limit",
            ended.saturating_duration_since(until)
        );
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// Checks that leave too little time for the transaction leave the branch for the next
    /// fetch: one stopped part-way could move the branch and not `set`.
    #[test]
    fn a_branch_is_moved_only_with_the_time_to_move_it() {
        let Some((host, repo, r, _)) = ready("floor") else { return };
        let start = r.start.clone().unwrap();
        let tree = format!("{start}^{{tree}}");
        let work = git(&host, &repo, &["commit-tree", &tree, "-p", &start, "-m", "work"]);
        // Seconds for the checks, which end only with half the floor left.
        SLOW_CHECKS.set(true);
        let kept = follow(&host, &r, &work, Instant::now() + Duration::from_secs(3));
        SLOW_CHECKS.set(false);
        assert!(kept.as_deref().unwrap_or("").ends_with("the next fetch tries"), "{kept:?}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), r.start);
        assert_eq!(follow(&host, &r, &work, Instant::now() + FETCH_LIMIT), None);
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), Some(work));
    }

    /// On a drive that takes no links, objects are renamed in, and one already there is never
    /// replaced: by a rename that won't, or where that's refused, by looking first.
    /// On a drive without links, objects move in by a rename that won't replace one there; on
    /// one without that either, they don't move at all, and nothing there is touched.
    #[test]
    fn objects_move_in_on_a_drive_without_links() {
        let dir = crate::store::scratch::dir().join("no-links");
        for how in [1, 2] {
            let (incoming, objects) =
                (dir.join(format!("in{how}")), dir.join(format!("objects{how}")));
            for d in [
                incoming.join("pack"),
                incoming.join("ab"),
                objects.join("pack"),
                objects.join("ab"),
            ] {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(incoming.join("pack/p.pack"), "new pack").unwrap();
            std::fs::write(incoming.join("pack/p.idx"), "new idx").unwrap();
            std::fs::write(incoming.join("ab/cd"), "fetched").unwrap();
            std::fs::write(objects.join("ab/cd"), "there").unwrap();
            NO_LINKS.set(how);
            let moved = move_in(&incoming, &objects, &moves(&incoming).unwrap());
            NO_LINKS.set(0);
            if how == 2 {
                let why = moved.unwrap_err();
                assert!(why.contains("neither a hard link nor a rename"), "{why}");
                assert_eq!(std::fs::read_to_string(objects.join("ab/cd")).unwrap(), "there");
                assert!(!objects.join("pack/p.pack").exists());
                continue;
            }
            moved.unwrap();
            let read = |p: &str| std::fs::read_to_string(objects.join(p)).unwrap();
            assert_eq!(
                (read("pack/p.pack"), read("pack/p.idx")),
                ("new pack".into(), "new idx".into())
            );
            assert_eq!(read("ab/cd"), "there", "an object there was replaced ({how})");
            assert!(!incoming.join("pack/p.pack").exists());
        }
    }

    #[test]
    fn a_path_is_quoted_as_git_reads_an_alternate() {
        assert_eq!(quote_c(Path::new("/a:b/c")), "\"/a:b/c\"");
        assert_eq!(quote_c(Path::new("/a\"b\\c\nd")), "\"/a\\\"b\\\\c\\012d\"");
    }

    #[test]
    fn counts_what_git_says_the_objects_take() {
        let out = b"count: 3\nsize: 12\nin-pack: 9\npacks: 1\nsize-pack: 20\nprune-packable: 0\n\
                    garbage: 0\nsize-garbage: 1\n";
        assert_eq!(count(out), Some(33 * 1024));
        assert_eq!(count(b"nothing\n"), None);
        assert_eq!(count(b"size: lots\n"), None);
    }

    /// Where HEAD is, from `git symbolic-ref -q HEAD`, the session's text: a branch by its name,
    /// another ref whole, 1 detached; anything else, or a name too long or of more than a line,
    /// can't be told.
    #[test]
    fn head_is_read_from_symbolic_ref() {
        assert_eq!(on(0, b"refs/heads/feature/x\n"), Some(On::Branch("feature/x".into())));
        assert_eq!(on(0, b"refs/remotes/o/x\n"), Some(On::Branch("refs/remotes/o/x".into())));
        assert_eq!(on(1, b""), Some(On::Detached));
        for (code, out) in [(0, &b""[..]), (0, b"\n"), (0, b"a\nb\n"), (0, b"x"), (128, b"x\n")] {
            assert_eq!(on(code, out), None, "{out:?}");
        }
        assert_eq!(on(0, b"\xff\n"), None);
        let long = format!("refs/heads/{}\n", "x".repeat(HEAD_MOST));
        assert_eq!(on(0, long.as_bytes()), None);
    }
}
