//! What `service install` checks of the projects' tokens. The service starts taskman through the
//! user's login shell, which reads ~/.profile or ~/.zprofile and not ~/.bashrc or ~/.zshrc: an
//! `env:` variable exported only there is set in the shell installing the service and missing in
//! the service, where every ticket would show no tracker title. So install asks the login shell,
//! started as the service starts it with nothing of this shell's environment, which of them it
//! sets. Only whether each is set: no value is read, printed or kept.

use super::{User, service_shell};
use crate::cli::out;
use crate::store::{self, Config, Saved};
use std::process::Command;
use std::time::Duration;

/// How long the login shell gets: its startup files run, and one may hang.
const LIMIT: Duration = Duration::from_secs(5);

/// The line the check ends with: without it, the startup files ended the shell, or it hung.
const DONE: &str = "taskman-check-done";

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

/// The check the login shell runs: each name it doesn't set, a line each, then `DONE`. `names`
/// are variable names (`store::is_env_name`), which need no quoting.
fn script(names: &[String]) -> String {
    let mut s: String =
        names.iter().map(|n| format!("[ -n \"${{{n}:-}}\" ] || echo {n}\n")).collect();
    s.push_str(&format!("echo {DONE}\n"));
    s
}

/// The names among `names` the check's output `out` says aren't set, or None when it didn't run
/// to its end. Other lines, which startup files may print, are left out.
fn missing(out: &str, names: &[String]) -> Option<Vec<String>> {
    let lines: Vec<&str> = out.lines().map(|l| l.trim_end_matches('\r')).collect();
    if !lines.contains(&DONE) {
        return None;
    }
    Some(names.iter().filter(|n| lines.contains(&n.as_str())).cloned().collect())
}

/// What the check found.
#[derive(Debug, PartialEq)]
enum Checked {
    Missing(Vec<String>),
    /// It couldn't tell, and why.
    Unknown(String),
}

/// Runs the check in `shell`, the service's (`service_shell`), as the service starts it: a login
/// shell, with only the user's own variables, stdin from /dev/null and no terminal (`proc::run`).
fn check(shell: &str, user: &User, path: &str, names: &[String], limit: Duration) -> Checked {
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-c", &script(names)])
        .env_clear()
        .env("HOME", &user.home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", &user.shell)
        .env("PATH", path)
        .current_dir(&user.home);
    match crate::proc::run(&mut cmd, limit) {
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Checked::Unknown(format!("it didn't finish within {}s", limit.as_secs()))
        }
        Err(e) => Checked::Unknown(format!("it didn't start: {e}")),
        Ok(out) => match missing(&String::from_utf8_lossy(&out.stdout), names) {
            Some(names) => Checked::Missing(names),
            None => Checked::Unknown("its startup files ended it before the check".into()),
        },
    }
}

/// The interactive file `shell` reads, where a variable the service lacks was likely exported.
fn interactive_file(shell: &str) -> Option<&'static str> {
    match shell.rsplit('/').next() {
        Some("zsh") => Some("~/.zshrc"),
        Some("bash") => Some("~/.bashrc"),
        _ => None,
    }
}

/// What install says about `checked`: nothing when every variable is set. `shell` is the one the
/// service starts through, `file` the login file it reads (`store::login_file`), `interactive`
/// the user's own shell's interactive file, if it has one.
fn said(
    checked: &Checked,
    names: &[String],
    shell: &str,
    file: &str,
    interactive: Option<&str>,
) -> String {
    let shell = shell.rsplit('/').next().unwrap_or(shell);
    let guide = "A cmd: token, read from a password manager, avoids this: see Storing a token in \
                 taskman's guide.";
    match checked {
        Checked::Missing(missing) if missing.is_empty() => String::new(),
        Checked::Missing(missing) => {
            let also = interactive.map_or(String::new(), |i| format!(" and the top of {i}"));
            format!(
                "Token variables set in this shell but not in the service, which starts through \
                 {shell} and reads {file}: {}. Without them its tickets show no tracker title. \
                 Move their export lines to {file} (or to a file only you can read, chmod 600, \
                 loaded from {file}{also}), \
                 then quit taskman in the service ({} q) and run taskman attach. {guide}",
                missing.join(", "),
                crate::keys::prefix()
            )
        }
        Checked::Unknown(why) => format!(
            "Couldn't check that the service, which starts through {shell} and reads {file}, \
             sets {} ({why}). Exported only in \
             {}, they'd be missing there, and its tickets would show no tracker title: they \
             belong in {file}. {guide}",
            names.join(", "),
            interactive.unwrap_or("your shell's interactive file"),
        ),
    }
}

/// After install: warns of the projects' `env:` variables set in this shell that the service's
/// login shell doesn't set. Says nothing when there are none, or the state can't be read.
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
    let path = std::env::var("PATH").unwrap_or_default();
    let checked = check(&shell, &user, &path, &names, LIMIT);
    let zdotdir = std::env::var_os("ZDOTDIR").map(std::path::PathBuf::from);
    let file = store::login_file(&shell, &user.home, zdotdir.as_deref());
    let own = user.shell.to_string_lossy();
    let text = said(&checked, &names, &shell, &file, interactive_file(&own));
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
        // A startup file's banner, and a line that only has a name in it.
        let out = "Welcome!\nJIRA_TOKEN is great\nLINEAR_KEY\r\ntaskman-check-done\n";
        assert_eq!(missing(out, &n), Some(names(&["LINEAR_KEY"])));
        assert_eq!(missing("LINEAR_KEY\n", &n), None, "ended before the check did");
        assert_eq!(missing("", &n), None);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Whatever startup files print, only the names asked about count as missing, and only
        /// when the check got to its end.
        #[test]
        fn any_output_gives_only_names_asked_about(out in "(?s).{0,200}") {
            let n = names(&["A_TOKEN"]);
            if let Some(found) = missing(&out, &n) {
                prop_assert!(found.iter().all(|f| n.contains(f)));
                prop_assert!(out.lines().any(|l| l.trim_end_matches('\r') == DONE));
            }
        }
    }

    /// The check, run in a real sh against a scratch home: a variable its ~/.profile exports is
    /// set, one exported only in this process isn't, and a profile that ends the shell, prints or
    /// hangs leaves it unknown or reads past what it printed.
    #[test]
    fn the_login_shell_says_what_it_sets() {
        let home = std::env::temp_dir().join(format!("taskman-login-check-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let user = User { name: "tester".into(), shell: "/bin/sh".into(), home: home.clone() };
        let n = names(&["TASKMAN_TEST_IN_PROFILE", "TASKMAN_TEST_NOWHERE"]);
        let profile = home.join(".profile");
        let run = |text: &str| {
            std::fs::write(&profile, text).unwrap();
            check("/bin/sh", &user, "/usr/bin:/bin", &n, Duration::from_secs(1))
        };
        let wanted = Checked::Missing(names(&["TASKMAN_TEST_NOWHERE"]));
        assert_eq!(run("export TASKMAN_TEST_IN_PROFILE=x\n"), wanted);
        assert_eq!(run("echo hello\nexport TASKMAN_TEST_IN_PROFILE=x\n"), wanted);
        // sh -l reads ~/.profile with stdin from /dev/null: a prompt reads nothing.
        assert_eq!(run("read answer\nexport TASKMAN_TEST_IN_PROFILE=x\n"), wanted);
        assert!(matches!(run("exit 0\n"), Checked::Unknown(_)));
        let hangs = run("sleep 30\n");
        assert_eq!(hangs, Checked::Unknown("it didn't finish within 1s".into()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn says_what_to_move_and_where() {
        let n = names(&["JIRA_TOKEN", "LINEAR_KEY"]);
        let all_set = Checked::Missing(vec![]);
        assert_eq!(said(&all_set, &n, "/bin/bash", "~/.profile", Some("~/.bashrc")), "");
        let one = Checked::Missing(names(&["LINEAR_KEY"]));
        let text = said(&one, &n, "/bin/bash", "~/.profile", Some("~/.bashrc"));
        assert!(text.starts_with(
            "Token variables set in this shell but not in the service, which starts through bash \
             and reads ~/.profile: LINEAR_KEY. "
        ));
        assert!(text.contains("loaded from ~/.profile and the top of ~/.bashrc)"), "{text}");
        assert!(text.ends_with("see Storing a token in taskman's guide."));
        // fish's user: the service starts through sh, and fish has no file to add to.
        let text = said(&one, &n, "/bin/sh", "~/.profile", None);
        assert!(text.contains("starts through sh and reads ~/.profile"), "{text}");
        assert!(text.contains("loaded from ~/.profile)"), "{text}");
        let unknown = Checked::Unknown("it didn't finish within 5s".into());
        let text = said(&unknown, &n, "/bin/zsh", "~/.zprofile", Some("~/.zshrc"));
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
}
