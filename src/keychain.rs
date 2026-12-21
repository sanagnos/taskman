//! The OS keychain the account form can save a token to: the macOS Keychain through `security`, or
//! the Linux Secret Service (GNOME Keyring, KWallet) through `secret-tool`. Each item is taskman's
//! own: service `taskman`, and as its account the name its `keychain:` source gives (the account's
//! id, like `jira-1`). The token goes to the program on stdin, never on its command line, where
//! `ps` would show it. See "Tokens in the keychain" in docs/design.md.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

/// The service every item of taskman's is saved under.
pub const SERVICE: &str = "taskman";

/// How an account's token field names an item: `keychain:jira-1`.
pub const PREFIX: &str = "keychain:";

/// How long saving or reading may take: long enough to unlock the keychain in its own window.
pub const LIMIT: Duration = Duration::from_secs(60);

/// How long the check for a keychain may take; it opens no window.
const PROBE_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// macOS's `security`.
    MacOs,
    /// `secret-tool`, from libsecret.
    SecretService,
}

/// Whether a keychain can be reached (`Keychain::reach`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    Answers,
    /// Its program runs, but no keychain answers it.
    Silent,
    /// Its program isn't installed.
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Keychain {
    kind: Kind,
    program: PathBuf,
}

/// The source that reads the item `name`.
pub fn source(name: &str) -> String {
    format!("{PREFIX}{name}")
}

/// The item a `keychain:` source names, if it's one and the name is valid.
pub fn name_of(source: &str) -> Option<&str> {
    source.trim().strip_prefix(PREFIX).filter(|n| is_name(n))
}

/// Names are taskman's own (account ids), so they need no quoting anywhere: letters, digits, `.`,
/// `_` and `-`.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The longest line `security -i` reads whole, its newline and the C string's end included
/// (`MAX_LINE_LEN` in Apple's security tool).
const SECURITY_LINE: usize = 4096;

/// What `check_token` says of an empty token.
pub const NO_TOKEN: &str = "Paste the token into the Token field";

/// Refuses what can't be a token, before anything runs: Jira's and Linear's are printable ASCII
/// with no spaces, and `security -i` reads one command a line. Never repeats the value.
pub fn check_token(token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err(NO_TOKEN.into());
    }
    if token.len() > 4096 || !token.chars().all(|c| c.is_ascii_graphic()) {
        return Err(
            "That doesn't look like a token: paste the token alone, with no spaces or line breaks"
                .into(),
        );
    }
    Ok(())
}

/// The command `security -i` saves item `name` by.
fn security_line(name: &str, label: &str, token: &str) -> String {
    format!(
        "add-generic-password -U -s {} -a {} -l {} -w {}\n",
        quote(SERVICE),
        quote(name),
        quote(label),
        quote(token)
    )
}

/// `s` in double quotes, as `security -i` splits its lines.
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Keychain {
    /// This OS's keychain, through its program on PATH. Unit tests get a stub in their scratch
    /// folder instead (`stub`), so none touches a real keychain; without one, it isn't found.
    pub fn os() -> Self {
        let kind = if cfg!(target_os = "macos") { Kind::MacOs } else { Kind::SecretService };
        let name = match kind {
            Kind::MacOs => "security",
            Kind::SecretService => "secret-tool",
        };
        #[cfg(test)]
        let program = crate::store::scratch::dir().join("bin").join(name);
        #[cfg(not(test))]
        let program = PathBuf::from(name);
        Self { kind, program }
    }

    /// The program it's reached through.
    pub fn tool(&self) -> &'static str {
        match self.kind {
            Kind::MacOs => "security",
            Kind::SecretService => "secret-tool",
        }
    }

    /// What the user calls it, after "your".
    pub fn label(&self) -> &'static str {
        match self.kind {
            Kind::MacOs => "macOS Keychain",
            Kind::SecretService => "keyring",
        }
    }

    /// Whether there's a keychain to save to: `security` answers, or `secret-tool` reaches a
    /// Secret Service. Without a desktop session (WSL, a server) it finds none and says so on
    /// stderr; an item that isn't there is only exit status 1. Asks for no unlocking. Runs a
    /// program, so not on the UI thread.
    pub fn probe(&self) -> bool {
        self.reach() == Reach::Answers
    }

    /// `probe`, telling a keychain that doesn't answer from a program that isn't installed, where
    /// no token can have been saved.
    pub fn reach(&self) -> Reach {
        let out = match self.kind {
            Kind::MacOs => self.run(&["default-keychain"], None, PROBE_LIMIT),
            Kind::SecretService => {
                self.run(&["lookup", "service", SERVICE, "account", "probe"], None, PROBE_LIMIT)
            }
        };
        let answers = match out {
            Ok(o) if o.status.success() => true,
            Ok(o) => {
                self.kind == Kind::SecretService
                    && o.status.code() == Some(1)
                    && o.stderr.is_empty()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Reach::Missing,
            Err(_) => false,
        };
        if answers { Reach::Answers } else { Reach::Silent }
    }

    /// Whether `find` finding nothing means there's nothing: not with secret-tool, which says the
    /// same when its unlock prompt is dismissed.
    pub fn none_is_sure(&self) -> bool {
        self.kind == Kind::MacOs
    }

    /// Saves `token` as item `name`, replacing one saved before, then reads it back to be sure the
    /// keychain kept it whole.
    pub fn store(&self, name: &str, token: &str) -> Result<(), String> {
        check_token(token)?;
        if !is_name(name) {
            return Err(format!("{name} can't name a keychain item"));
        }
        let label = format!("{SERVICE} {name}");
        let out = match self.kind {
            // `-w` with no value would ask on the terminal, and a value on the command line shows in
            // `ps`; `security -i` reads the whole command from stdin instead. `-U` updates an item
            // saved before.
            Kind::MacOs => {
                let line = security_line(name, &label, token);
                // `security -i` reads a line into a buffer of this many bytes, its end included,
                // and would split a longer one into two commands.
                if line.len() >= SECURITY_LINE {
                    return Err(format!(
                        "couldn't save the token to your {}: it's too long for it",
                        self.label()
                    ));
                }
                self.run(&["-i"], Some(line.into_bytes()), LIMIT)
            }
            // Reads the secret from stdin when it isn't a terminal; an item with the same
            // attributes is replaced.
            Kind::SecretService => self.run(
                &["store", &format!("--label={label}"), "service", SERVICE, "account", name],
                Some(token.as_bytes().to_vec()),
                LIMIT,
            ),
        }
        .map_err(|e| self.failed("save the token to", &e))?;
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let failed = |why: &str| format!("couldn't save the token to your {}: {why}", self.label());
        if !out.status.success() {
            return Err(failed(&why));
        }
        // `security -i` may exit 0 when its command failed, so reading back is the test.
        match self.find(name) {
            Ok(Some(read)) if read == token => Ok(()),
            _ if !why.is_empty() => Err(failed(&why)),
            Ok(Some(_)) => Err(failed("it kept a different token")),
            Ok(None) => Err(failed("it kept nothing")),
            Err(e) => Err(e),
        }
    }

    /// The token saved as item `name`.
    pub fn read(&self, name: &str) -> Result<String, String> {
        self.find(name)?.ok_or_else(|| {
            format!(
                "no token saved as {SERVICE} {name} in your {}; paste it in the account's settings",
                self.label()
            )
        })
    }

    /// The token saved as item `name`, or none if there's no such item. An error is a keychain
    /// that couldn't be read: locked, its prompt cancelled, or not there. Linux's secret-tool
    /// answers a locked keyring whose prompt was dismissed as it answers no item, so there that
    /// reads as none.
    pub fn find(&self, name: &str) -> Result<Option<String>, String> {
        if !is_name(name) {
            return Err(format!("{name} can't name a keychain item"));
        }
        let out = match self.kind {
            Kind::MacOs => {
                self.run(&["find-generic-password", "-s", SERVICE, "-a", name, "-w"], None, LIMIT)
            }
            Kind::SecretService => {
                self.run(&["lookup", "service", SERVICE, "account", name], None, LIMIT)
            }
        }
        .map_err(|e| self.failed("read the token from", &e))?;
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Not found: `security` exits 44, `secret-tool` 1 with nothing to say.
        let missing = match self.kind {
            Kind::MacOs => out.status.code() == Some(44),
            Kind::SecretService => stderr.is_empty(),
        };
        match () {
            _ if out.status.success() && !token.is_empty() => Ok(Some(token)),
            _ if missing || out.status.success() => Ok(None),
            _ => Err(format!("couldn't read the token from your {}: {stderr}", self.label())),
        }
    }

    /// Deletes item `name`; one that's already gone is fine.
    pub fn delete(&self, name: &str) -> Result<(), String> {
        if !is_name(name) {
            return Err(format!("{name} can't name a keychain item"));
        }
        let out = match self.kind {
            Kind::MacOs => {
                self.run(&["delete-generic-password", "-s", SERVICE, "-a", name], None, LIMIT)
            }
            Kind::SecretService => {
                self.run(&["clear", "service", SERVICE, "account", name], None, LIMIT)
            }
        }
        .map_err(|e| self.failed("delete the token from", &e))?;
        if out.status.success() || (self.kind == Kind::MacOs && out.status.code() == Some(44)) {
            return Ok(());
        }
        Err(format!(
            "couldn't delete the token from your {}: {}",
            self.label(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    /// The command that deletes item `name` by hand, for when `delete` couldn't. Names need no
    /// quoting (`is_name`).
    pub fn delete_command(&self, name: &str) -> String {
        match self.kind {
            Kind::MacOs => format!("security delete-generic-password -s {SERVICE} -a {name}"),
            Kind::SecretService => format!("secret-tool clear service {SERVICE} account {name}"),
        }
    }

    fn run(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        limit: Duration,
    ) -> std::io::Result<Output> {
        let cmd = &mut Command::new(&self.program);
        cmd.args(args);
        match input {
            Some(input) => crate::proc::run_with_input(cmd, input, limit),
            None => crate::proc::run(cmd, limit),
        }
    }

    /// Why running the program failed, for "couldn't `what` your keychain".
    fn failed(&self, what: &str, e: &std::io::Error) -> String {
        match e.kind() {
            std::io::ErrorKind::NotFound => format!(
                "couldn't {what} your {}: {} isn't installed",
                self.label(),
                self.program.display()
            ),
            std::io::ErrorKind::TimedOut => format!(
                "couldn't {what} your {}: no answer within {}s; is it locked?",
                self.label(),
                LIMIT.as_secs()
            ),
            _ => format!("couldn't {what} your {}: {e}", self.label()),
        }
    }
}

/// A stub keychain (tests/fixtures/keychain-stub.sh) as this OS's, where `Keychain::os` looks
/// in unit tests; returns its folder, where it keeps its items and logs its calls.
#[cfg(test)]
pub fn stub() -> PathBuf {
    let k = Keychain::os();
    write_stub(&k.program);
    k.program.parent().unwrap().to_path_buf()
}

/// Puts `script` in the place of the stub `program`, run by nothing half written.
#[cfg(test)]
pub fn replace_stub(program: &std::path::Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let text = program.with_extension("text");
    std::fs::write(&text, script).unwrap();
    // By cp, as `write_stub` does.
    let copied = std::process::Command::new("cp").arg(&text).arg(program).status().unwrap();
    assert!(copied.success());
    std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stub of the macOS Keychain, whatever the OS, for screens that name it.
#[cfg(test)]
pub fn macos_stub() -> Keychain {
    let program = crate::store::scratch::dir().join("bin-macos").join("security");
    write_stub(&program);
    Keychain { kind: Kind::MacOs, program }
}

#[cfg(test)]
fn write_stub(program: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    // Its items' folder made here: the stub makes nothing (see tests/fixtures/keychain-stub.sh).
    std::fs::create_dir_all(program.parent().unwrap().join("items")).unwrap();
    // Copied by cp, not written here: a process another test starts at that moment inherits a
    // file this one has open to write, and running the stub then fails ("Text file busy"). Copied
    // aside and renamed, so no test runs it half written.
    let tmp = program.with_extension("tmp");
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/keychain-stub.sh");
    let copied = std::process::Command::new("cp").arg(fixture).arg(&tmp).status().unwrap();
    assert!(copied.success(), "cp {fixture} {}", tmp.display());
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, program).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stub of `kind` in this test's scratch folder.
    fn stubbed(kind: Kind) -> (Keychain, PathBuf) {
        let name = if kind == Kind::MacOs { "security" } else { "secret-tool" };
        let dir = crate::store::scratch::dir().join(format!("stub-{name}"));
        let program = dir.join(name);
        write_stub(&program);
        (Keychain { kind, program }, dir)
    }

    #[test]
    fn names_and_sources() {
        assert_eq!(source("jira-1"), "keychain:jira-1");
        assert_eq!(name_of("keychain:jira-1"), Some("jira-1"));
        assert_eq!(name_of(" keychain:linear-2 "), Some("linear-2"));
        for bad in ["keychain:", "keychain:a b", "keychain:a;rm", "env:X", "cmd:x", "jira-1"] {
            assert_eq!(name_of(bad), None, "{bad}");
        }
        assert!(!is_name(&"a".repeat(65)));
    }

    #[test]
    fn a_token_too_long_for_securitys_line_is_refused_there_only() {
        let longest = "t".repeat(4096);
        assert!(check_token(&longest).is_ok() && check_token(&format!("{longest}t")).is_err());
        let (k, _) = stubbed(Kind::SecretService);
        k.store("jira-1", &longest).unwrap();
        assert_eq!(k.read("jira-1").unwrap(), longest);
        // With `security -i`, the command around the token counts too.
        let (k, dir) = stubbed(Kind::MacOs);
        let around = security_line("jira-1", &format!("{SERVICE} jira-1"), "").len();
        let fits = "t".repeat(SECURITY_LINE - around - 1);
        k.store("jira-1", &fits).unwrap();
        assert_eq!(k.read("jira-1").unwrap(), fits);
        let _ = std::fs::remove_file(dir.join("calls"));
        let e = k.store("jira-1", &format!("{fits}t")).unwrap_err();
        assert!(e.contains("too long for it") && !e.contains("tttt"), "{e}");
        assert!(!dir.join("calls").exists(), "nothing was run");
    }

    #[test]
    fn refuses_what_cannot_be_a_token_without_repeating_it() {
        assert!(check_token("ATATT3xFfGF0-abc_DEF=12AB34CD").is_ok());
        assert!(check_token("lin_api_0123456789abcdef").is_ok());
        assert_eq!(check_token("").unwrap_err(), "Paste the token into the Token field");
        for bad in ["two words", "line\nbreak", "tab\there", "ünïcode"] {
            let e = check_token(bad).unwrap_err();
            assert!(e.starts_with("That doesn't look like a token") && !e.contains(bad), "{e}");
        }
    }

    #[test]
    fn says_how_to_delete_an_item_by_hand() {
        assert_eq!(
            stubbed(Kind::MacOs).0.delete_command("jira-1"),
            "security delete-generic-password -s taskman -a jira-1"
        );
        assert_eq!(
            stubbed(Kind::SecretService).0.delete_command("jira-1"),
            "secret-tool clear service taskman account jira-1"
        );
    }

    #[test]
    fn quotes_for_security_i() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn saves_reads_replaces_and_deletes_on_both() {
        for kind in [Kind::MacOs, Kind::SecretService] {
            let (k, dir) = stubbed(kind);
            assert!(k.probe(), "{kind:?}");
            let missing = k.read("jira-1").unwrap_err();
            assert!(missing.starts_with("no token saved as taskman jira-1 in your"), "{missing}");
            k.store("jira-1", "ATATT-first").unwrap();
            assert_eq!(k.read("jira-1").unwrap(), "ATATT-first");
            k.store("jira-1", "ATATT-second").unwrap();
            assert_eq!(k.read("jira-1").unwrap(), "ATATT-second");
            k.delete("jira-1").unwrap();
            assert!(k.read("jira-1").is_err());
            // Already gone is fine.
            k.delete("jira-1").unwrap();
            // The token was never an argument.
            let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
            assert!(!calls.contains("ATATT"), "{calls}");
        }
    }

    #[test]
    fn security_gets_the_whole_command_on_stdin() {
        let (k, dir) = stubbed(Kind::MacOs);
        k.store("linear-2", "lin_api_mock").unwrap();
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        assert!(calls.starts_with("security -i\n"), "{calls}");
        let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
        assert_eq!(
            stdin,
            "stdin: add-generic-password -U -s \"taskman\" -a \"linear-2\" -l \"taskman linear-2\" -w \"lin_api_mock\"\n"
        );
    }

    #[test]
    fn says_why_when_there_is_no_keychain() {
        for kind in [Kind::MacOs, Kind::SecretService] {
            let (k, dir) = stubbed(kind);
            std::fs::write(dir.join("fail"), "Cannot autolaunch D-Bus without X11 $DISPLAY")
                .unwrap();
            assert!(!k.probe());
            let e = k.store("jira-1", "ATATT-mock").unwrap_err();
            assert!(e.contains("Cannot autolaunch D-Bus"), "{e}");
            let e = k.read("jira-1").unwrap_err();
            assert!(
                e.starts_with("couldn't read the token from your") && e.contains("D-Bus"),
                "{e}"
            );
            let gone = Keychain { kind, program: dir.join("missing") };
            assert!(!gone.probe());
            let e = gone.read("jira-1").unwrap_err();
            assert!(e.ends_with("missing isn't installed"), "{e}");
        }
    }
}
