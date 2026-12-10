//! gh's logins, for a project that names the GitHub account it uses (`Project::github_account`):
//! which accounts gh is logged into on a host, and the token of one of them, read from gh's own
//! storage when it's needed and never kept beyond what it's needed for. gh's active account is
//! global (`gh auth switch` changes it for every terminal), so a project that needs another one
//! runs gh with that account's token in `GH_TOKEN`, as gh's own documentation does it. taskman
//! never switches gh's account and never logs it in or out.

use crate::proc;
use std::process::Command;
use std::time::Duration;

/// Reading a token can wait on the keyring, which may ask to be unlocked: gh itself gives it 60
/// seconds.
const TOKEN_LIMIT: Duration = Duration::from_secs(60);
/// Listing checks each account with GitHub, one after another.
const LIST_LIMIT: Duration = Duration::from_secs(30);

/// The variables gh takes a token from, which override the account asked for: removed from every
/// call here, so what's listed and read is gh's own logins.
const TOKEN_VARS: [&str; 4] =
    ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// What the account picker says for no account of the project's own: gh's active one is used.
pub const ACTIVE: &str = "gh's active account";

/// What's said when gh is older than its multiple accounts (2.40, from December 2023).
pub const TOO_OLD: &str =
    "choosing a GitHub account needs gh 2.40 or newer; update gh from https://cli.github.com";

/// `host` as gh names it in its logins: `gh api --hostname` takes `ssh.github.com` (SSH over port
/// 443) for github.com, but `gh auth token` and `gh auth status` look a host up as given.
/// Lowercased, and as go-gh's `NormalizeHostname`: any `*.github.com` is github.com, any
/// `*.github.localhost` github.localhost, and `*.TENANT.ghe.com` TENANT.ghe.com.
pub fn normalize(host: &str) -> String {
    let host = host.to_lowercase();
    if host.ends_with(".github.com") {
        return "github.com".into();
    }
    if host.ends_with(".github.localhost") {
        return "github.localhost".into();
    }
    if let Some(rest) = host.strip_suffix(".ghe.com")
        && let Some((_, tenant)) = rest.rsplit_once('.')
    {
        return format!("{tenant}.ghe.com");
    }
    host
}

/// The variable gh reads a token for `host` from: `GH_TOKEN` for github.com and GitHub's own
/// tenancies (`*.ghe.com`), `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server. gh sends each
/// only to its own kind of host.
pub fn var_for(host: &str) -> &'static str {
    let host = normalize(host);
    let github = host == "github.com" || host.ends_with(".ghe.com") || host == "github.localhost";
    if github { "GH_TOKEN" } else { "GH_ENTERPRISE_TOKEN" }
}

/// An account's token for one host, in memory only: shown as neither its value nor in a `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    var: &'static str,
    value: String,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Token({})", self.var)
    }
}

impl Token {
    #[cfg(test)]
    pub fn fake(host: &str, value: &str) -> Self {
        Token { var: var_for(host), value: value.into() }
    }

    /// The variable and its value, for a session's environment.
    pub fn env(&self) -> (&'static str, std::ffi::OsString) {
        (self.var, (&self.value).into())
    }

    /// The variable gh reads for the same hosts after this one, which tools other than gh read.
    pub fn shadows(&self) -> &'static str {
        match self.var {
            "GH_ENTERPRISE_TOKEN" => "GITHUB_ENTERPRISE_TOKEN",
            _ => "GITHUB_TOKEN",
        }
    }

    /// Has `cmd` run gh as the account, and as no other: gh's other token variables, from the
    /// user's own environment, are taken out.
    pub fn apply(&self, cmd: &mut Command) {
        for v in TOKEN_VARS {
            cmd.env_remove(v);
        }
        cmd.env(self.var, &self.value);
    }
}

/// Why a saved gh account `login` isn't taken: it isn't a GitHub login (edited in by hand).
pub fn not_a_login(login: &str) -> String {
    let login = crate::untrusted::line(login);
    format!("{login} isn't a GitHub login: pick the project's gh account again in its settings")
}

/// The host a project's gh calls go to: its remote's, as the PR panel reads it, unless that's
/// another forge's (`github::other_forge`), else its GitHub Issues repository's, else github.com;
/// as gh names it in its logins (`normalize`). Runs git.
pub fn host_of(project: &crate::store::Project) -> String {
    let remote = crate::github::default_repo(&project.repo).map(|r| r.host);
    host_from(remote.as_deref(), project)
}

/// `host_of`, with the remote's host (`github::default_repo`) already read.
pub fn host_from(remote: Option<&str>, project: &crate::store::Project) -> String {
    let remote = remote.filter(|h| !crate::github::other_forge(h)).map(String::from);
    let tracker = || project.tracker.as_ref()?.github_repo().map(|r| r.host);
    normalize(&remote.or_else(tracker).unwrap_or_else(|| "github.com".into()))
}

/// gh, asked about its own logins: with no token from the environment to override them, and
/// where there's no repository for it to look at.
fn gh(args: &[&str]) -> Command {
    let mut cmd = Command::new("gh");
    cmd.args(args).current_dir("/").env("NO_COLOR", "1").env_remove("GH_HOST");
    for v in TOKEN_VARS {
        cmd.env_remove(v);
    }
    cmd
}

/// Why a token couldn't be read, and what to do about it (`message`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub why: Why,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// gh isn't installed.
    Missing,
    /// gh didn't answer in time: a locked keyring, say.
    TimedOut,
    /// gh is older than its multiple accounts.
    TooOld,
    /// gh has no login for the account on the host, or it expired.
    LoggedOut,
    /// gh couldn't be run.
    Other,
}

/// Reads `login`'s token on `host` from gh's storage. Blocks (on gh, and on a keyring that may
/// ask to be unlocked): never on the UI thread.
pub fn token(host: &str, login: &str) -> Result<Token, Failed> {
    // A safety net: unit tests never reach the gh logins of whoever runs them.
    if cfg!(test) {
        return Err(Failed { why: Why::Other, message: "unit tests don't run gh".into() });
    }
    // Saved by the picker, so only a hand-edited one fails, which gh would take for a flag.
    if !is_login(login) {
        return Err(Failed { why: Why::LoggedOut, message: not_a_login(login) });
    }
    let host = &normalize(host);
    let args = ["auth", "token", "--hostname", host, "--user", login];
    let out = proc::run(&mut gh(&args), TOKEN_LIMIT).map_err(|e| run_error(&e, host))?;
    // A warning about a token that expires may come first, on stderr: only stdout is the token.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value = stdout.lines().next().unwrap_or("").trim().to_string();
    if out.status.success() && !value.is_empty() {
        return Ok(Token { var: var_for(host), value });
    }
    Err(token_error(&String::from_utf8_lossy(&out.stderr), host, login))
}

/// Whether `e` is what reading an account's token failed with (`Failed::message`): gh ran no call
/// for the project then.
pub fn unread(e: &str) -> bool {
    e == TOO_OLD
        || e.starts_with("gh has no token for ")
        || e.starts_with("gh's login as ")
        || e.starts_with("gh didn't answer for ")
        || e.contains(" isn't a GitHub login: ")
}

/// What to run to log in as an account again, and what that does to gh's other projects.
fn log_in(host: &str) -> String {
    format!(
        "run gh auth login --hostname {host} (it becomes gh's active account; gh auth switch changes that back)"
    )
}

/// What a failed `gh auth token --user` means, in taskman's words. Never gh's stdout, which would
/// be a token.
fn token_error(err: &str, host: &str, login: &str) -> Failed {
    let lower = err.to_lowercase();
    let (login, host) = (crate::untrusted::line(login), crate::untrusted::line(host));
    // An unknown flag is --user, before gh 2.40; an unknown command is `auth token`, older still.
    let (why, message) = if lower.contains("unknown flag")
        || lower.contains("unknown shorthand")
        || lower.contains("unknown command")
    {
        (Why::TooOld, TOO_OLD.to_string())
    } else if lower.contains("expired") {
        (Why::LoggedOut, format!("gh's login as {login} on {host} has expired: {}", log_in(&host)))
    } else {
        // gh says the same when its keyring couldn't be read, which it doesn't tell apart.
        let m = format!(
            "gh has no token for {login} on {host} (not logged in, or its keyring couldn't be read): {}",
            log_in(&host)
        );
        (Why::LoggedOut, m)
    };
    Failed { why, message }
}

/// Why gh couldn't be run, or didn't answer.
fn run_error(e: &std::io::Error, host: &str) -> Failed {
    let (why, message) = match e.kind() {
        std::io::ErrorKind::NotFound => (Why::Missing, crate::github::Gh::Missing.why().into()),
        std::io::ErrorKind::TimedOut => (
            Why::TimedOut,
            format!(
                "gh didn't answer for {} in time (a locked keyring?); check gh auth status",
                crate::untrusted::line(host)
            ),
        ),
        _ => (Why::Other, format!("could not run gh: {e}")),
    };
    Failed { why, message }
}

/// An account gh is logged into on a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub login: String,
    /// gh's active account on the host.
    pub active: bool,
}

/// The accounts gh is logged into on `host`, as `gh auth status` lists them: as JSON from gh
/// 2.81, from its lines before that. Slow (gh checks each with GitHub) and blocking: never on the
/// UI thread.
pub fn accounts(host: &str) -> Result<Vec<Account>, String> {
    if cfg!(test) {
        return Err("unit tests don't run gh".into());
    }
    let host = &normalize(host);
    let args = ["auth", "status", "--json", "hosts", "--hostname", host];
    let json = proc::run(&mut gh(&args), LIST_LIMIT).map_err(|e| run_error(&e, host).message)?;
    let stdout = String::from_utf8_lossy(&json.stdout);
    if let Some(found) = from_json(&stdout, host) {
        return Ok(found);
    }
    let err = String::from_utf8_lossy(&json.stderr).to_lowercase();
    if !err.contains("unknown flag") {
        // gh 2.81 or newer, saying it isn't logged in on the host.
        return Ok(Vec::new());
    }
    // Older: its lines, on stdout or stderr depending on the version and whether one failed.
    let text = proc::run(&mut gh(&["auth", "status", "--hostname", host]), LIST_LIMIT)
        .map_err(|e| run_error(&e, host).message)?;
    let both = [text.stdout, text.stderr].concat();
    from_lines(&String::from_utf8_lossy(&both), host)
}

/// The accounts on `host` in `gh auth status --json hosts`; None when it isn't that JSON.
fn from_json(text: &str, host: &str) -> Option<Vec<Account>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let hosts = v.get("hosts")?.as_object()?;
    let mut out: Vec<Account> = Vec::new();
    for (h, entries) in hosts {
        if normalize(h) != normalize(host) {
            continue;
        }
        for e in entries.as_array().into_iter().flatten() {
            let Some(login) = e["login"].as_str().filter(|l| is_login(l)) else { continue };
            if !out.iter().any(|a| a.login == login) {
                let active = e["active"].as_bool().unwrap_or(false);
                out.push(Account { login: login.to_string(), active });
            }
        }
    }
    Some(out)
}

/// The accounts in the lines of gh 2.40 to 2.80's `gh auth status`, each
/// `✓ Logged in to HOST account NAME (SOURCE)`. Which one is active isn't read from them. gh older
/// than 2.40, which has one account a host, says `Logged in to HOST as NAME` instead: too old.
fn from_lines(text: &str, host: &str) -> Result<Vec<Account>, String> {
    let mut out: Vec<Account> = Vec::new();
    let mut old = false;
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("Logged in to ") else { continue };
        let Some((h, rest)) = rest.split_once(" account ") else {
            old |= rest
                .split_once(" as ")
                .is_some_and(|(h, _)| normalize(h.trim()) == normalize(host));
            continue;
        };
        let login = rest.split_whitespace().next().unwrap_or("");
        if normalize(h.trim()) == normalize(host)
            && is_login(login)
            && !out.iter().any(|a| a.login == login)
        {
            out.push(Account { login: login.to_string(), active: false });
        }
    }
    if out.is_empty() && old || text.to_lowercase().contains("unknown flag") {
        return Err(TOO_OLD.into());
    }
    Ok(out)
}

/// A GitHub login as gh stores it: letters, digits and hyphens, starting with a letter or digit,
/// and an underscore in an enterprise's managed users (`name_acme`).
pub fn is_login(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn names_the_host_as_gh_does() {
        assert_eq!(normalize("GitHub.com"), "github.com");
        // SSH over port 443, and gh's own API host.
        assert_eq!(normalize("ssh.github.com"), "github.com");
        assert_eq!(normalize("api.github.com"), "github.com");
        assert_eq!(normalize("api.acme.ghe.com"), "acme.ghe.com");
        assert_eq!(normalize("acme.ghe.com"), "acme.ghe.com");
        assert_eq!(normalize("ghe.com"), "ghe.com");
        assert_eq!(normalize("git.acme.test"), "git.acme.test");
        assert_eq!(normalize("github.com-work"), "github.com-work");
    }

    #[test]
    fn a_projects_host_is_its_github_remotes() {
        let project: crate::store::Project =
            serde_json::from_value(serde_json::json!({ "name": "acme", "repo": "/src/acme" }))
                .unwrap();
        assert_eq!(host_from(Some("git.acme.test"), &project), "git.acme.test");
        assert_eq!(host_from(Some("ssh.github.com"), &project), "github.com");
        // Another forge's remote has no gh logins: gh's default host is asked instead.
        assert_eq!(host_from(Some("gitlab.example.com"), &project), "github.com");
        assert_eq!(host_from(None, &project), "github.com");
    }

    #[test]
    fn picks_the_variable_gh_reads_for_the_host() {
        assert_eq!(var_for("github.com"), "GH_TOKEN");
        assert_eq!(var_for("GitHub.com"), "GH_TOKEN");
        assert_eq!(var_for("ssh.github.com"), "GH_TOKEN");
        assert_eq!(var_for("acme.ghe.com"), "GH_TOKEN");
        assert_eq!(var_for("github.example.com"), "GH_ENTERPRISE_TOKEN");
        assert_eq!(var_for("git.acme.test"), "GH_ENTERPRISE_TOKEN");
    }

    /// A token goes in as its host's variable, and gh's others from the user's environment come
    /// out: the account's is the only one gh sees.
    #[test]
    fn a_token_is_the_only_one_gh_sees_and_shows_only_its_variable() {
        let t = Token::fake("github.com", "gho_secret");
        assert_eq!(format!("{t:?}"), "Token(GH_TOKEN)");
        let env = |t: &Token| {
            let mut cmd = Command::new("gh");
            t.apply(&mut cmd);
            let env: Vec<(String, Option<String>)> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into(), v.map(|v| v.to_string_lossy().into())))
                .collect();
            env
        };
        let set = |env: &[(String, Option<String>)]| {
            let set: Vec<&str> =
                env.iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k.as_str()).collect();
            set.join(" ")
        };
        let gh = env(&t);
        assert_eq!(set(&gh), "GH_TOKEN");
        assert_eq!(t.env().0, "GH_TOKEN");
        assert_eq!(gh.iter().filter(|(_, v)| v.is_none()).count(), 3, "{gh:?}");
        let enterprise = env(&Token::fake("git.acme.test", "gho_secret"));
        assert_eq!(set(&enterprise), "GH_ENTERPRISE_TOKEN");
        // And gh asked about its logins sees none of them.
        let ask = gh_command_env(&["auth", "status"]);
        for v in TOKEN_VARS.iter().chain(&["GH_HOST"]) {
            assert!(ask.iter().any(|(k, val)| k == v && val.is_none()), "{v} not removed");
        }
    }

    fn gh_command_env(args: &[&str]) -> Vec<(String, Option<String>)> {
        gh(args)
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into(), v.map(|v| v.to_string_lossy().into())))
            .collect()
    }

    #[test]
    fn says_what_to_do_when_the_token_cant_be_read() {
        let err = "no oauth token found for github.com account you-work";
        let said = |err: &str, login: &str| token_error(err, "github.com", login).message;
        assert_eq!(token_error(err, "github.com", "you-work").why, Why::LoggedOut);
        let back = "(it becomes gh's active account; gh auth switch changes that back)";
        assert_eq!(
            said(err, "you-work"),
            format!(
                "gh has no token for you-work on github.com (not logged in, or its keyring couldn't be read): run gh auth login --hostname github.com {back}"
            )
        );
        let err = "the token for github.com has expired for account you-work; please run 'gh auth login' to re-authenticate";
        assert_eq!(
            said(err, "you-work"),
            format!(
                "gh's login as you-work on github.com has expired: run gh auth login --hostname github.com {back}"
            )
        );
        let old = "unknown shorthand flag: 'u' in -u\n\nUsage:  gh auth token [flags]";
        assert_eq!(token_error(old, "github.com", "you").why, Why::TooOld);
        assert_eq!(said("unknown flag: --user", "you"), TOO_OLD);
        assert_eq!(said("unknown command \"token\" for \"gh auth\"", "you"), TOO_OLD);
        for e in ["", "no oauth token", "expired", "unknown flag"] {
            assert!(unread(&said(e, "you")), "{e}");
        }
        assert!(!unread("HTTP 401: Bad credentials"));
    }

    #[test]
    fn reads_the_accounts_from_gh_json() {
        let text = r#"{"hosts":{"github.com":[
            {"state":"success","active":true,"host":"github.com","login":"you","tokenSource":"keyring","scopes":"repo","gitProtocol":"https"},
            {"state":"error","error":"bad","active":false,"host":"github.com","login":"you-work","tokenSource":"keyring"}
        ],"git.acme.test":[{"state":"success","active":true,"host":"git.acme.test","login":"other"}]}}"#;
        let both = vec![
            Account { login: "you".into(), active: true },
            Account { login: "you-work".into(), active: false },
        ];
        assert_eq!(from_json(text, "github.com").unwrap(), both);
        assert_eq!(from_json(text, "ssh.github.com").unwrap(), both);
        assert_eq!(from_json(r#"{"hosts":{}}"#, "github.com").unwrap(), vec![]);
        assert_eq!(from_json("github.com\n  ✓ Logged in", "github.com"), None);
    }

    #[test]
    fn reads_the_accounts_from_older_gh_lines() {
        let text = "github.com\n  ✓ Logged in to github.com account you (keyring)\n  - Active account: true\n  - Git operations protocol: https\n\n  ✓ Logged in to github.com account you-work (/home/tester/.config/gh/hosts.yml)\n  - Active account: false\ngit.acme.test\n  ✓ Logged in to git.acme.test account other (keyring)\n";
        let logins = |text: &str, host: &str| -> Result<Vec<String>, String> {
            Ok(from_lines(text, host)?.into_iter().map(|a| a.login).collect())
        };
        assert_eq!(logins(text, "github.com").unwrap(), ["you", "you-work"]);
        assert_eq!(logins(text, "git.acme.test").unwrap(), ["other"]);
        // A failed one isn't listed: the one line read is gh's "Logged in".
        let failed = "  X Failed to log in to github.com account you (keyring)";
        assert_eq!(logins(failed, "github.com").unwrap(), Vec::<String>::new());
        // gh before 2.40: one account a host, said another way.
        let old =
            "github.com\n  ✓ Logged in to github.com as you (/home/tester/.config/gh/hosts.yml)\n";
        assert_eq!(from_lines(old, "github.com"), Err(TOO_OLD.to_string()));
        assert_eq!(logins(old, "git.acme.test").unwrap(), Vec::<String>::new());
        assert_eq!(from_lines("unknown flag: --hostname", "github.com"), Err(TOO_OLD.into()));
    }

    #[test]
    fn a_login_is_what_github_allows() {
        for ok in ["you", "you-work", "dana_acme", "A1"] {
            assert!(is_login(ok), "{ok}");
        }
        for bad in ["", "--hostname", "you work", "you/work", "yóu"] {
            assert!(!is_login(bad), "{bad}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn lines_give_only_logins_on_the_host(
            text in "\\PC{0,200}",
            login in "[a-z0-9][a-z0-9-]{0,20}",
        ) {
            for a in from_lines(&text, "github.com").unwrap_or_default() {
                prop_assert!(is_login(&a.login));
            }
            let line = format!("{text}\n  ✓ Logged in to github.com account {login} (keyring)\n");
            let found = from_lines(&line, "github.com");
            prop_assert!(found.is_err() || found.unwrap().iter().any(|a| a.login == login));
        }

        #[test]
        fn json_never_panics(text in "\\PC{0,200}") {
            let _ = from_json(&text, "github.com");
        }

        /// Well-formed listings, with logins of any text: only GitHub logins come out, each once,
        /// and only the host's.
        #[test]
        fn json_gives_each_login_on_the_host_once(
            entries in proptest::collection::vec(
                ("\\PC{0,12}|[a-z][a-z0-9-]{0,8}", any::<bool>()),
                0..6,
            ),
            other in "[a-z]{1,8}",
        ) {
            let list: Vec<serde_json::Value> = entries
                .iter()
                .map(|(l, a)| serde_json::json!({"state": "success", "active": a, "login": l}))
                .collect();
            let v = serde_json::json!({"hosts": {
                "github.com": list,
                "git.acme.test": [{"state": "success", "active": true, "login": other}],
            }});
            let found = from_json(&v.to_string(), "github.com").unwrap();
            for a in &found {
                prop_assert!(is_login(&a.login));
                prop_assert!(entries.iter().any(|(l, _)| *l == a.login));
                prop_assert_eq!(found.iter().filter(|b| b.login == a.login).count(), 1);
            }
            let wanted = entries.iter().filter(|(l, _)| is_login(l)).count();
            prop_assert!(found.len() <= wanted);
            prop_assert_eq!(found.is_empty(), wanted == 0);
        }
    }
}
