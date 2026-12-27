//! `taskman remote attach` in a terminal that closes while ssh runs, as when the user closes the
//! window: ssh exits 255 for the hangup, and taskman exits with 129 itself, not by the signal,
//! saying nothing to the terminal that's gone (a write there would fail, and must not end it any
//! other way). And in one that stays when the connection drops: taskman puts back what the box's
//! tmux switched on, which ssh leaves as it was.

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

/// What ssh and tmux leave as they attach: the line raw, then the alternate screen, the keypad's and
/// the arrow keys' other codes, no cursor, mouse, paste and focus reports, xterm's modified keys, a
/// scroll region and a colour.
const TMUX_TAKES: &str = r"stty raw -echo
printf '\033[?1049h\033[?1h\033=\033[H\033[2J\033[?25l'
printf '\033[?1000h\033[?1002h\033[?1003h\033[?1006h\033[?2004h\033[?1004h\033[>4;2m'
printf '\033[1;39r\033[20;5H\033[41mon the box'
";

/// Runs `taskman remote attach` in a terminal with a line of the shell's in it already, with an ssh
/// that runs `ssh`, until it ends. Returns its exit code and what it wrote to the terminal, that
/// line included; stdout goes to `stdout` when given.
fn attached(name: &str, ssh: &str, stdout: Option<std::fs::File>) -> (Option<i32>, Vec<u8>) {
    let dir = logged_in(name, &service(false));
    script(&dir.join("bin/ssh"), &format!("#!/bin/sh\n{ssh}"));
    let taskman_cmd = common::taskman(&dir);
    // Under a shell that notes the line's settings before and after, but for `pendin`, which
    // macOS sets itself as the line stops being raw.
    let mut cmd = std::process::Command::new("/bin/sh");
    for (k, v) in taskman_cmd.get_envs() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let around = r#"line() { stty -a | sed 's/-*pendin//' > "$1"; }
line "$1/before"; "$0" remote attach; c=$?; line "$1/after"; exit $c"#;
    cmd.args(["-c", around]).arg(taskman_cmd.get_program()).arg(&*dir);
    let (mut taskman, mut master) = common::spawn_in_pty_writing(cmd, stdout.map(Into::into));
    let mut out = b"$ taskman remote attach\r\n".to_vec();
    let mut status = None;
    let ended = common::wait_until(|| {
        common::read_pty(&mut master, &mut out);
        status = taskman.try_wait().unwrap();
        status.is_some()
    });
    if !ended {
        let _ = taskman.kill();
        let _ = taskman.wait();
    }
    assert!(ended, "taskman didn't end:\n{}", String::from_utf8_lossy(&out));
    common::read_pty(&mut master, &mut out);
    let line = |when| std::fs::read_to_string(dir.join(when)).unwrap();
    assert!(!line("before").is_empty());
    assert_eq!(line("after"), line("before"), "the line's settings");
    (status.unwrap().code(), out)
}

/// The terminal after `out`, which must be as a shell needs it.
fn put_back(out: &[u8]) -> vt100::Parser {
    let mut parser = vt100::Parser::new(common::dim(40), common::dim(160), 0);
    parser.process(out);
    let screen = parser.screen();
    let raw = String::from_utf8_lossy(out);
    assert!(!screen.alternate_screen(), "on the alternate screen: {raw:?}");
    assert!(!screen.hide_cursor(), "no cursor: {raw:?}");
    assert_eq!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None, "{raw:?}");
    assert!(!screen.bracketed_paste(), "paste reports: {raw:?}");
    assert!(!screen.application_cursor() && !screen.application_keypad(), "keys: {raw:?}");
    assert_eq!(screen.bgcolor(), vt100::Color::Default, "{raw:?}");
    // What vt100 doesn't keep: the last of each on or off.
    for (on, off) in
        [("\x1b[?1004h", "\x1b[?1004l"), ("\x1b[>4;2m", "\x1b[>4m"), ("\x1b[1;39r", "\x1b[r")]
    {
        assert!(raw.rfind(on) <= raw.rfind(off), "{on:?} still on: {raw:?}");
    }
    parser
}

#[test]
fn a_dropped_connection_puts_the_terminal_back() {
    for (name, end, says) in [
        ("lost", "exit 255\n", "the connection to the box ended"),
        ("killed", "kill -9 $$\n", "ssh was ended by signal 9"),
    ] {
        let ssh = format!("{TMUX_TAKES}{end}");
        let (code, out) = attached(&format!("remote-attach-{name}"), &ssh, None);
        assert_eq!(code, Some(1));
        let parser = put_back(&out);
        // Said on the shell's own screen, below what was there.
        let text = parser.screen().contents();
        assert!(text.starts_with("$ taskman remote attach\ntaskman"), "{text}");
        assert!(text.contains(says) && !text.contains("on the box\n"), "{text}");
    }
}

#[test]
fn a_connection_that_was_never_made_keeps_what_ssh_said() {
    let ssh = "echo 'ssh: connect to host 192.0.2.44 port 22: Operation timed out' >&2\nexit 255\n";
    let (code, out) = attached("remote-attach-refused", ssh, None);
    assert_eq!(code, Some(1));
    let parser = put_back(&out);
    let text = parser.screen().contents();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("$ taskman remote attach"), "{text}");
    assert!(lines.next().is_some_and(|l| l.starts_with("ssh: connect to host")), "{text}");
    assert!(lines.next().is_some_and(|l| l.starts_with("taskman")), "{text}");
    // tmux keeps the cursor's place from the last alternate screen apart from the one vt100 has, so
    // it's saved anew by entering one before it's left.
    let raw = String::from_utf8_lossy(&out);
    assert!(
        raw.find("\x1b[?1049h").is_some_and(|on| Some(on) < raw.find("\x1b[?1049l")),
        "{raw:?}"
    );
}

#[test]
fn a_detach_and_a_redirected_attach_write_nothing_more() {
    // tmux puts the terminal back itself, whatever code the session on the box ends with.
    for code in [0, 3] {
        let ssh = format!("printf '[detached]\\n'\nexit {code}\n");
        let (_, out) = attached(&format!("remote-attach-detach-{code}"), &ssh, None);
        assert!(!out.contains(&0x1b), "{}", String::from_utf8_lossy(&out));
    }
    let dir = common::scratch_dir("remote-attach-redirected");
    let file = dir.join("out");
    let to = std::fs::File::create(&file).unwrap();
    let (code, out) = attached("remote-attach-to-a-file", "exit 255\n", Some(to));
    assert_eq!(code, Some(1));
    assert_eq!(std::fs::read(&file).unwrap(), b"");
    assert!(!out.contains(&0x1b), "{}", String::from_utf8_lossy(&out));
}
