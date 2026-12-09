//! What `service install` checks of the projects' tokens. The service starts taskman through the
//! user's login shell, which reads ~/.profile or ~/.zprofile and not ~/.bashrc or ~/.zshrc: an
//! `env:` variable exported only there is set in the shell installing the service and missing in
//! the service, where every ticket would show no tracker title. So install asks what the service
//! would have: what its manager starts the login shell with (`Base`), then the login shell itself,
//! started as the service starts it. Only whether each variable is set: no value comes back to
//! taskman, and none is printed or kept.

use super::{User, service_shell};
use crate::cli::out;
use crate::store::{self, Config, Saved};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How long the login shell gets: its startup files run, and one may hang.
const LIMIT: Duration = Duration::from_secs(5);

/// How long the manager gets to say what it starts the service with.
const ASK: Duration = Duration::from_secs(5);

/// The line the check ends with: without it, the startup files ended the shell, or it hung.
const DONE: &str = "taskman-check-done";

/// How the check's line with the login shell's `ZDOTDIR` starts: zsh reads its login file there,
/// and a ~/.zshenv may set it without exporting it, so only the shell itself knows.
const ZDOTDIR: &str = "taskman-zdotdir=";

/// launchd's PATH for a user's agents, which the plist doesn't change before the login shell.
const LAUNCHD_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// systemd's PATH for a user's services, when its manager doesn't say one.
const SYSTEMD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin";

/// The `env:` variables the projects' trackers read their tokens from, each once.
pub fn project_vars(saved: &Saved, config: &Config) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for tracker in saved.projects.iter().filter_map(|p| p.tracker.as_ref()) {
        let Some(account) = config.account_for(tracker).map(|i| &config.accounts[i]) else {
            continue;
        };
        let Some(name) = account.token.trim().strip_prefix("env:").map(str::trim) else {
            continue;
        };
        if store::is_env_name(name) && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// What the service's manager starts its login shell with, as far as the check needs: its PATH,
/// which the login shell's startup files run with, and which of the names it sets itself
/// (systemd's environment.d and set-environment, launchd's setenv).
#[derive(Debug, PartialEq)]
pub struct Base {
    pub path: String,
    pub set: Vec<String>,
}

/// systemd's `Base`, from `systemctl --user show-environment` (`systemctl`, the program). A shell
/// takes its output and hands taskman only the names, and PATH: the values stay in that shell.
/// None when the manager can't be asked.
pub fn systemd_base(systemctl: &str, names: &[String]) -> Option<Base> {
    let out = manager_says(systemctl, SYSTEMD_NAMES, &[])?;
    let lines: Vec<&str> = out.lines().collect();
    let path = lines.iter().find_map(|l| l.strip_prefix("PATH="));
    // systemd quotes a value with what a shell would take specially as $'…'.
    let path = path.filter(|p| !p.starts_with("$'")).unwrap_or(SYSTEMD_PATH);
    let set = names.iter().filter(|n| lines.contains(&n.as_str())).cloned().collect();
    Some(Base { path: path.to_string(), set })
}

/// The shell that gives `systemd_base` the manager's variables: each one's name, PATH whole.
const SYSTEMD_NAMES: &str = r#"env=$("$0" --user show-environment) || exit 1
printf '%s\n' "$env" | while IFS= read -r line; do
  case $line in
    PATH=*) printf '%s\n' "$line" ;;
    *=*) printf '%s\n' "${line%%=*}" ;;
  esac
done
echo taskman-check-done"#;

/// launchd's `Base`: its PATH, and the names `launchctl getenv` (`launchctl`, the program) has a
/// value for, which a shell checks without handing taskman the value. None when it can't run.
pub fn launchd_base(launchctl: &str, names: &[String]) -> Option<Base> {
    let out = manager_says(launchctl, LAUNCHD_NAMES, names)?;
    let lines: Vec<&str> = out.lines().collect();
    let set = names.iter().filter(|n| lines.contains(&n.as_str())).cloned().collect();
    Some(Base { path: LAUNCHD_PATH.into(), set })
}

const LAUNCHD_NAMES: &str = r#"command -v "$0" >/dev/null || exit 1
for name in "$@"; do
  [ -n "$("$0" getenv "$name" 2>/dev/null)" ] && printf '%s\n' "$name"
done
echo taskman-check-done"#;

/// What `script` prints, run by sh with `program` as `$0` and `args` after: None unless it ran
/// to its end (`DONE`).
fn manager_says(program: &str, script: &str, args: &[String]) -> Option<String> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(script).arg(program).args(args);
    let out = crate::proc::run(&mut cmd, ASK).ok().filter(|o| o.status.success())?;
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    out.lines().any(|l| l == DONE).then_some(out)
}

/// The check the login shell runs: each name it doesn't set, a line each, its `ZDOTDIR`, then
/// `DONE`, into the
/// file `$1` rather than its output, which a program its startup files left running may hold open.
/// Errors go nowhere, as a startup file's `set -x` would trace the values there. `names` are
/// variable names (`store::is_env_name`), which need no quoting.
fn script(names: &[String]) -> String {
    let mut s = String::from("exec 2>/dev/null\n{\n");
    for n in names {
        s.push_str(&format!("[ -n \"${{{n}:-}}\" ] || echo {n}\n"));
    }
    s.push_str(&format!("printf '%s\\n' \"{ZDOTDIR}${{ZDOTDIR:-}}\"\necho {DONE}\n}} >>\"$1\"\n"));
    s
}

/// The names among `names` the check's output `out` says aren't set, or None when it didn't run
/// to its end. Other lines are left out.
fn missing(out: &str, names: &[String]) -> Option<Vec<String>> {
    let lines: Vec<&str> = out.lines().map(|l| l.trim_end_matches('\r')).collect();
    if !lines.contains(&DONE) {
        return None;
    }
    Some(names.iter().filter(|n| lines.contains(&n.as_str())).cloned().collect())
}

/// The login shell's `ZDOTDIR`, from the check's output `out`, when it set one that's a folder's
/// whole path.
fn zdotdir(out: &str) -> Option<PathBuf> {
    let dir = out.lines().find_map(|l| l.strip_prefix(ZDOTDIR))?;
    Some(PathBuf::from(dir)).filter(|d| d.is_absolute())
}

/// What the check found.
#[derive(Debug, PartialEq)]
enum Checked {
    Missing(Vec<String>),
    /// It couldn't tell, and why.
    Unknown(String),
}

/// A file of this user's alone for the check's lines, removed when dropped.
struct Lines(PathBuf);

impl Lines {
    fn new() -> std::io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!("taskman-check-{}-{nanos}", std::process::id());
        let path = std::env::temp_dir().join(name);
        // Never one that's there, a link included.
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        Ok(Lines(path))
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs the check in `shell`, the service's (`service_shell`), as the service starts it: a login
/// shell with only the user's own variables and `path`, stdin from /dev/null and no terminal
/// (`proc::run`). With what it found, the login shell's `ZDOTDIR`, if it set one.
fn check(
    shell: &str,
    user: &User,
    path: &str,
    names: &[String],
    limit: Duration,
) -> (Checked, Option<PathBuf>) {
    let lines = match Lines::new() {
        Ok(lines) => lines,
        Err(e) => return (Checked::Unknown(format!("no file for it: {e}")), None),
    };
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-c", &script(names), "taskman-check"])
        .arg(&lines.0)
        .env_clear()
        .env("HOME", &user.home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", &user.shell)
        .env("PATH", path)
        .current_dir(&user.home);
    let ran = crate::proc::run(&mut cmd, limit);
    // Read past the limit too: a program the startup files started may hold the output open.
    let said = std::fs::read_to_string(&lines.0).unwrap_or_default();
    if let Some(names) = missing(&said, names) {
        return (Checked::Missing(names), zdotdir(&said));
    }
    let checked = match ran {
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Checked::Unknown(format!("it didn't finish within {}s", limit.as_secs()))
        }
        Err(e) => Checked::Unknown(format!("it didn't start: {e}")),
        Ok(_) => Checked::Unknown(
            "its startup files ended it before the check, which would end the service's start \
             the same way: see taskman service status"
                .into(),
        ),
    };
    (checked, None)
}

/// The interactive file `shell` reads, where a variable the service lacks was likely exported.
fn interactive_file(shell: &str, zdotdir: Option<&Path>) -> Option<String> {
    match shell.rsplit('/').next() {
        Some("zsh") => Some(match zdotdir.filter(|d| d.is_absolute()) {
            Some(dir) => store::tilde(&dir.join(".zshrc")),
            None => "~/.zshrc".into(),
        }),
        Some("bash") => Some("~/.bashrc".into()),
        _ => None,
    }
}

/// What install says about `checked`: nothing when every variable is set. `shell` is the one the
/// service starts through, `file` the login file it reads (`store::login_file`), `interactive`
/// the user's own shell's interactive file, if it has one; `asked`, whether the manager said what
/// it sets itself, without which a variable may be set there after all.
fn said(
    checked: &Checked,
    names: &[String],
    shell: &str,
    file: &str,
    interactive: Option<&str>,
    asked: bool,
) -> String {
    let shell = shell.rsplit('/').next().unwrap_or(shell);
    let guide = "A cmd: token that needs nobody logged in avoids this, such as the file the \
                 account form keeps a token in: see Storing a token in taskman's guide.";
    match checked {
        Checked::Missing(missing) if missing.is_empty() => String::new(),
        Checked::Missing(missing) => {
            let also = interactive.map_or(String::new(), |i| format!(" and the top of {i}"));
            let not = if asked { "but not in" } else { "that may be missing in" };
            let unless =
                if asked { "" } else { " (unless you set them for the service another way)" };
            format!(
                "Token variables set in this shell {not} the service, which starts through \
                 {shell} and reads {file}: {}{unless}. Without them its tickets show no tracker \
                 title. Add their export lines to {file} too (or put them in a file only you can \
                 read, chmod 600, loaded from {file}{also}), then quit taskman in the service \
                 ({} q) and run taskman attach. {guide}",
                missing.join(", "),
                crate::keys::prefix()
            )
        }
        Checked::Unknown(why) => format!(
            "Couldn't check that the service, which starts through {shell} and reads {file}, \
             sets {} ({why}). Exported only in {}, they'd be missing there, and its tickets \
             would show no tracker title: they belong in {file}. {guide}",
            names.join(", "),
            interactive.unwrap_or("your shell's interactive file"),
        ),
    }
}

/// After install: warns of the projects' `env:` variables set in this shell that the service
/// won't have. Says nothing when there are none, or the state can't be read.
pub fn warn() {
    let (Ok(saved), Ok(config)) = (store::load(), store::load_config()) else { return };
    let set =
        |n: &String| std::env::var_os(n).is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    let names: Vec<String> = project_vars(&saved, &config).into_iter().filter(set).collect();
    if names.is_empty() {
        return;
    }
    let Ok(user) = User::me() else { return };
    let base = super::manager().base(&names);
    let asked = base.is_some();
    let (path, by_manager) = match base {
        Some(base) => (base.path, base.set),
        None => (std::env::var("PATH").unwrap_or_default(), vec![]),
    };
    let unsure: Vec<String> = names.iter().filter(|n| !by_manager.contains(n)).cloned().collect();
    let shell = service_shell();
    if unsure.is_empty() {
        return;
    }
    let (checked, found) = check(&shell, &user, &path, &unsure, LIMIT);
    // The service's zsh's own, when the check got to its end; this shell's otherwise.
    let zdotdir = match checked {
        Checked::Missing(_) => found,
        Checked::Unknown(_) => std::env::var_os("ZDOTDIR").map(PathBuf::from),
    };
    let file = store::login_file(&shell, &user.home, zdotdir.as_deref());
    let interactive = interactive_file(&user.shell.to_string_lossy(), zdotdir.as_deref());
    let text = said(&checked, &unsure, &shell, &file, interactive.as_deref(), asked);
    if !text.is_empty() {
        out!();
        for line in crate::util::wrap_words(&text, 100) {
            out!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    /// A scratch folder, removed when dropped, a failed assertion included.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("taskman-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        /// An executable script named `name` in it.
        fn script(&self, name: &str, text: &str) -> String {
            use std::os::unix::fs::PermissionsExt;
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_env_variables_the_projects_read() {
        let config: Config = serde_json::from_str(
            r#"{"accounts": [
                {"id": "jira-1", "provider": "jira", "site": "https://example.atlassian.net",
                 "token": "env:JIRA_TOKEN"},
                {"id": "linear-1", "provider": "linear", "site": "acme",
                 "token": " env: LINEAR_KEY "},
                {"id": "linear-2", "provider": "linear", "site": "other",
                 "token": "cmd:pass show x"},
                {"id": "linear-3", "provider": "linear", "site": "odd", "token": "env:NOT A NAME"}
            ]}"#,
        )
        .unwrap();
        let project = |name: &str, tracker: &str| {
            format!(r#"{{"name": "{name}", "repo": "/home/tester/{name}", "tracker": {tracker}}}"#)
        };
        let jira = r#"{"provider": "jira", "site": "https://example.atlassian.net"}"#;
        let linear = |site: &str| format!(r#"{{"provider": "linear", "site": "{site}"}}"#);
        let projects = [
            project("web", jira),
            project("api", jira),
            project("app", &linear("acme")),
            project("cli", &linear("other")),
            project("odd", &linear("odd")),
            project("docs", "null"),
        ];
        let saved: Saved =
            serde_json::from_str(&format!(r#"{{"projects": [{}]}}"#, projects.join(","))).unwrap();
        assert_eq!(project_vars(&saved, &config), names(&["JIRA_TOKEN", "LINEAR_KEY"]));
    }

    #[test]
    fn reads_only_the_check_s_own_lines() {
        let n = names(&["JIRA_TOKEN", "LINEAR_KEY"]);
        assert_eq!(missing("taskman-check-done\n", &n), Some(vec![]));
        let out = "JIRA_TOKEN is great\nLINEAR_KEY\r\ntaskman-check-done\n";
        assert_eq!(missing(out, &n), Some(names(&["LINEAR_KEY"])));
        assert_eq!(missing("LINEAR_KEY\n", &n), None, "ended before the check did");
        assert_eq!(missing("", &n), None);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Whatever lines come, only the names asked about count as missing, those that come
        /// alone on a line, and only once the check got to its end.
        #[test]
        fn any_lines_give_only_names_asked_about(
            lines in prop::collection::vec(
                prop_oneof![
                    Just(DONE.to_string()),
                    Just("A_TOKEN".to_string()),
                    Just("A_TOKEN\r".to_string()),
                    Just("A_TOKEN ".to_string()),
                    Just("xA_TOKEN".to_string()),
                    Just("B_TOKEN".to_string()),
                    "[ -~]{0,20}",
                ],
                0..8,
            ),
        ) {
            let n = names(&["A_TOKEN"]);
            let out = lines.join("\n");
            let done = lines.iter().any(|l| l == DONE);
            let named = lines.iter().any(|l| l == "A_TOKEN" || l == "A_TOKEN\r");
            match missing(&out, &n) {
                Some(found) => {
                    prop_assert!(done);
                    prop_assert_eq!(found, if named { n.clone() } else { vec![] });
                }
                None => prop_assert!(!done),
            }
        }
    }

    /// systemd says what it starts the service with; only the names and PATH reach taskman.
    #[test]
    fn systemd_says_its_path_and_which_names_it_sets() {
        let dir = Scratch::new("systemd-base");
        let systemctl = dir.script(
            "systemctl",
            "#!/bin/sh\n[ \"$*\" = '--user show-environment' ] || exit 2\n\
             printf 'HOME=/home/tester\\nPATH=/usr/bin:/bin\\nJIRA_TOKEN=s3cret\\n'\n",
        );
        let n = names(&["JIRA_TOKEN", "LINEAR_KEY"]);
        let said = manager_says(&systemctl, SYSTEMD_NAMES, &[]).unwrap();
        assert!(!said.contains("s3cret"), "{said}");
        assert_eq!(
            systemd_base(&systemctl, &n),
            Some(Base { path: "/usr/bin:/bin".into(), set: names(&["JIRA_TOKEN"]) })
        );
        let fails = dir.script("failing", "#!/bin/sh\nexit 1\n");
        assert_eq!(systemd_base(&fails, &n), None, "can't be asked");
        let no_path = dir.script("no-path", "#!/bin/sh\necho HOME=/x\n");
        assert_eq!(systemd_base(&no_path, &n).unwrap().path, SYSTEMD_PATH);
    }

    #[test]
    fn launchd_says_which_names_it_sets() {
        let dir = Scratch::new("launchd-base");
        let launchctl = dir.script(
            "launchctl",
            "#!/bin/sh\n[ \"$1\" = getenv ] || exit 2\n\
             [ \"$2\" = JIRA_TOKEN ] && echo s3cret\nexit 0\n",
        );
        let n = names(&["JIRA_TOKEN", "LINEAR_KEY"]);
        let said = manager_says(&launchctl, LAUNCHD_NAMES, &n).unwrap();
        assert!(!said.contains("s3cret"), "{said}");
        assert_eq!(
            launchd_base(&launchctl, &n),
            Some(Base { path: LAUNCHD_PATH.into(), set: names(&["JIRA_TOKEN"]) })
        );
        let gone = dir.0.join("not-there").to_string_lossy().into_owned();
        assert_eq!(launchd_base(&gone, &n), None, "can't be asked");
    }

    /// The check, run in a real sh against a scratch home: a variable its ~/.profile exports is
    /// set, one exported only in this process isn't, whatever the profile prints or asks; one that
    /// ends the shell or hangs leaves it unknown; one that leaves a program running is read past.
    #[test]
    fn the_login_shell_says_what_it_sets() {
        let home = Scratch::new("login-check");
        let user = User { name: "tester".into(), shell: "/bin/sh".into(), home: home.0.clone() };
        let n = names(&["TASKMAN_TEST_IN_PROFILE", "TASKMAN_TEST_NOWHERE"]);
        let profile = home.0.join(".profile");
        let run = |text: &str, limit| {
            std::fs::write(&profile, text).unwrap();
            check("/bin/sh", &user, "/usr/bin:/bin", &n, limit).0
        };
        let wanted = Checked::Missing(names(&["TASKMAN_TEST_NOWHERE"]));
        let set = "export TASKMAN_TEST_IN_PROFILE=x\n";
        let long = Duration::from_secs(30);
        assert_eq!(run(set, long), wanted);
        assert_eq!(run(&format!("echo hello\n{set}"), long), wanted);
        assert_eq!(run(&format!("set -x\n{set}"), long), wanted);
        // stdin is /dev/null: a prompt reads nothing.
        assert_eq!(run(&format!("read answer\n{set}"), long), wanted);
        assert!(matches!(run("exit 0\n", long), Checked::Unknown(why) if why.contains("ended")));
        let short = Duration::from_secs(1);
        assert_eq!(run("sleep 30\n", short), Checked::Unknown("it didn't finish within 1s".into()));
        // A program left running holds the output open past the limit; the check had finished.
        assert_eq!(run(&format!("sleep 30 &\n{set}"), short), wanted);
        // ZDOTDIR as the login shell has it, exported or not.
        std::fs::write(&profile, format!("ZDOTDIR=$HOME/zsh\n{set}")).unwrap();
        let (checked, zdotdir) = check("/bin/sh", &user, "/usr/bin:/bin", &n, long);
        assert_eq!((checked, zdotdir), (wanted, Some(home.0.join("zsh"))));
        std::fs::write(&profile, set).unwrap();
        assert_eq!(check("/bin/sh", &user, "/usr/bin:/bin", &n, long).1, None);
    }

    #[test]
    fn says_what_to_add_and_where() {
        let n = names(&["JIRA_TOKEN", "LINEAR_KEY"]);
        let all_set = Checked::Missing(vec![]);
        assert_eq!(said(&all_set, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), true), "");
        let one = Checked::Missing(names(&["LINEAR_KEY"]));
        let text = said(&one, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), true);
        assert!(text.starts_with(
            "Token variables set in this shell but not in the service, which starts through bash \
             and reads ~/.profile: LINEAR_KEY. "
        ));
        assert!(text.contains("Add their export lines to ~/.profile too"), "{text}");
        assert!(text.contains("loaded from ~/.profile and the top of ~/.bashrc)"), "{text}");
        assert!(text.ends_with("see Storing a token in taskman's guide."));
        // The manager couldn't be asked: it may set them itself.
        let text = said(&one, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), false);
        assert!(
            text.starts_with(
                "Token variables set in this shell that may be missing in the service, which \
                 starts through bash and reads ~/.profile: LINEAR_KEY (unless you set them for \
                 the service another way). "
            ),
            "{text}"
        );
        // fish's user: the service starts through sh, and fish has no file to add to.
        let text = said(&one, &n, "/bin/sh", "~/.profile", None, true);
        assert!(text.contains("starts through sh and reads ~/.profile"), "{text}");
        assert!(text.contains("loaded from ~/.profile)"), "{text}");
        let unknown = Checked::Unknown("it didn't finish within 5s".into());
        let text = said(&unknown, &n, "/bin/zsh", "~/.zprofile", Some("~/.zshrc"), true);
        assert!(
            text.starts_with(
                "Couldn't check that the service, which starts through zsh and reads \
                 ~/.zprofile, sets JIRA_TOKEN, LINEAR_KEY (it didn't finish within 5s). Exported \
                 only in ~/.zshrc,"
            ),
            "{text}"
        );
        assert!(text.contains("they belong in ~/.zprofile."));
    }

    #[test]
    fn the_interactive_file_follows_zdotdir() {
        let zdotdir = Path::new("/home/tester/.config/zsh");
        assert_eq!(interactive_file("/bin/zsh", None).as_deref(), Some("~/.zshrc"));
        assert_eq!(
            interactive_file("/bin/zsh", Some(zdotdir)).as_deref(),
            Some("~/.config/zsh/.zshrc")
        );
        assert_eq!(interactive_file("/bin/bash", Some(zdotdir)).as_deref(), Some("~/.bashrc"));
        assert_eq!(interactive_file("/usr/bin/fish", None), None);
        let found = "x\ntaskman-zdotdir=/home/tester/zsh\n";
        assert_eq!(super::zdotdir(found), Some(PathBuf::from("/home/tester/zsh")));
        assert_eq!(super::zdotdir("taskman-zdotdir=\n"), None);
        assert_eq!(super::zdotdir("taskman-zdotdir=zsh\n"), None, "not a whole path");
    }
}
