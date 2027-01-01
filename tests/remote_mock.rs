//! `taskman remote` through the real binary, against a mock of the service's API served from its
//! contract. The mock isn't part of this repository, so these tests are ignored unless asked for:
//! start the mock, then run
//! `TASKMAN_REMOTE_MOCK=http://127.0.0.1:4010 cargo test --test remote_mock -- --ignored`. Asked
//! for without the variable, they fail rather than pass having run nothing. The unit tests in
//! `src/remote/` cover the same commands against `replay`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;

/// The mock's address.
fn mock() -> String {
    std::env::var("TASKMAN_REMOTE_MOCK")
        .ok()
        .filter(|u| !u.is_empty())
        .expect("set TASKMAN_REMOTE_MOCK to the mock's address (http://127.0.0.1:4010)")
}

/// A scratch folder whose config.json points `taskman remote` at `url`, with a stub ssh-keygen.
fn setup(name: &str, url: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    std::fs::write(dir.join("config.json"), serde_json::json!({ "remote_url": url }).to_string())
        .unwrap();
    let keygen = common::stub_tools(&dir).join("ssh-keygen");
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-keygen-stub.sh");
    std::fs::copy(fixture, &keygen).unwrap();
    std::fs::set_permissions(&keygen, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// A login as `taskman remote login` leaves one where there's no keychain: the note, and the
/// tokens in a file only the user can read, with an hour left. The mock takes any token.
fn logged_in(dir: &Path) {
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let note = serde_json::json!({"tokens": "file", "service": mock()});
    std::fs::write(remote.join("login.json"), note.to_string()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({
        "access_token": "secret_a",
        "refresh_token": "secret_r",
        "expires_at": now.as_secs() + 3600,
        "service": mock(),
    });
    let file = remote.join("remote");
    std::fs::write(&file, tokens.to_string()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn remote(dir: &Path, args: &[&str]) -> Output {
    common::taskman(dir).arg("remote").args(args).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The contract's example login link is on the example service's host, not the mock's address,
/// as a real service's never is: login asks for the code, then refuses to print the link, and
/// keeps no login: only the key, made first, which the next login uses.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn login_refuses_a_link_off_the_services_own_address() {
    let url = mock();
    let dir = setup("remote-mock-login", &url);
    let out = remote(&dir, &["login", "--name", "test laptop"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("login link that isn't on its own address"), "{stderr}");
    assert!(!stderr.contains("open this link"), "{stderr}");
    assert!(!dir.join("remote/login.json").exists());
    assert!(dir.join("remote/id_ed25519.pub").exists());
}

/// `status` reads all four of the service's answers into its report, `--json` passes them on as
/// they came, and the bare command says what to run next.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn status_reports_what_the_service_answers() {
    let url = mock();
    let dir = setup("remote-mock-status", &url);
    logged_in(&dir);
    let out = remote(&dir, &["status"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{stdout}{stderr}");
    for label in ["Account", "Box", "State", "Logins"] {
        assert!(stdout.lines().any(|l| l.starts_with(label)), "{label}:\n{stdout}");
    }
    // The month's use, or the plan.
    let month = stdout.lines().any(|l| l.starts_with("This month") || l.starts_with("Plan"));
    assert!(month, "{stdout}");
    assert!(!stdout.contains("secret_"), "{stdout}");

    let out = remote(&dir, &["status", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json.is_object(), "{json}");

    // The contract's example box is stopped.
    let out = remote(&dir, &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", text(&out.stderr));
    assert!(stdout.starts_with("Your box is stopped"), "{stdout}");
    assert!(stdout.ends_with("Next: `taskman remote up` starts it and attaches.\n"), "{stdout}");
}

/// `attach` never starts a box: the contract's example is stopped, so it says what to run, exits
/// 4, and never runs ssh, which here is a stub that would note it ran.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn attach_never_starts_the_box() {
    let url = mock();
    let dir = setup("remote-mock-attach", &url);
    logged_in(&dir);
    let tools = common::stub_tools(&dir);
    let ran = tools.join("ssh-ran");
    let ssh = tools.join("ssh");
    std::fs::write(&ssh, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = remote(&dir, &["attach"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    assert!(stderr.contains("`taskman remote up` starts it"), "{stderr}");
    assert!(!ran.exists());
}

/// Nor does `run`, which tells a script so by the same code.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn run_never_starts_the_box() {
    let url = mock();
    let dir = setup("remote-mock-run", &url);
    logged_in(&dir);
    let out = remote(&dir, &["run", "--", "status"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    assert!(stderr.contains("run never starts it"), "{stderr}");
    assert!(out.stdout.is_empty());
}

/// `stop` on the contract's example box, which is stopped, says so and asks nothing more.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn stop_says_a_stopped_box_is_stopped() {
    let url = mock();
    let dir = setup("remote-mock-stop", &url);
    logged_in(&dir);
    let out = remote(&dir, &["stop"]);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(stderr, "Your box is stopped already.\n");
}

/// The contract's example link to confirm a delete at is on the example service's host: `delete`
/// refuses to print it, and what this PC keeps stays.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn delete_refuses_a_link_off_the_services_own_address() {
    let url = mock();
    let dir = setup("remote-mock-delete", &url);
    logged_in(&dir);
    let out = remote(&dir, &["delete"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("can still be confirmed"), "{stderr}");
    assert!(!stderr.contains("://"), "{stderr}");
    assert!(dir.join("remote/remote").exists());
}

/// `up --no-attach` starts the mock's stopped box, which the mock answers as running already.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn up_starts_the_box_without_attaching() {
    let url = mock();
    let dir = setup("remote-mock-up", &url);
    logged_in(&dir);
    let out = remote(&dir, &["up", "--no-attach", "--no-input"]);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.ends_with("Your box is running: `taskman remote attach` takes you into it.\n"));
}

/// `logout` revokes the login on the service, then deletes it here.
#[test]
#[ignore = "needs the API's mock: set TASKMAN_REMOTE_MOCK"]
fn logout_tells_the_service() {
    let url = mock();
    let dir = setup("remote-mock-logout", &url);
    logged_in(&dir);
    let out = remote(&dir, &["logout"]);
    let stderr = text(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("the service is told"), "{stderr}");
    assert!(!dir.join("remote/login.json").exists() && !dir.join("remote/remote").exists());
}
