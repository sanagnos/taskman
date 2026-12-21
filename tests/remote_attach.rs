//! `taskman remote attach` in a terminal that closes while ssh runs, as when the user closes the
//! window: ssh exits 255 for the hangup, and taskman exits with 129 itself, not by the signal,
//! saying nothing to the terminal that's gone (a write there would fail, and must not end it any
//! other way).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// Answers the two calls attach makes, as the service would, on a port of its own: the running
/// box, then its certificate, with the deadline unmoved when `timer_failed`. Returns its address.
fn service(timer_failed: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = header.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let _ = reader.read_exact(&mut vec![0; length]);
            let body = if line.starts_with("GET /v1/boxes ") {
                serde_json::json!({"boxes": [{"id": "box_a1", "state": "running"}]})
            } else {
                serde_json::json!({
                    "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
                    "address": "192.0.2.44", "port": 22, "ssh_user": "user_a",
                    "host_keys":
                        [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
                    "deadline_at": "2026-12-06T21:40:00Z", "timer_failed": timer_failed
                })
            }
            .to_string();
            let mut stream = stream;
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

fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A profile logged in to `url`, with the login in a file, a key, and stubs of ssh-keygen and of
/// an ssh that notes it started, then runs until hung up (a minute at most), and exits 255 for
/// that as ssh does.
fn logged_in(name: &str, url: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    std::fs::write(dir.join("config.json"), serde_json::json!({ "remote_url": url }).to_string())
        .unwrap();
    let bin = common::stub_tools(&dir);
    let keygen = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-keygen-stub.sh");
    script(&bin.join("ssh-keygen"), &std::fs::read_to_string(keygen).unwrap());
    let started = dir.join("ssh.started");
    script(
        &bin.join("ssh"),
        &format!(
            "#!/bin/sh\ntrap 'exit 255' HUP\ntouch '{}'\ni=0\n\
             while [ $i -lt 600 ]; do sleep 0.1; i=$((i + 1)); done\n",
            started.display()
        ),
    );
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let note = serde_json::json!({"tokens": "file", "service": url});
    std::fs::write(remote.join("login.json"), note.to_string()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({
        "access_token": "secret_a",
        "refresh_token": "secret_r",
        "expires_at": now.as_secs() + 3600,
        "service": url,
    });
    let file = remote.join("remote");
    std::fs::write(&file, tokens.to_string()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    for key in ["id_ed25519", "id_ed25519.pub"] {
        let text = if key.ends_with(".pub") {
            format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{} test\n", "k".repeat(43))
        } else {
            "PRIVATE KEY FOR TESTS\n".to_string()
        };
        std::fs::write(remote.join(key), text).unwrap();
        std::fs::set_permissions(remote.join(key), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    dir
}

#[test]
fn a_closed_terminal_ends_attach_quietly() {
    for timer_failed in [false, true] {
        let url = service(timer_failed);
        let dir = logged_in(&format!("remote-attach-hangup-{timer_failed}"), &url);
        // Under a leader, as a shell in a terminal window: the hangup goes to the session's
        // leader, which hands it on to its process group. It notes how taskman ended, as `wait`
        // gives it, where a shell would say 129 for death by the signal too.
        let taskman_cmd = common::taskman(&dir);
        let mut cmd = std::process::Command::new("perl");
        for (k, v) in taskman_cmd.get_envs() {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        let leader = r#"my $file = shift;
$SIG{HUP} = sub { $SIG{HUP} = 'IGNORE'; kill 'HUP', 0 };
my $pid = fork() // die "fork: $!";
if (!$pid) { exec @ARGV or exit 127 }
while (waitpid($pid, 0) == -1 && $!{EINTR}) {}
open(my $f, '>', $file) or die "$file: $!";
print $f $?;
close $f;"#;
        let ended = dir.join("taskman.ended");
        cmd.args(["-e", leader]).arg(&ended).arg(taskman_cmd.get_program());
        cmd.args(["remote", "attach"]);
        let (mut taskman, mut master) = common::spawn_in_pty(cmd);
        let mut out = Vec::new();
        let started = dir.join("ssh.started");
        let ready = common::wait_until(|| {
            common::read_pty(&mut master, &mut out);
            started.exists() || taskman.try_wait().unwrap().is_some()
        });
        assert!(ready && started.exists(), "ssh never ran:\n{}", String::from_utf8_lossy(&out));
        // The window closes.
        drop(master);
        let until = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = taskman.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "taskman didn't end");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status:?} (signal {:?})", status.signal());
        // Exited with 129 (a wait status of 129 << 8), not killed by the signal (1).
        let ended = std::fs::read_to_string(&ended).unwrap();
        assert_eq!(ended, (129 << 8).to_string(), "taskman's wait status");
    }
}
