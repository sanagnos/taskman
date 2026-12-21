//! `taskman remote login` with no `remote_url` set, through the real binary and a stand-in for the
//! service on 127.0.0.1: it asks for the address in a terminal, or takes `--url`, and saves it once
//! the login has succeeded. No test takes the address it offers a PC with no login: that's a real
//! service's.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const DEVICE: &str = "POST /v1/auth/device";
const TOKEN: &str = "POST /v1/auth/token";
const ASKED: &str = "Service address [";

/// A service that approves each login at once, or refuses it: its address, and each request.
fn service(approves: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let (noted, own) = (got.clone(), url.clone());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(line) = request(&stream) else { continue };
            // The same service with its API under a path.
            let line =
                line.split(' ').take(2).collect::<Vec<_>>().join(" ").replace(" /api/", " /");
            let (status, body) = match line.as_str() {
                DEVICE => (
                    "200 OK",
                    serde_json::json!({"device_code": "secret_d", "user_code": "ABCD-EFGH",
                        "verification_uri": format!("{own}/login"), "expires_in": 600,
                        "interval": 1}),
                ),
                TOKEN if approves => (
                    "200 OK",
                    serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
                        "expires_in": 3600, "refresh_token": "secret_r"}),
                ),
                _ => ("400 Bad Request", serde_json::json!({"error": "access_denied"})),
            };
            noted.lock().unwrap().push(line);
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, got)
}

/// A request's first line, the rest read and dropped.
fn request(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some(n) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
    }
    reader.read_exact(&mut vec![0; length]).ok()?;
    Some(first)
}

/// A scratch folder with no config.json and a stub ssh-keygen.
fn setup(name: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    let keygen = common::stub_tools(&dir).join("ssh-keygen");
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-keygen-stub.sh");
    std::fs::copy(fixture, &keygen).unwrap();
    std::fs::set_permissions(&keygen, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// `taskman remote ARGS` as a person runs it, whatever runs the tests.
fn remote(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = common::taskman(dir);
    for (k, _) in std::env::vars_os() {
        if k.to_str()
            .is_some_and(|k| ["CLAUDE", "CODEX", "AI_AGENT"].iter().any(|p| k.starts_with(p)))
        {
            cmd.env_remove(k);
        }
    }
    cmd.arg("remote").args(args);
    cmd
}

/// Runs `cmd` with no terminal: its exit code and stderr.
fn piped(mut cmd: Command) -> (Option<i32>, String) {
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Runs `login` in a terminal, giving each of `typed` when it asks: its exit code and what it
/// showed.
fn in_a_terminal(dir: &Path, typed: &[&str]) -> (Option<i32>, String) {
    let (mut taskman, mut master) = common::spawn_in_pty(remote(dir, &["login"]));
    let mut out = Vec::new();
    let mut given = 0;
    let ended = common::wait_until(|| {
        common::read_pty(&mut master, &mut out);
        let asked = String::from_utf8_lossy(&out).matches(ASKED).count();
        if asked > given && given < typed.len() {
            master.write_all(typed[given].as_bytes()).unwrap();
            given += 1;
        }
        taskman.try_wait().unwrap().is_some()
    });
    common::read_pty(&mut master, &mut out);
    let shown = String::from_utf8_lossy(&out).into_owned();
    if !ended {
        let _ = taskman.kill();
    }
    let status = taskman.wait().unwrap();
    assert!(ended && given == typed.len(), "answered {given}, ended {ended}:\n{shown}");
    (status.code(), shown)
}

fn config(dir: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap()
}

#[test]
fn asks_for_the_address_and_saves_it_once_logged_in() {
    let (url, got) = service(true);
    let asked = || std::mem::take(&mut *got.lock().unwrap());
    let dir = setup("remote-login-asks");
    let file = dir.join("config.json");
    let before = r#"{"sleep_after": null, "colour": "teal"}"#;
    std::fs::write(&file, before).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();

    // Getting out: ctrl+c, ctrl+d, and ctrl+d after an address with no Enter.
    let half = format!("{url}\x04\x04");
    for (typed, code) in [("\x03", None), ("\x04", Some(1)), (&half, Some(1))] {
        let (ended, shown) = in_a_terminal(&dir, &[typed]);
        assert_eq!(ended, code, "{shown}");
        assert!(shown.contains("Nothing has been contacted yet."), "{shown}");
        assert!(!dir.join("remote").exists(), "{shown}");
    }
    assert!(asked().is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    let typed = format!(" {url}/ \n");
    let (code, shown) = in_a_terminal(&dir, &["http://api.example.com\n", &typed]);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("the address must be an https:// address"), "{shown}");
    assert!(shown.contains("is saved as remote_url"), "{shown}");
    assert_eq!(asked(), [DEVICE, TOKEN]);
    let saved = config(&dir);
    assert_eq!(saved["remote_url"], format!("{url}/"));
    assert_eq!(
        (&saved["sleep_after"], &saved["colour"]),
        (&serde_json::json!(null), &"teal".into())
    );
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);

    let note = std::fs::read_to_string(dir.join("remote/login.json")).unwrap();
    assert!(!note.contains("\"url\""), "noted once: {note}");

    // Set now, so it's not asked again, and another address changes nothing.
    let kept = std::fs::read(&file).unwrap();
    let (code, stderr) = piped(remote(&dir, &["login"]));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("logged in already") && !stderr.contains(ASKED), "{stderr}");
    let (code, stderr) = piped(remote(&dir, &["login", "--url", "https://api.example.com"]));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("nothing was changed"), "{stderr}");
    assert_eq!(std::fs::read(&file).unwrap(), kept);
    assert!(asked().is_empty());
}

#[test]
fn a_login_that_fails_saves_no_address() {
    let (url, _) = service(false);
    let dir = setup("remote-login-refused");
    let (code, stderr) = piped(remote(&dir, &["login", "--url", &url]));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("the login was refused in the browser"), "{stderr}");
    assert!(stderr.contains(&format!("The address {url} wasn't saved")), "{stderr}");
    assert!(!dir.join("config.json").exists());
}

#[test]
fn without_a_terminal_it_names_the_flag() {
    let (url, got) = service(true);
    let dir = setup("remote-login-piped");
    let (code, stderr) = piped(remote(&dir, &["login"]));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("taskman remote login --url "), "{stderr}");
    let (code, stderr) = piped(remote(&dir, &["login", "--url", "api.example.com"]));
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("--url must be an https:// address"), "{stderr}");
    // An agent can't choose the service.
    let mut agent = remote(&dir, &["login", "--url", &url]);
    agent.env("CLAUDECODE", "1");
    let (code, stderr) = piped(agent);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("in your own terminal"), "{stderr}");
    // The other commands say what to do, and ask nothing.
    for args in [&["status", "--json"][..], &["up"], &["attach"], &[]] {
        let (code, stderr) = piped(remote(&dir, args));
        assert_eq!(code, Some(1), "{stderr}");
        assert!(stderr.contains("no service is set: run `taskman remote login`"), "{stderr}");
    }
    assert!(got.lock().unwrap().is_empty());
    assert!(!dir.join("config.json").exists() && !dir.join("remote").exists());
}

/// The login is kept when its address can't be saved, and the next one saves it without another.
#[test]
fn an_address_that_cant_be_saved_is_saved_by_the_next_login() {
    let (url, got) = service(true);
    let asked = || std::mem::take(&mut *got.lock().unwrap());
    let dir = setup("remote-login-unsaved");
    let (kept, link) = (dir.join("dotfiles"), dir.join("config.json"));
    std::fs::create_dir(&kept).unwrap();
    std::fs::write(kept.join("config.json"), "{}").unwrap();
    std::os::unix::fs::symlink(kept.join("config.json"), &link).unwrap();
    let mode = |m| std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(m)).unwrap();

    let whole = format!("{url}/api");
    mode(0o500);
    let (code, stderr) = piped(remote(&dir, &["login", "--url", &whole]));
    mode(0o700);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("this PC is logged in, but"), "{stderr}");
    assert!(stderr.contains(&format!("`taskman remote login --url {whole}`")), "{stderr}");
    assert_eq!(asked(), [DEVICE, TOKEN]);
    assert_eq!(config(&dir), serde_json::json!({}));

    // A login to another service isn't taken for it, nor is it offered as anything but itself.
    let (code, stderr) = piped(remote(&dir, &["login", "--url", "https://api.example.com"]));
    assert_eq!(code, Some(3), "{stderr}");
    assert!(stderr.contains(&format!("this PC is logged in to {url}")), "{stderr}");
    let (code, shown) = in_a_terminal(&dir, &["\n"]);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains(&format!("{ASKED}{whole}]: ")), "{shown}");
    assert!(!shown.contains("contacted"), "{shown}");
    assert!(asked().is_empty());
    assert_eq!(config(&dir)["remote_url"], whole);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
}
