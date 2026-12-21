//! A box for the tests of `taskman remote`'s commands that reach one over ssh: a stand-in for the
//! service on 127.0.0.1, and one for ssh that runs the line it's given in a shell here.

use super::{Scratch, scratch_dir, script, stub_tools, taskman};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// Answers the two calls `run` makes, on a port of its own: the running box, then its
/// certificate with the deadline where it was, at another address when that wasn't asked for. A
/// park is noted in `dir/parks`, then waits to be confirmed, and is done at the next read,
/// the box parked from then on.
/// Also GitHub's redirect to the latest release, the one `dir/latest` names. Returns its address.
fn service(dir: &Path) -> String {
    let latest = dir.join("latest");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (parks, page) = (dir.join("parks"), format!("{url}/page?request=op_a1"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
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
            let mut asked = vec![0; length];
            let _ = reader.read_exact(&mut asked);
            if line.starts_with("GET /releases/latest ") {
                let _ = match std::fs::read_to_string(&latest) {
                    Ok(tag) => write!(
                        stream,
                        "HTTP/1.1 302 Found\r\nLocation: /releases/tag/{tag}\r\n\
                         Content-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    Err(_) => write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                };
                continue;
            }
            let stays = String::from_utf8_lossy(&asked).contains(r#""extend_deadline":false"#);
            let deadline = "2026-12-06T21:40:00Z";
            let body = if line.starts_with("GET /v1/boxes ") {
                let b = serde_json::json!({"id": "box_a1", "deadline_at": deadline,
                    "state": if parks.exists() { "parked" } else { "running" }});
                serde_json::json!({ "boxes": [b] })
            } else if line.contains("/park ") || line.starts_with("GET /v1/operations/op_a1?") {
                let asked = line.contains("/park ");
                if asked {
                    std::fs::write(&parks, &line).unwrap();
                }
                let points = ["Kept: this.", "Lost: that."];
                let confirmation = serde_json::json!({"link": page, "points": points});
                serde_json::json!({"id": "op_a1", "kind": "park", "box_id": "box_a1",
                    "status": if asked { "unconfirmed" } else { "done" }, "steps": [],
                    "confirmation": asked.then_some(confirmation)})
            } else {
                serde_json::json!({
                    "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
                    "address": if stays { "192.0.2.44" } else { "192.0.2.20" }, "port": 22, "ssh_user": "user_a",
                    "host_keys":
                        [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
                    "deadline_at": deadline, "timer_failed": false
                })
            }
            .to_string();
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

/// Like sshd with no terminal: the command runs in a process group of its own, so nothing that
/// stops ssh reaches it, and ssh going closes its input and nothing more. ssh exits with the
/// command's code, or 255 when it's stopped.
const SSH: &str = r#"#!/usr/bin/perl
use POSIX ();
my ($dir, $line) = ($0 =~ m{(.*)/}, $ARGV[-1]);
open(my $f, '>>', "$dir/ssh.pids"); print $f "$$\n"; close $f;
pipe(my $in, my $hold) or die;
my $box = fork() // die;
if (!$box) {
    setpgrp(0, 0);
    close $hold;
    open(STDIN, '<&', $in) or die;
    exec($ENV{BOX_SHELL} // 'sh', '-c', $line) or POSIX::_exit(126);
}
close $in;
$SIG{$_} = sub { POSIX::_exit(255) } for qw(INT TERM HUP);
my $pump = fork() // die;
if (!$pump) {
    $SIG{$_} = 'DEFAULT' for qw(INT TERM HUP);
    my $ssh = getppid();
    while (getppid() == $ssh) {
        my $r = ''; vec($r, 0, 1) = 1;
        next unless select($r, undef, undef, 0.05);
        last unless sysread(STDIN, my $buf, 4096);
        syswrite($hold, $buf);
    }
    POSIX::_exit(0);
}
close $hold;
waitpid($box, 0);
my $s = $?;
kill 'TERM', $pump;
exit(($s & 127) ? 255 : $s >> 8);
"#;

/// A profile logged in to a box whose home is this one's, `box-bin` there on its PATH with
/// `taskman` as the box's.
pub fn logged_in(name: &str, taskman: &str) -> Scratch {
    let dir = scratch_dir(name);
    let config = serde_json::json!({ "remote_url": service(&dir) });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    script(&stub_tools(&dir), "ssh", SSH);
    let bin = dir.join("home/box-bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin, "taskman", taskman);
    let profile = "PATH=\"$HOME/box-bin:$PATH\"\n";
    std::fs::write(dir.join("home/.bash_profile"), profile).unwrap();
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let note = serde_json::json!({"tokens": "file", "service": config["remote_url"]});
    std::fs::write(remote.join("login.json"), note.to_string()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({"access_token": "secret_a", "refresh_token": "secret_r",
        "expires_at": now.as_secs() + 3600, "service": config["remote_url"]});
    for (name, text) in [("remote", tokens.to_string()), ("id_ed25519", "FOR TESTS".into())] {
        std::fs::write(remote.join(name), text).unwrap();
        std::fs::set_permissions(remote.join(name), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    dir
}

/// `taskman remote ARGS` as a person runs it, whoever runs the tests.
pub fn remote(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = taskman(dir);
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| k.starts_with("CLAUDE") || k.starts_with("CODEX")) {
            cmd.env_remove(k);
        }
    }
    cmd.arg("remote").args(args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}
