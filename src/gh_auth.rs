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

/// The variable gh reads a token for `host` from: `GH_TOKEN` for github.com and GitHub's own
/// tenancies (`*.ghe.com`), `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server. gh sends each
/// only to its own kind of host.
pub fn var_for(host: &str) -> &'static str {
    let host = host.to_lowercase();
    let github = host == "github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".ghe.com")
        || host == "github.localhost";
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

    /// Has `cmd` run gh as the account.
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env(self.var, &self.value);
    }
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
        || e.starts_with("gh isn't logged in as ")
        || e.starts_with("gh's login as ")
        || e.starts_with("gh didn't answer for ")
}

/// What a failed `gh auth token --user` means, in taskman's words. Never gh's stdout, which would
/// be a token.
fn token_error(err: &str, host: &str, login: &str) -> Failed {
    let lower = err.to_lowercase();
    let (login, host) = (crate::untrusted::line(login), crate::untrusted::line(host));
    let (why, message) = if lower.contains("unknown flag") || lower.contains("unknown shorthand") {
        (Why::TooOld, TOO_OLD.to_string())
    } else if lower.contains("expired") {
        let m = format!(
            "gh's login as {login} on {host} has expired: run gh auth login --hostname {host}"
        );
        (Why::LoggedOut, m)
    } else {
        let m =
            format!("gh isn't logged in as {login} on {host}: run gh auth login --hostname {host}");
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
    let both = String::from_utf8_lossy(&both);
    if both.to_lowercase().contains("unknown flag") {
        return Err(TOO_OLD.into());
    }
    Ok(from_lines(&both, host))
}

/// The accounts on `host` in `gh auth status --json hosts`; None when it isn't that JSON.
fn from_json(text: &str, host: &str) -> Option<Vec<Account>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let hosts = v.get("hosts")?.as_object()?;
    let mut out: Vec<Account> = Vec::new();
    for (h, entries) in hosts {
        if !h.eq_ignore_ascii_case(host) {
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
/// `✓ Logged in to HOST account NAME (SOURCE)`. Which one is active isn't read from them.
fn from_lines(text: &str, host: &str) -> Vec<Account> {
    let mut out: Vec<Account> = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("Logged in to ") else { continue };
        let Some((h, rest)) = rest.split_once(" account ") else { continue };
        let login = rest.split_whitespace().next().unwrap_or("");
        if h.trim().eq_ignore_ascii_case(host)
            && is_login(login)
            && !out.iter().any(|a| a.login == login)
        {
            out.push(Account { login: login.to_string(), active: false });
        }
    }
    out
}

/// A GitHub login as gh stores it: letters, digits and hyphens, and an underscore in an
/// enterprise's managed users (`name_acme`).
pub fn is_login(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn picks_the_variable_gh_reads_for_the_host() {
        assert_eq!(var_for("github.com"), "GH_TOKEN");
        assert_eq!(var_for("GitHub.com"), "GH_TOKEN");
        assert_eq!(var_for("api.github.com"), "GH_TOKEN");
        assert_eq!(var_for("acme.ghe.com"), "GH_TOKEN");
        assert_eq!(var_for("github.example.com"), "GH_ENTERPRISE_TOKEN");
        assert_eq!(var_for("git.acme.test"), "GH_ENTERPRISE_TOKEN");
    }

    #[test]
    fn a_token_shows_only_its_variable() {
        let t = Token::fake("github.com", "gho_secret");
        assert_eq!(format!("{t:?}"), "Token(GH_TOKEN)");
        let mut cmd = Command::new("gh");
        t.apply(&mut cmd);
        let env: Vec<_> = cmd.get_envs().collect();
        assert_eq!(
            env,
            [(std::ffi::OsStr::new("GH_TOKEN"), Some(std::ffi::OsStr::new("gho_secret")))]
        );
    }

    #[test]
    fn says_what_to_do_when_the_token_cant_be_read() {
        let err = "no oauth token found for github.com account you-work";
        let said = |err: &str, login: &str| token_error(err, "github.com", login).message;
        assert_eq!(token_error(err, "github.com", "you-work").why, Why::LoggedOut);
        assert_eq!(
            said(err, "you-work"),
            "gh isn't logged in as you-work on github.com: run gh auth login --hostname github.com"
        );
        let err = "the token for github.com has expired for account you-work; please run 'gh auth login' to re-authenticate";
        assert_eq!(
            said(err, "you-work"),
            "gh's login as you-work on github.com has expired: run gh auth login --hostname github.com"
        );
        let old = "unknown shorthand flag: 'u' in -u\n\nUsage:  gh auth token [flags]";
        assert_eq!(token_error(old, "github.com", "you").why, Why::TooOld);
        assert_eq!(said("unknown flag: --user", "you"), TOO_OLD);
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
        assert_eq!(
            from_json(text, "github.com").unwrap(),
            vec![
                Account { login: "you".into(), active: true },
                Account { login: "you-work".into(), active: false },
            ]
        );
        assert_eq!(from_json(r#"{"hosts":{}}"#, "github.com").unwrap(), vec![]);
        assert_eq!(from_json("github.com\n  ✓ Logged in", "github.com"), None);
    }

    #[test]
    fn reads_the_accounts_from_older_gh_lines() {
        let text = "github.com\n  ✓ Logged in to github.com account you (keyring)\n  - Active account: true\n  - Git operations protocol: https\n\n  ✓ Logged in to github.com account you-work (/home/tester/.config/gh/hosts.yml)\n  - Active account: false\ngit.acme.test\n  ✓ Logged in to git.acme.test account other (keyring)\n";
        let logins: Vec<String> =
            from_lines(text, "github.com").into_iter().map(|a| a.login).collect();
        assert_eq!(logins, ["you", "you-work"]);
        assert_eq!(from_lines(text, "git.acme.test")[0].login, "other");
        // A failed one isn't listed: the one line read is gh's "Logged in".
        assert!(
            from_lines("  X Failed to log in to github.com account you (keyring)", "github.com")
                .is_empty()
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn lines_give_only_logins_on_the_host(text in "\\PC{0,200}", login in "[a-z0-9][a-z0-9-]{0,20}") {
            for a in from_lines(&text, "github.com") {
                prop_assert!(is_login(&a.login));
            }
            let line = format!("{text}\n  ✓ Logged in to github.com account {login} (keyring)\n");
            prop_assert!(from_lines(&line, "github.com").iter().any(|a| a.login == login));
        }

        #[test]
        fn json_never_panics(text in "\\PC{0,200}") {
            let _ = from_json(&text, "github.com");
        }
    }
}
