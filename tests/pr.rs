//! The PR panel, against the binary in a pty with a gh that answers from the recorded fixtures: it
//! stays hidden while gh is logged out, and `ctrl+a r` after logging in brings it up with the
//! ticket's PR, until gh is logged out again, which is said. The repository's remote is on GitHub,
//! but nothing leaves the machine: gh is the stub, and git may use local repositories only.

mod common;

use common::{Tui, project, scratch_dir, script, sh, stub_tools, stubbed};
use std::path::Path;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(60);

/// A gh that's logged out until `dir/gh-logged-in` exists, then answers the PR lookup for ENG-52
/// from tests/fixtures/github. It notes each call in `dir/gh.calls`, and any it has no answer for
/// in `dir/gh.unexpected` too. While `dir/gh-hold` exists, `gh auth token` waits until the test
/// writes `dir/gh-release`, and touches `dir/gh-answered` as it answers.
fn stub_gh(dir: &Path) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github");
    let text = r#"#!/bin/sh
echo "$*" | head -1 >> 'DIR/gh.calls'
case "$*" in
  "auth token"*) if [ -e 'DIR/gh-hold' ]; then
      i=0; while [ ! -e 'DIR/gh-release' ] && [ $i -lt 1200 ]; do sleep 0.05; i=$((i+1)); done
      touch 'DIR/gh-answered'
    fi;;
esac
if [ ! -e 'DIR/gh-logged-in' ]; then
  case "$*" in
    "auth token"*) echo 'no oauth token found for github.com' >&2;;
    *) printf 'To get started with GitHub CLI, please run:  gh auth login\n' >&2;;
  esac
  exit 4
fi
case "$*" in
  "auth token"*) echo gho_mock_token;;
  "api graphql"*reviewThreads*) cat 'FIXTURES/pr-details.json';;
  "api graphql"*pullRequests\(headRefName*) cat 'FIXTURES/pr-branch.json';;
  "api graphql"*search\(*) cat 'FIXTURES/pr-search.json';;
  *) echo "$*" | head -1 >> 'DIR/gh.unexpected'; echo "gh stub: no answer for $*" >&2; exit 1;;
esac
"#;
    let text = text
        .replace("DIR", &dir.display().to_string())
        .replace("FIXTURES", &fixtures.display().to_string());
    script(&stub_tools(dir), "gh", &text);
}

#[test]
fn the_pr_panel_shows_once_gh_is_logged_in() {
    let dir = scratch_dir("pr");
    let repo = project(&dir, &["ENG-52"]);
    sh(&repo, "git init -q && git remote add origin https://github.com/acme/web.git");
    stub_gh(&dir);
    let mut cmd = stubbed(&dir);
    // Any git command that would reach the network fails instead.
    cmd.env("GIT_ALLOW_PROTOCOL", "file");
    let mut tui = Tui::start("the_pr_panel_shows_once_gh_is_logged_in", &dir, cmd, LIMIT);
    tui.wait_text("stub ready for ENG-52");

    // gh is checked in the background, and its answer saved: logged out, so no panel. Turning
    // the panel off and on again says why.
    tui.step("panel hidden while logged out");
    let tickets = dir.join("state/taskman/tickets.json");
    let saved = || std::fs::read_to_string(&tickets).unwrap_or_default();
    tui.wait_until("gh's answer saved", || saved().contains(r#""logged_out""#));
    tui.send(b"\x01g\x01g");
    tui.wait_text("No PR panel: gh isn't logged in; run gh auth login");
    assert!(!tui.text().contains("GitHub PR"), "a PR panel while logged out:\n{}", tui.text());

    tui.step("panel after logging in and ctrl+a r");
    std::fs::write(dir.join("gh-logged-in"), "").unwrap();
    tui.send(b"\x01r");
    tui.wait_text("GitHub PR #45 open");
    tui.wait_text("Sign in with a magic link");
    tui.wait_text("src/auth/link.rs:42");
    let calls = std::fs::read_to_string(dir.join("gh.calls")).unwrap();
    // The PR's details, with its threads, in one query in the repository its URL names.
    let details = "api graphql --hostname github.com -f owner=acme -f name=web -F number=45 ";
    assert!(calls.lines().any(|l| l.starts_with(details)), "{calls}");
    let unexpected = std::fs::read_to_string(dir.join("gh.unexpected")).unwrap_or_default();
    assert!(unexpected.is_empty(), "gh calls the stub has no answer for:\n{unexpected}");
    // The remote's host is an SSH alias, which gh doesn't resolve in `--hostname`.
    let mut lookups = calls.lines().filter(|l| l.starts_with("api "));
    assert!(lookups.all(|l| l.contains("--hostname github.com ")), "{calls}");

    tui.step("notice once logged out");
    std::fs::remove_file(dir.join("gh-logged-in")).unwrap();
    tui.send(b"\x01r");
    tui.wait_text("PRs are hidden: gh isn't logged in; run gh auth login, then ctrl+a r");
    tui.wait_until("the panel hidden", || saved().contains(r#""logged_out""#));

    tui.send(b"\x01q");
    tui.wait_text("Quit taskman?");
    tui.send(b"\r");
    assert!(tui.wait_exit().success());
}

/// A project on GitHub, with gh logged in and its `gh auth token` held (`stub_gh`), and a start
/// of taskman on it that lets gh go if the test runs past its limit. Returns the repo and the
/// start.
fn held_gh(dir: &Path) -> (std::path::PathBuf, impl Fn(&'static str) -> Tui) {
    let repo = project(dir, &["ENG-52"]);
    sh(&repo, "git init -q && git remote add origin https://github.com/acme/web.git");
    stub_gh(dir);
    std::fs::write(dir.join("gh-logged-in"), "").unwrap();
    std::fs::write(dir.join("gh-hold"), "").unwrap();
    let dir = dir.to_path_buf();
    let start = move |name| {
        let mut cmd = stubbed(&dir);
        cmd.env("GIT_ALLOW_PROTOCOL", "file");
        let release = dir.join("gh-release");
        Tui::start_with(name, &dir, cmd, LIMIT, move || _ = std::fs::write(&release, ""))
    };
    (repo, start)
}

/// The first frame doesn't wait for gh: a folder never checked draws without the PR panel until gh
/// answers, and the answer is saved for the next start.
#[test]
fn the_first_frame_does_not_wait_for_gh() {
    let dir = scratch_dir("pr-held");
    let (_, start) = held_gh(&dir);
    let calls = || std::fs::read_to_string(dir.join("gh.calls")).unwrap_or_default();
    let mut tui = start("the_first_frame_does_not_wait_for_gh");
    tui.step("sidebar while gh is held");
    tui.wait_text("stub ready for ENG-52");
    tui.wait_until("gh asked", || calls().contains("auth token"));
    assert!(!dir.join("gh-answered").exists(), "gh answered before the test let it");
    assert!(!tui.text().contains("GitHub PR"), "a PR panel before gh answered:\n{}", tui.text());

    tui.step("panel once gh answers");
    std::fs::write(dir.join("gh-release"), "").unwrap();
    tui.wait_text("GitHub PR #45 open");
    let tickets = dir.join("state/taskman/tickets.json");
    let saved = || std::fs::read_to_string(&tickets).unwrap_or_default();
    tui.wait_until("gh's answer saved", || saved().contains(r#""ready""#));
    assert_eq!(calls().matches("auth token").count(), 1, "{}", calls());
    tui.quit();
}

/// A folder whose last check was saved draws the PR panel in the first frame, while gh is asked
/// again.
#[test]
fn the_first_frame_draws_the_pr_panel_gh_last_allowed() {
    let dir = scratch_dir("pr-saved");
    let (repo, start) = held_gh(&dir);
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&tickets).unwrap()).unwrap();
    saved["ui"] = serde_json::json!({"github": {repo.display().to_string(): "ready"}});
    std::fs::write(&tickets, saved.to_string()).unwrap();
    let mut tui = start("the_first_frame_draws_the_pr_panel_gh_last_allowed");
    tui.step("panel from the saved answer while gh is held");
    tui.wait_text("GitHub PR #45 open");
    let calls = || std::fs::read_to_string(dir.join("gh.calls")).unwrap_or_default();
    tui.wait_until("gh asked", || calls().contains("auth token"));
    assert!(!dir.join("gh-answered").exists(), "gh answered before the test let it");
    std::fs::write(dir.join("gh-release"), "").unwrap();
    tui.wait_until("gh answered", || dir.join("gh-answered").exists());
    tui.quit();
}

/// A gh logged into two accounts on `host`, of which only `you-work` can see acme/web, and `you`
/// is the active one. It notes each call in `dir/gh.calls` with the token variables it got (their
/// names, never their values: `[none]` for none), and answers the PR lookup only with you-work's
/// token in `var`, with the recorded PRs moved to `host`.
fn stub_two_accounts(dir: &Path, host: &str, var: &str) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/github");
    let text = r#"#!/bin/sh
tok=
for v in GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN; do
  eval "[ -n \"\${$v}\" ]" && tok="$tok${tok:+ }$v"
done
echo "[${tok:-none}] $*" | head -1 >> 'DIR/gh.calls'
case "$*" in
  "auth token --hostname HOST --user you-work") echo gho_mock_work_token; exit 0;;
  "auth token --hostname HOST --user you") echo gho_mock_token; exit 0;;
  "auth token --hostname HOST --user "*) echo "no oauth token found for HOST account $6" >&2; exit 1;;
  "auth token"*) echo gho_mock_token; exit 0;;
esac
if [ "$VAR" != gho_mock_work_token ]; then
  echo 'GraphQL: Could not resolve to a Repository with the name acme/web.' >&2; exit 1
fi
case "$*" in
  "api graphql"*reviewThreads*) f=pr-details.json;;
  "api graphql"*pullRequests\(headRefName*) f=pr-branch.json;;
  "api graphql"*search\(*) f=pr-search.json;;
  *) echo "gh stub: no answer for $*" >&2; exit 1;;
esac
# The recorded PRs' URLs, on the host the stub stands in for.
sed 's#https://github.com/#https://HOST/#g' "FIXTURES/$f"
"#;
    let text = text
        .replace("DIR", &dir.display().to_string())
        .replace("FIXTURES", &fixtures.display().to_string())
        .replace("HOST", host)
        .replace("VAR", var);
    script(&stub_tools(dir), "gh", &text);
}

/// A project on GitHub whose own gh account is `login`, with gh logged into two (`stub_two_accounts`).
fn project_as(dir: &Path, login: &str) -> std::path::PathBuf {
    project_on(dir, login, "github.com", "GH_TOKEN")
}

/// `project_as`, its remote on `host`, where gh takes a token from `var`.
fn project_on(dir: &Path, login: &str, host: &str, var: &str) -> std::path::PathBuf {
    let repo = project(dir, &["ENG-52"]);
    sh(&repo, &format!("git init -q && git remote add origin https://{host}/acme/web.git"));
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&tickets).unwrap()).unwrap();
    saved["projects"][0]["github_account"] = login.into();
    std::fs::write(&tickets, saved.to_string()).unwrap();
    stub_two_accounts(dir, host, var);
    repo
}

/// A project that names its own gh account has its PR panel looked up as that account, with its
/// token from gh in the call's environment, whichever account gh has active; the token is never
/// saved or shown.
#[test]
fn the_pr_panel_uses_the_projects_own_gh_account() {
    let dir = scratch_dir("pr-account");
    project_as(&dir, "you-work");
    let mut cmd = stubbed(&dir);
    cmd.env("GIT_ALLOW_PROTOCOL", "file");
    let mut tui = Tui::start("the_pr_panel_uses_the_projects_own_gh_account", &dir, cmd, LIMIT);
    tui.wait_text("stub ready for ENG-52");
    tui.wait_text("GitHub PR #45 open");
    tui.wait_text("Sign in with a magic link");
    let calls = std::fs::read_to_string(dir.join("gh.calls")).unwrap();
    assert!(calls.contains("[none] auth token --hostname github.com --user you-work"), "{calls}");
    let lookups: Vec<&str> = calls.lines().filter(|l| l.contains("] api ")).collect();
    assert!(!lookups.is_empty(), "{calls}");
    assert!(lookups.iter().all(|l| l.starts_with("[GH_TOKEN] ")), "{calls}");
    assert!(!tui.text().contains("gho_mock"), "the token on screen:\n{}", tui.text());
    let state = dir.join("state/taskman/tickets.json");
    for file in [state, dir.join("config.json")] {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        assert!(!text.contains("gho_mock"), "the token in {}", file.display());
    }
    tui.quit();
}

/// On a GitHub Enterprise Server the account's token goes in as GH_ENTERPRISE_TOKEN, and gh sees
/// none of the user's own token variables, neither when asked for the token nor in the lookups.
#[test]
fn the_pr_panel_uses_the_projects_own_gh_account_on_an_enterprise_server() {
    let dir = scratch_dir("pr-account-enterprise");
    project_on(&dir, "you-work", "git.acme.test", "GH_ENTERPRISE_TOKEN");
    let mut cmd = stubbed(&dir);
    cmd.env("GIT_ALLOW_PROTOCOL", "file")
        .env("GITHUB_TOKEN", "gho_mock_user_token")
        .env("GH_ENTERPRISE_TOKEN", "gho_mock_user_token");
    let name = "the_pr_panel_uses_the_projects_own_gh_account_on_an_enterprise_server";
    let mut tui = Tui::start(name, &dir, cmd, LIMIT);
    tui.wait_text("stub ready for ENG-52");
    tui.wait_text("GitHub PR #45 open");
    let calls = std::fs::read_to_string(dir.join("gh.calls")).unwrap();
    assert!(
        calls.contains("[none] auth token --hostname git.acme.test --user you-work"),
        "{calls}"
    );
    let lookups: Vec<&str> = calls.lines().filter(|l| l.contains("] api ")).collect();
    assert!(!lookups.is_empty(), "{calls}");
    let enterprise = "[GH_ENTERPRISE_TOKEN] api graphql --hostname git.acme.test ";
    assert!(lookups.iter().all(|l| l.starts_with(enterprise)), "{calls}");
    tui.quit();
}

/// A project whose own gh account gh isn't logged into has no PR panel, and says which to fix.
#[test]
fn a_gh_account_gh_isnt_logged_into_says_so() {
    let dir = scratch_dir("pr-account-gone");
    project_as(&dir, "you-gone");
    let mut cmd = stubbed(&dir);
    cmd.env("GIT_ALLOW_PROTOCOL", "file");
    let mut tui = Tui::start("a_gh_account_gh_isnt_logged_into_says_so", &dir, cmd, LIMIT);
    tui.wait_text("stub ready for ENG-52");
    let tickets = dir.join("state/taskman/tickets.json");
    let saved = || std::fs::read_to_string(&tickets).unwrap_or_default();
    tui.wait_until("gh's answer saved", || saved().contains(r#""not_account""#));
    tui.send(b"\x01g\x01g");
    tui.wait_text("No PR panel: gh isn't logged in as the project's gh account");
    let calls = std::fs::read_to_string(dir.join("gh.calls")).unwrap();
    assert!(!calls.lines().any(|l| l.contains("] api ")), "{calls}");
    tui.quit();
}
