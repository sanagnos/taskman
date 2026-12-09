//! What `service install` checks of the projects' tokens. The service starts taskman through the
//! user's login shell, which reads ~/.profile or ~/.zprofile and not ~/.bashrc or ~/.zshrc: an
//! `env:` variable exported only there is set in the shell installing the service and missing in
//! the service, where every ticket would show no tracker title. So install runs the login shell
//! much as the service starts it, with nothing of this shell's environment but the user's own
//! variables and the manager's PATH, and asks whether each variable is set. It can't tell what
//! won't work at boot: a variable the login file fills from a password manager or the keyring is
//! set now, while they're unlocked. Of what the shell prints, only the check's own lines are read;
//! what it writes to errors goes nowhere.

use super::{User, service_shell};
use crate::cli::out;
use crate::store::{self, Config, Saved};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How long the login shell gets: its startup files run, and one may hang.
const LIMIT: Duration = Duration::from_secs(5);

/// The line the check ends with: without it, the startup files ended the shell, or it hung.
const DONE: &str = "taskman-check-done";

/// How the check's line with the login shell's `ZDOTDIR` starts: zsh reads its login file there,
/// and a ~/.zshenv may set it without exporting it, so only the shell itself knows.
const ZDOTDIR: &str = "taskman-zdotdir=";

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

/// The check the login shell runs: each name it doesn't set, a line each, its `ZDOTDIR`, then
/// `DONE`. `names` are variable names (`store::is_env_name`), which need no quoting.
fn script(names: &[String]) -> String {
    let mut s: String =
        names.iter().map(|n| format!("[ -n \"${{{n}:-}}\" ] || echo {n}\n")).collect();
    s.push_str(&format!("printf '%s\\n' \"{ZDOTDIR}${{ZDOTDIR:-}}\"\necho {DONE}\n"));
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

/// Runs the check in `shell`, the service's (`service_shell`), as the service starts it: a login
/// shell with only the user's own variables and `path`, the manager's (`Manager::login_path`),
/// stdin from /dev/null and no terminal (`proc::run`). Its errors, which a startup file's `set -x`
/// fills with values, go to /dev/null. With what it found, the login shell's `ZDOTDIR`, if any.
fn check(
    shell: &str,
    user: &User,
    path: &str,
    names: &[String],
    limit: Duration,
) -> (Checked, Option<PathBuf>) {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "exec \"$@\" 2>/dev/null", "sh", shell, "-l", "-c", &script(names)])
        // Without XDG_RUNTIME_DIR and the bus's address on purpose, though the service has them: a
        // profile's secret-tool would reach the keyring unlocked now, which is locked at boot.
        .env_clear()
        .env("HOME", &user.home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", &user.shell)
        .env("PATH", path)
        .current_dir(&user.home);
    let checked = match crate::proc::run(&mut cmd, limit) {
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Checked::Unknown(format!(
            "it didn't finish within {}s, or a program its startup files started kept running",
            limit.as_secs()
        )),
        Err(e) => Checked::Unknown(format!("it didn't start: {e}")),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stdout);
            match missing(&said, names) {
                Some(names) => return (Checked::Missing(names), zdotdir(&said)),
                None => Checked::Unknown(
                    "its startup files ended it before the check, which would end the \
                     service's start the same way: see taskman service status"
                        .into(),
                ),
            }
        }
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
/// the user's own shell's interactive file, if it has one, `elsewhere` another place the service
/// reads variables from, which the check doesn't see (systemd's environment.d).
fn said(
    checked: &Checked,
    names: &[String],
    shell: &str,
    file: &str,
    interactive: Option<&str>,
    elsewhere: Option<&str>,
) -> String {
    let shell = shell.rsplit('/').next().unwrap_or(shell);
    let guide = "A cmd: token that needs nobody logged in avoids this, such as the file the \
                 account form keeps a token in: see Storing a token in taskman's guide.";
    match checked {
        Checked::Missing(missing) if missing.is_empty() => String::new(),
        Checked::Missing(missing) => {
            let also = interactive.map_or(String::new(), |i| format!(" and the top of {i}"));
            let elsewhere = elsewhere.map_or(String::new(), |e| {
                format!(" Set in {e} instead, which this check doesn't see, they reach it too.")
            });
            format!(
                "Token variables set in this shell but not by the service's login shell, which \
                 is {shell} and reads {file}: {}. Without them the service's tickets show no \
                 tracker title. Add their export lines to {file} too (or put them in a file only \
                 you can read, chmod 600, loaded from {file}{also}), then quit taskman in the \
                 service ({} q) and run taskman attach.{elsewhere} {guide}",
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
    let shell = service_shell();
    let path = super::manager().login_path();
    let (checked, found) = check(&shell, &user, path, &names, LIMIT);
    // The service's zsh's own, when the check got to its end; this shell's otherwise.
    let zdotdir = match checked {
        Checked::Missing(_) => found,
        Checked::Unknown(_) => std::env::var_os("ZDOTDIR").map(PathBuf::from),
    };
    let file = store::login_file(&shell, &user.home, zdotdir.as_deref());
    let interactive = interactive_file(&user.shell.to_string_lossy(), zdotdir.as_deref());
    let elsewhere = cfg!(target_os = "linux").then_some("~/.config/environment.d");
    let text = said(&checked, &names, &shell, &file, interactive.as_deref(), elsewhere);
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

    /// The check, run in a real sh against a scratch home: a variable its ~/.profile exports is
    /// set, one exported only in this process isn't, whatever the profile prints or asks; one that
    /// ends the shell, hangs or leaves a program running leaves it unknown.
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
        // Unknown whether the profile runs in the second or not: the tests stay quick and sure.
        let short = Duration::from_secs(1);
        let late =
            "it didn't finish within 1s, or a program its startup files started kept running";
        assert_eq!(run("sleep 30\n", short), Checked::Unknown(late.into()));
        assert_eq!(run(&format!("sleep 30 &\n{set}"), short), Checked::Unknown(late.into()));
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
        assert_eq!(said(&all_set, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), None), "");
        let one = Checked::Missing(names(&["LINEAR_KEY"]));
        let text = said(&one, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), None);
        assert!(text.starts_with(
            "Token variables set in this shell but not by the service's login shell, which is \
             bash and reads ~/.profile: LINEAR_KEY. "
        ));
        assert!(text.contains("Add their export lines to ~/.profile too"), "{text}");
        assert!(text.contains("loaded from ~/.profile and the top of ~/.bashrc)"), "{text}");
        assert!(text.ends_with("see Storing a token in taskman's guide."));
        // systemd: environment.d is a place the check doesn't see.
        let linux = Some("~/.config/environment.d");
        let text = said(&one, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"), linux);
        assert!(
            text.contains(
                "run taskman attach. Set in ~/.config/environment.d instead, which this check \
                 doesn't see, they reach it too. A cmd: token"
            ),
            "{text}"
        );
        // fish's user: the service starts through sh, and fish has no file to add to.
        let text = said(&one, &n, "/bin/sh", "~/.profile", None, None);
        assert!(text.contains("which is sh and reads ~/.profile"), "{text}");
        assert!(text.contains("loaded from ~/.profile)"), "{text}");
        let unknown = Checked::Unknown("it didn't finish within 5s".into());
        let text = said(&unknown, &n, "/bin/zsh", "~/.zprofile", Some("~/.zshrc"), None);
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
