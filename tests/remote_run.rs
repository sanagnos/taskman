//! `taskman remote run` through the real binary, with a stand-in for the service on 127.0.0.1 and
//! one for ssh that runs the line it's given in a shell here, as the box's sshd does, its input
//! passed on: what the box's taskman is run with, the output and exit code passed back, and a
//! follow that leaves nothing behind however this end goes. `taskman remote ssh-config` too, which
//! makes the same two calls.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Killed if the test ends first.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Answers the two calls `run` makes, on a port of its own: the running box, then its
/// certificate with the deadline where it was, at another address when that wasn't asked for.
/// Returns its address.
fn service() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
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
            let stays = String::from_utf8_lossy(&asked).contains(r#""extend_deadline":false"#);
            let deadline = "2026-12-06T21:40:00Z";
            let body = if line.starts_with("GET /v1/boxes ") {
                let b = serde_json::json!({"id": "box_a1", "state": "running",
                    "deadline_at": deadline});
                serde_json::json!({ "boxes": [b] })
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

fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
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

/// The box's taskman: notes each argument, ended by a NUL, then does what the first says.
const TASKMAN: &str = r#"#!/bin/sh
dir=$(dirname "$0")
for a in "$@"; do printf '%s\0' "$a"; done >"$dir/args"
case "$1" in
    events) echo $$ >"$dir/follow.pid"; echo "ENG-52: PR opened"; exec sleep 120 ;;
    status) echo "out"; echo "err" >&2; exit 1 ;;
    close) echo $$ >"$dir/close.pid"; echo "closing"; exec sleep 120 ;;
    wake) exit 2 ;;
esac
"#;

/// A profile logged in to a box whose home is this one's, `box-bin` there on its PATH.
fn logged_in(name: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    let config = serde_json::json!({ "remote_url": service() });
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    script(&common::stub_tools(&dir).join("ssh"), SSH);
    let bin = dir.join("home/box-bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin.join("taskman"), TASKMAN);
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

/// `taskman remote run -- ARGS` as a person runs it.
fn on_box(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = remote(dir, &["run", "--"]);
    cmd.args(args);
    cmd
}

/// `taskman remote ARGS` as a person runs it, whoever runs the tests.
fn remote(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = common::taskman(dir);
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| k.starts_with("CLAUDE") || k.starts_with("CODEX")) {
            cmd.env_remove(k);
        }
    }
    cmd.arg("remote").args(args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// The arguments the box's taskman was run with.
fn arrived(dir: &Path) -> Vec<String> {
    let args = std::fs::read_to_string(dir.join("home/box-bin/args")).unwrap();
    args.split_terminator('\0').map(Into::into).collect()
}

#[test]
fn passes_the_arguments_the_output_and_the_code() {
    let dir = logged_in("remote-run");
    let out = on_box(&dir, &["status", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "out\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "err\n");
    assert_eq!(arrived(&dir), ["status", "--json"]);

    let text = "it's \"two\"\nlines, $(id) `id` $HOME \\ !! * -x";
    let args = ["add", "--new", "Fix login", "--description", text, ""];
    let out = on_box(&dir, &args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(arrived(&dir), args);
    // In whichever shell the user has there.
    for shell in ["bash", "fish"] {
        if Command::new(shell).arg("--version").output().is_err() {
            assert_eq!(shell, "fish");
            eprintln!("fish isn't installed, so it isn't tried");
            continue;
        }
        let args = ["add", "--new", r"Fix \'; touch PWNED; #", "--description", text, r"\\", r"\"];
        let out = on_box(&dir, &args).env("BOX_SHELL", shell).current_dir(&*dir).output().unwrap();
        assert!(out.status.success(), "{shell}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(arrived(&dir), args, "{shell}");
        assert!(!dir.join("PWNED").exists(), "{shell}");
    }
    // A code the commands never give is said to be the box's.
    let out = on_box(&dir, &["wake", "ENG-52"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "taskman remote: your box ended the command with code 2\n"
    );
    // Run by a session of taskman's.
    let out = on_box(&dir, &args).env("TASKMAN_TICKET", "ENG-52").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(arrived(&dir)[..3], ["add", "--asked-by-agent", "--new"]);

    // Refused before anything is asked, and with no taskman there.
    let out = on_box(&dir, &["resume", "ENG-52"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = common::taskman(&dir).args(["remote", "run", "status"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("put -- before"));
    std::fs::remove_file(dir.join("home/box-bin/taskman")).unwrap();
    std::fs::write(dir.join("home/.bash_profile"), "PATH=/nowhere\n").unwrap();
    let out = on_box(&dir, &["wake", "ENG-52"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(stderr.contains("taskman isn't on your box's PATH"), "{stderr}");
}

#[test]
fn an_ssh_config_for_the_users_own_ssh() {
    let dir = logged_in("remote-ssh-config");
    let config = dir.join("remote/box_ssh_config");
    let path = config.display();
    for (agent, address) in [(false, "192.0.2.20"), (true, "192.0.2.44")] {
        let mut cmd = remote(&dir, &["ssh-config"]);
        if agent {
            cmd.env("TASKMAN_TICKET", "ENG-52");
        }
        let out = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        // What a script reads, alone on stdout.
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "{path}\nssh -F {path} taskman-box\nscp -F {path} notes.txt taskman-box:\n\
                 ssh -F {path} -N -o ExitOnForwardFailure=yes -L 127.0.0.1:8080:localhost:8080 \
                 taskman-box\n"
            )
        );
        assert!(stderr.contains("`taskman-box-idle keep 3h`"), "{stderr}");
        // An agent's leaves the deadline alone; a person's says it moved it.
        assert_eq!(stderr.contains("This moved your box's deadline, to "), !agent, "{stderr}");
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains(&format!("  HostName {address}\n")), "{text}");
    }
    assert!(!dir.join("home/.ssh").exists());
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing; it only says whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "gave up waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A follow under way, its first line read: it, and the process on the box.
fn following(dir: &Path) -> (Running, i32, BufReader<std::process::ChildStdout>) {
    let mut child = Running(on_box(dir, &["events", "--follow"]).spawn().unwrap());
    let mut stdout = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ENG-52: PR opened\n");
    let pid = std::fs::read_to_string(dir.join("home/box-bin/follow.pid")).unwrap();
    let pid = pid.trim().parse().unwrap();
    assert!(alive(pid));
    (child, pid, stdout)
}

fn send(pid: i32, signal: i32) {
    // SAFETY: sends a signal to a process this test started, and touches no memory.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

fn pid(child: &Running) -> i32 {
    i32::try_from(child.0.id()).unwrap()
}

fn stderr(child: &mut Running) -> String {
    let mut text = String::new();
    child.0.stderr.take().unwrap().read_to_string(&mut text).unwrap();
    text
}

#[test]
fn a_follow_stopped_here_stops_on_the_box() {
    let dir = logged_in("remote-run-stopped");
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let (mut child, follow, _stdout) = following(&dir);
        send(pid(&child), signal);
        let status = child.0.wait().unwrap();
        assert_eq!(status.signal(), Some(signal));
        // Before its errors are read, whose pipe a follow left behind would hold open.
        until("the follow on the box to stop", || !alive(follow));
        assert_eq!(stderr(&mut child), "", "signal {signal}");
    }
    // With no chance to do anything about it.
    let (mut child, follow, _stdout) = following(&dir);
    send(pid(&child), libc::SIGKILL);
    assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    until("the follow on the box to stop", || !alive(follow));
    // With nobody left to read it.
    let (mut child, follow, stdout) = following(&dir);
    drop(stdout);
    assert_eq!(child.0.wait().unwrap().code(), Some(0));
    until("the follow on the box to stop", || !alive(follow));
    assert_eq!(stderr(&mut child), "");
}

#[test]
fn a_close_stopped_here_may_carry_on_there() {
    let dir = logged_in("remote-run-close");
    let mut child = Running(on_box(&dir, &["close", "ENG-52"]).spawn().unwrap());
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "closing\n");
    send(pid(&child), libc::SIGINT);
    assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGINT));
    let close = std::fs::read_to_string(dir.join("home/box-bin/close.pid")).unwrap();
    // Still there; it holds the pipe its errors go to.
    send(close.trim().parse().unwrap(), libc::SIGKILL);
    let said = stderr(&mut child);
    assert!(said.contains("the command may carry on at your box: the ticket may have"), "{said}");
    assert!(said.contains("`taskman remote run -- status` before you run it again"), "{said}");
}

#[test]
fn a_follow_that_ends_there_says_the_connection_ended() {
    let dir = logged_in("remote-run-ended");
    // The box shutting down stops it.
    let (mut child, follow, _stdout) = following(&dir);
    send(follow, libc::SIGTERM);
    assert_eq!(child.0.wait().unwrap().code(), Some(255));
    let said = stderr(&mut child);
    assert!(said.contains("`taskman remote status` says whether the box stopped"), "{said}");
    // Killed, which bash there would say in words of its own, as macOS's does of any signal.
    let (mut child, follow, _stdout) = following(&dir);
    send(follow, libc::SIGKILL);
    assert_eq!(child.0.wait().unwrap().code(), Some(255));
    let said = stderr(&mut child);
    assert!(said.starts_with("taskman remote: ") && !said.contains("Killed"), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    // The connection goes, ssh with it.
    let (mut child, follow, _stdout) = following(&dir);
    let pids = std::fs::read_to_string(dir.join("bin/ssh.pids")).unwrap();
    send(pids.lines().last().unwrap().parse().unwrap(), libc::SIGKILL);
    assert_eq!(child.0.wait().unwrap().code(), Some(255));
    until("the follow on the box to stop", || !alive(follow));
    let said = stderr(&mut child);
    assert!(said.contains("the connection to the box ended"), "{said}");
}
