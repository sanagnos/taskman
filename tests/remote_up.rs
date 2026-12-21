//! `taskman remote up` with no box yet, through the real binary: it shows the price and asks in a
//! terminal, creates nothing without one, and creates without asking with `--create`.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

/// A service with no box, which creates one when asked, on a port of its own: its address, and the
/// first line of each request.
fn service() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let noted = got.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(line) = request(&stream) else { continue };
            noted
                .lock()
                .unwrap()
                .push(line.split(['?', ' ']).take(2).collect::<Vec<_>>().join(" "));
            let op = |status: &str| {
                serde_json::json!({"id": "op_a1", "kind": "create", "box_id": "box_a1",
                    "status": status, "error": null, "steps": []})
            };
            let (status, body) = if line.starts_with("GET /v1/boxes ") {
                ("200 OK", serde_json::json!({"boxes": []}))
            } else if line.starts_with("GET /v1/account ") {
                let rate = serde_json::json!({"per_hour": "1", "currency": "XXX"});
                let types = [
                    serde_json::json!({"id": "type_a", "vcpus": 2, "memory_gib": 4, "rate": rate}),
                ];
                ("200 OK", serde_json::json!({ "box_types": types }))
            } else if line.starts_with("POST /v1/boxes ") {
                ("202 Accepted", op("running"))
            } else {
                ("200 OK", op("done"))
            };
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

/// A profile logged in to `url`, its login in a file.
fn logged_in(name: &str, url: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    let config = serde_json::json!({ "remote_url": url });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    common::stub_tools(&dir);
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({"access_token": "secret_a", "refresh_token": "secret_r",
        "expires_at": now.as_secs() + 3600, "service": url});
    let note = serde_json::json!({"tokens": "file", "service": url});
    for (file, text) in [("login.json", note), ("remote", tokens)] {
        std::fs::write(remote.join(file), text.to_string()).unwrap();
        std::fs::set_permissions(remote.join(file), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    dir
}

const PRICED: &str = "type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs";
const LIST: &str = "GET /v1/boxes";
const ACCOUNT: &str = "GET /v1/account";
const CREATE: &str = "POST /v1/boxes";
const WAIT: &str = "GET /v1/operations/op_a1";

/// `up --no-attach` with `args` and no terminal: its exit code and stderr.
fn piped(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut cmd = common::taskman(dir);
    cmd.args(["remote", "up", "--no-attach"]).args(args).stdin(Stdio::null());
    let out = cmd.output().unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// The same in a terminal, `typed` once it asks: its exit code and what it showed.
fn in_a_terminal(dir: &Path, typed: &str) -> (Option<i32>, String) {
    let mut cmd = common::taskman(dir);
    cmd.args(["remote", "up", "--no-attach"]);
    let (mut taskman, mut master) = common::spawn_in_pty(cmd);
    let mut out = Vec::new();
    let mut answered = false;
    let ended = common::wait_until(|| {
        common::read_pty(&mut master, &mut out);
        if !answered && common::contains(&out, b"Create it? [y/N] ") {
            answered = true;
            master.write_all(typed.as_bytes()).unwrap();
        }
        taskman.try_wait().unwrap().is_some()
    });
    common::read_pty(&mut master, &mut out);
    let shown = String::from_utf8_lossy(&out).into_owned();
    if !ended {
        let _ = taskman.kill();
    }
    let status = taskman.wait().unwrap();
    assert!(ended && answered, "asked {answered}, ended {ended}:\n{shown}");
    (status.code(), shown)
}

#[test]
fn a_first_box_is_created_only_once_its_price_is_agreed_to() {
    let (url, got) = service();
    let dir = logged_in("remote-up-create", &url);
    let asked = || std::mem::take(&mut *got.lock().unwrap());
    // Nobody to ask: a script, or --no-input.
    for args in [&[][..], &["--no-input"]] {
        let (code, stderr) = piped(&dir, args);
        assert_eq!(code, Some(4), "{stderr}");
        assert!(stderr.contains("nothing was created"), "{stderr}");
        assert!(stderr.contains(PRICED) && stderr.contains("Add --create"), "{stderr}");
        assert_eq!(asked(), [LIST, ACCOUNT]);
    }
    // A no, Enter alone and ctrl+d included, also after a yes with no Enter.
    for typed in ["n\n", "\n", "\x04", "y\x04\x04"] {
        let (code, shown) = in_a_terminal(&dir, typed);
        assert_eq!(code, Some(10), "{shown}");
        assert!(shown.contains(&format!("This creates your box: {PRICED}. ")), "{shown}");
        assert!(shown.contains("nothing was created"), "{shown}");
        assert_eq!(asked(), [LIST, ACCOUNT]);
    }
    // ctrl+c ends it there, with nothing sent and nothing kept.
    let kept = || {
        let entries = std::fs::read_dir(dir.join("remote")).unwrap().map(|e| e.unwrap().path());
        let mut files: Vec<_> = entries.map(|p| (std::fs::read(&p).unwrap(), p)).collect();
        files.sort();
        files
    };
    let before = kept();
    let (code, shown) = in_a_terminal(&dir, "\x03");
    assert_eq!(code, None, "{shown}");
    assert_eq!(asked(), [LIST, ACCOUNT]);
    assert_eq!(kept(), before);
    let (code, shown) = in_a_terminal(&dir, "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert_eq!(asked(), [LIST, ACCOUNT, LIST, CREATE, WAIT]);
    // --create asks nothing, whoever's there.
    for args in [&["--create"][..], &["--create", "--no-input"]] {
        let (code, stderr) = piped(&dir, args);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(!stderr.contains("Create it?"), "{stderr}");
        assert!(stderr.contains(PRICED), "{stderr}");
        assert_eq!(asked(), [LIST, ACCOUNT, CREATE, WAIT]);
    }
}
