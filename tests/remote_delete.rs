//! `taskman remote delete` through the real binary: the link is on stderr while it waits, before
//! anything is deleted, then the steps as they go, and what attaching kept for the box is gone at
//! the end, the login and the key left.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Killed if the test ends first.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A service on a port of its own with one box, whose delete is confirmed once `confirmed` says so.
/// Its address.
fn service(confirmed: mpsc::Receiver<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let page = format!("{url}/page?request=op_a1");
    std::thread::spawn(move || {
        let mut reads = 0;
        for mut stream in listener.incoming().flatten() {
            let Some(line) = request(&stream) else { continue };
            let step = |name: &str, summary: &str, status: &str| {
                let at = (status != "queued").then_some("2026-12-06T09:30:00Z");
                serde_json::json!({"name": name, "summary": summary, "status": status,
                    "started_at": at, "ended_at": null})
            };
            let op = |status: &str, confirm: &str, stop: &str, link: Option<&str>| {
                let confirmation = link.map(|l| serde_json::json!({"link": l, "expires_at": null}));
                serde_json::json!({"id": "op_a1", "kind": "delete", "box_id": "box_a1",
                    "status": status, "error": null, "confirmation": confirmation,
                    "steps": [step("confirm", "Waiting for you to confirm", confirm),
                        step("step_a", "Doing step A", stop)]})
            };
            let body = if line.starts_with("GET /v1/boxes ") {
                serde_json::json!({"boxes": [{"id": "box_a1", "state": "running"}]})
            } else if line.starts_with("DELETE /v1/boxes/box_a1 ") {
                op("unconfirmed", "running", "queued", Some(&page))
            } else {
                assert!(line.starts_with("GET /v1/operations/op_a1?"), "{line}");
                reads += 1;
                if reads == 1 {
                    let _ = confirmed.recv_timeout(Duration::from_secs(20));
                    op("running", "done", "running", None)
                } else {
                    op("done", "done", "done", None)
                }
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// A request's first line, the rest read and dropped.
fn request(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            return Some(first);
        }
    }
}

fn write_private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn prints_the_link_waits_for_the_confirm_and_forgets_the_box() {
    let dir = common::scratch_dir("remote-delete");
    let (confirm, confirmed) = mpsc::channel();
    let url = service(confirmed);
    std::fs::write(dir.join("config.json"), serde_json::json!({ "remote_url": url }).to_string())
        .unwrap();
    common::stub_tools(&dir);
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let note = serde_json::json!({"tokens": "file", "service": url});
    std::fs::write(remote.join("login.json"), note.to_string()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({"access_token": "secret_a", "refresh_token": "secret_r",
        "expires_at": now.as_secs() + 3600, "service": url});
    write_private(&remote.join("remote"), &tokens.to_string());
    let of_the_box = ["id_ed25519-cert.pub", "known_hosts", "ssh_config"];
    for f in of_the_box.iter().chain(&["id_ed25519"]) {
        write_private(&remote.join(f), "x");
    }

    let mut command = common::taskman(&dir);
    command.args(["remote", "delete"]).stdin(Stdio::null()).stdout(Stdio::null());
    let mut child = Running(command.stderr(Stdio::piped()).spawn().unwrap());
    let mut stderr = BufReader::new(child.0.stderr.take().unwrap());
    // The wait has begun, with the link out already and nothing of the box's gone.
    let mut said = String::new();
    while !said.contains("  Waiting for you to confirm…") {
        assert_ne!(stderr.read_line(&mut said).unwrap(), 0, "it ended: {said}");
    }
    assert!(said.starts_with("To delete your box box_a1, open this link"), "{said}");
    assert!(said.contains(&format!("\n\n  {url}/page?request=op_a1\n\n")), "{said}");
    assert!(of_the_box.iter().all(|f| remote.join(f).exists()));
    confirm.send(()).unwrap();
    stderr.read_to_string(&mut said).unwrap();
    assert!(child.0.wait().unwrap().success(), "{said}");
    let rest = said.split_once("  Waiting for you to confirm…\n").unwrap().1;
    let lines: Vec<&str> = rest.lines().collect();
    assert_eq!(
        lines[..4],
        [
            "Deleting your box (ctrl+c stops waiting; the delete carries on):",
            "✔ Waiting for you to confirm",
            "  Doing step A…",
            "✔ Doing step A",
        ],
        "{said}"
    );
    assert!(lines[4].starts_with("Your box box_a1 is deleted. This PC stays logged in;"), "{said}");
    assert!(!said.contains("secret_"), "{said}");
    assert!(of_the_box.iter().all(|f| !remote.join(f).exists()));
    assert!(remote.join("id_ed25519").exists() && remote.join("remote").exists());
}
