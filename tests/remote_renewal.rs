//! A signal during a renewal of the login whose answer is lost: taskman holds it over the resend,
//! which alone keeps the login once the service may have renewed it, and ends by the signal once
//! the new pair is saved; or, when the resend is lost too, says the login may have ended, as a
//! signal between two tries does at once; or that the new pair couldn't be saved.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What the service does with a renewal.
#[derive(Clone, Copy)]
enum Renewal {
    /// Keeps it past its try's limit: lost, as far as taskman can tell.
    Kept,
    Dropped,
    /// Answers that it's busy, for a minute.
    Busy,
    Renewed,
    /// `Renewed`, once the test says so.
    WhenTold,
}

/// A service on a port of its own that does as `plan` with each renewal in turn (any more are
/// dropped) and gives the box list as stopped. Sends each request's first line on `seen`.
fn service(plan: Vec<Renewal>, seen: mpsc::Sender<String>, told: mpsc::Receiver<()>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut plan = plan.into_iter();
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
            let renewal = line.starts_with("POST /v1/auth/token ");
            let _ = seen.send(line.trim_end().to_string());
            let mut status = "200 OK";
            let body = if renewal {
                match plan.next().unwrap_or(Renewal::Dropped) {
                    Renewal::Kept => {
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(15));
                            drop(stream);
                        });
                        continue;
                    }
                    Renewal::Dropped => continue,
                    Renewal::Busy => status = "429 Too Many Requests\r\nRetry-After: 60",
                    Renewal::Renewed => {}
                    Renewal::WhenTold => {
                        let _ = told.recv_timeout(Duration::from_secs(5));
                    }
                }
                serde_json::json!({"access_token": "secret_b", "token_type": "Bearer",
                    "expires_in": 3600, "refresh_token": "secret_s"})
            } else {
                serde_json::json!({"boxes": [{"id": "box_a1", "state": "stopped"}]})
            }
            .to_string();
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// A profile logged in to `url`, its login in a file, its access token run out.
fn logged_in(name: &str, url: &str) -> common::Scratch {
    let dir = common::scratch_dir(name);
    std::fs::write(dir.join("config.json"), serde_json::json!({ "remote_url": url }).to_string())
        .unwrap();
    common::stub_tools(&dir);
    let remote = dir.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    let note = serde_json::json!({"tokens": "file", "service": url});
    std::fs::write(remote.join("login.json"), note.to_string()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let tokens = serde_json::json!({
        "access_token": "secret_a",
        "refresh_token": "secret_r",
        "expires_at": now.as_secs() - 600,
        "service": url,
    });
    write_private(&remote.join("remote"), &tokens.to_string());
    dir
}

fn write_private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// taskman running, killed if the test ends first.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How `taskman remote stop` ended, what it said and what the service saw.
struct Ended {
    status: ExitStatus,
    stderr: String,
    got: Vec<String>,
    /// From the signal to its end.
    took: Duration,
    /// The token file as it left it.
    saved: String,
}

/// Runs `taskman remote stop` against a service that does as `plan` with each renewal, and sends
/// it SIGTERM once the service has seen `after` of them, its signals held from before each is
/// sent. `before` runs on the login's folder just before the signal.
fn stop_interrupted(name: &str, plan: &[Renewal], after: usize, before: fn(&Path)) -> Ended {
    let (tx, seen) = mpsc::channel();
    let (go, told) = mpsc::channel();
    let url = service(plan.to_vec(), tx, told);
    let dir = logged_in(name, &url);
    let mut taskman = Running(
        common::taskman(&dir)
            .args(["remote", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut got = Vec::new();
    while got.len() < after {
        got.push(seen.recv_timeout(Duration::from_secs(30)).expect("no renewal came"));
    }
    before(&dir.join("remote"));
    let pid = i32::try_from(taskman.0.id()).unwrap();
    let signalled = Instant::now();
    // SAFETY: a signal to the child this test started and hasn't waited for.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    // Its first words may come only once the signal is in: then the service may answer.
    let mut lines = BufReader::new(taskman.0.stderr.take().unwrap()).lines().map_while(Result::ok);
    let mut stderr = String::new();
    for line in lines.by_ref() {
        stderr.push_str(&line);
        stderr.push('\n');
        if line.contains("renewing this PC's login first") {
            break;
        }
    }
    let _ = go.send(());
    for line in lines {
        stderr.push_str(&line);
        stderr.push('\n');
    }
    // Its stderr closed as it ended.
    let status = taskman.0.wait().unwrap();
    let took = signalled.elapsed();
    let remote = dir.join("remote");
    std::fs::set_permissions(&remote, std::fs::Permissions::from_mode(0o700)).unwrap();
    got.extend(seen.try_iter());
    let saved = std::fs::read_to_string(remote.join("remote")).unwrap();
    Ended { status, stderr, got, took, saved }
}

/// Waits until taskman has let go of the lock it renews under, in the client's folder `remote`: the
/// renewal is over, and its signals are no longer held.
fn renewal_over(remote: &Path) {
    let lock = std::fs::File::open(remote.join("refresh.lock")).unwrap();
    let started = Instant::now();
    // SAFETY: flock on a descriptor this test owns; it touches no memory. Let go as it closes.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        assert!(started.elapsed() < Duration::from_secs(30), "the renewal didn't end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const RENEW: &str = "POST /v1/auth/token HTTP/1.1";

#[test]
fn a_signal_during_a_lost_renewal_waits_for_the_resend_and_its_save() {
    let plan = [Renewal::Kept, Renewal::Renewed];
    let e = stop_interrupted("remote-renewal-signal-saved", &plan, 1, |_| {});
    assert_eq!(e.status.signal(), Some(libc::SIGTERM), "{:?}\n{}", e.status, e.stderr);
    assert!(e.stderr.contains("renewing this PC's login first"), "{}", e.stderr);
    // Said as it's sent again, not only once that is lost too.
    assert!(e.stderr.contains("the service didn't answer, trying again"), "{}", e.stderr);
    assert!(!e.stderr.contains("may have ended"), "{}", e.stderr);
    assert!(e.saved.contains("secret_s"), "the new pair wasn't saved");
    assert_eq!(e.got, [RENEW, RENEW]);
}

#[test]
fn a_signal_during_renewals_all_lost_says_the_login_may_have_ended() {
    let plan = [Renewal::Kept, Renewal::Dropped];
    let e = stop_interrupted("remote-renewal-signal-lost", &plan, 1, |_| {});
    assert_eq!(e.status.signal(), Some(libc::SIGTERM), "{:?}\n{}", e.status, e.stderr);
    assert!(e.stderr.contains("renewing this PC's login first"), "{}", e.stderr);
    assert!(e.stderr.contains("your login may have ended"), "{}", e.stderr);
    assert_eq!(e.got, [RENEW, RENEW]);
}

#[test]
fn a_signal_between_renewals_stops_at_once_and_says_the_login_may_have_ended() {
    // Busy for long after one that was lost: taskman waits with nothing under way.
    let plan = [Renewal::Dropped, Renewal::Busy];
    let e = stop_interrupted("remote-renewal-signal-between", &plan, 2, renewal_over);
    assert_eq!(e.status.signal(), Some(libc::SIGTERM), "{:?}\n{}", e.status, e.stderr);
    assert!(e.stderr.contains("your login may have ended"), "{}", e.stderr);
    assert!(!e.stderr.contains("renewing this PC's login first"), "{}", e.stderr);
    assert!(e.took < Duration::from_secs(15), "{:?}", e.took);
    assert_eq!(e.got, [RENEW, RENEW]);
}

#[test]
fn a_signal_during_a_renewal_that_cant_be_saved_says_so() {
    let e = stop_interrupted("remote-renewal-unsaved", &[Renewal::WhenTold], 1, |remote| {
        std::fs::set_permissions(remote, std::fs::Permissions::from_mode(0o500)).unwrap();
    });
    assert_eq!(e.status.signal(), Some(libc::SIGTERM), "{:?}\n{}", e.status, e.stderr);
    assert!(e.stderr.contains("it couldn't be saved"), "{}", e.stderr);
    // `login` alone refuses while the old one is noted.
    assert!(e.stderr.contains("run `taskman remote logout`, then log in again"), "{}", e.stderr);
    assert!(!e.saved.contains("secret_s"));
    assert_eq!(e.got, [RENEW]);
}
