//! A login is to one service: once `remote_url` names another, no `taskman remote` command sends
//! it anything, through the real binary with a stand-in for each service on 127.0.0.1, and each
//! says which this PC is logged in to.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

/// A service with no box, on a port of its own: its address, and the first line of each request,
/// with its `Authorization`.
fn service() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let got = Arc::new(Mutex::new(Vec::new()));
    let noted = got.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && !line.trim().is_empty() {
                if line.to_ascii_lowercase().starts_with("authorization") {
                    request += &line;
                }
                line.clear();
            }
            noted.lock().unwrap().push(request);
            let body = r#"{"boxes": []}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, got)
}

fn remote_url(dir: &Path, url: &str) {
    let config = serde_json::json!({ "remote_url": url });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

fn remote(dir: &Path, args: &[&str]) -> (Output, String) {
    let mut cmd = common::taskman(dir);
    let out = cmd.arg("remote").args(args).stdin(Stdio::null()).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out, stderr)
}

#[test]
fn a_login_is_sent_to_its_own_service_only() {
    let dir = common::scratch_dir("remote-service");
    let ((old, at_old), (new, at_new)) = (service(), service());
    let folder = dir.join("remote");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let log_in = |note: serde_json::Value| {
        let tokens = serde_json::json!({"access_token": "secret_a", "refresh_token": "secret_r",
            "expires_at": now.as_secs() + 3600, "service": note["service"]});
        let (note, tokens) = (note.to_string(), tokens.to_string());
        for (name, text) in [("login.json", &*note), ("remote", &*tokens), ("id_ed25519", "TEST")] {
            std::fs::write(folder.join(name), text).unwrap();
            std::fs::set_permissions(folder.join(name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
    };
    let commands: [&[&str]; 9] = [
        &[][..],
        &["status"],
        &["status", "--json"],
        &["up", "--no-attach"],
        &["attach"],
        &["run", "--", "status"],
        &["stop"],
        &["delete"],
        &["login"],
    ];
    let refused = |says: &str| {
        for args in commands {
            let (out, stderr) = remote(&dir, args);
            assert_eq!(out.status.code(), Some(3), "{args:?}: {stderr}");
            assert!(stderr.contains(says), "{args:?}: {stderr}");
            assert!(out.stdout.is_empty(), "{args:?}");
        }
    };

    // One with no service noted: only a logout uses it.
    remote_url(&dir, &old);
    log_in(serde_json::json!({"tokens": "file"}));
    refused("this PC's login doesn't say which service it's to: run `taskman");
    assert!(at_old.lock().unwrap().is_empty());
    let (out, stderr) = remote(&dir, &["logout"]);
    assert!(out.status.success(), "{stderr}");
    let asked = std::mem::take(&mut *at_old.lock().unwrap());
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].starts_with("POST /v1/auth/revoke ") && asked[0].contains("Bearer secret_a"));
    assert!(!folder.join("remote").exists() && !folder.join("login.json").exists());

    // One to the service remote_url names.
    log_in(serde_json::json!({"tokens": "file", "service": old}));
    let (out, stderr) = remote(&dir, &["attach"]);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    let asked = std::mem::take(&mut *at_old.lock().unwrap());
    assert_eq!(asked.len(), 1);
    assert!(asked[0].starts_with("GET /v1/boxes ") && asked[0].contains("Bearer secret_a"));

    remote_url(&dir, &new);
    refused(&format!("this PC is logged in to {old}, and remote_url names {new}: run `taskman"));
    assert!(folder.join("remote").exists());
    let (out, stderr) = remote(&dir, &["logout"]);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.starts_with(&format!("Logged out here, without telling {old}, ")), "{stderr}");
    assert!(!folder.join("remote").exists() && !folder.join("login.json").exists());
    // With no service set, it names the login's own.
    std::fs::write(dir.join("config.json"), "{}").unwrap();
    log_in(serde_json::json!({"tokens": "file", "service": old}));
    let (out, stderr) = remote(&dir, &["logout"]);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.starts_with(&format!("Logged out here, but {old} couldn't be told")),
        "{stderr}"
    );
    assert!(!folder.join("remote").exists());
    let (asked_old, asked_new) = (at_old.lock().unwrap(), at_new.lock().unwrap());
    assert!(asked_old.is_empty() && asked_new.is_empty(), "{asked_old:?} {asked_new:?}");
}
