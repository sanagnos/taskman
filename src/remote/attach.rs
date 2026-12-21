//! `taskman remote attach`: back into the box's taskman, over ssh. It never starts the box (`up`
//! does): it asks the service for a certificate for this PC's key, which opens port 22 to this PC
//! and moves the box's deadline, writes what ssh needs in the client's folder, and runs ssh there.

use super::api::{BoxList, RemoteBox, SshCertificate};
use super::auth::Session;
use super::client::{self, Client, Request};
use super::ssh::{self, Ended, Target};
use super::status::session;
use super::{Failure, exit};
use crate::{untrusted, util};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

/// What attaching needs on this PC, checked before any call that starts or bills anything.
pub fn can_attach(dir: &Path) -> Result<(), Failure> {
    if !ssh::has_key(dir) {
        return Err(ssh::key_gone());
    }
    ssh::fits_config(dir)?;
    if !ssh::installed() {
        return Err(ssh::NOT_INSTALLED.into());
    }
    Ok(())
}

/// ssh's own exit code for a failure of its own: it couldn't connect or log in, or the connection
/// was lost.
const SSH_FAILED: i32 = 255;

/// How long `up` waits for the ssh of a box it has just started.
pub const SSH_WAIT: Duration = Duration::from_secs(60);

/// Attaches to the running box; for one just started, once its ssh takes connections, up to
/// `ssh_wait`.
pub fn attach(client: &Client, dir: &Path, ssh_wait: Option<Duration>) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    let b = running(the_box(&session, Some(Instant::now() + client::BRIEF))?, &ATTACH)?;
    // Before the call that moves the deadline.
    can_attach(dir)?;
    let certificate = certificate(&session, &b)?;
    let target = Target::read(&certificate)?;
    let config = ssh::write(dir, &target, ssh::ATTACH)?;
    if let Some(bound) = ssh_wait {
        ssh::wait_for_ssh(&target, bound)?;
    }
    let warning = deadline_stays(&certificate);
    if let Some(w) = &warning {
        eprintln!("{w}");
    }
    let ended = ssh::attach(&config)?;
    // Said again, as tmux covered it at once; to a terminal that may have gone, so a failed write
    // is no failure.
    if let Some(w) = &warning
        && ended != Ended::HungUp
    {
        let _ = writeln!(std::io::stderr(), "{w}");
    }
    ended_as(ended)
}

/// The box `b`'s certificate for this PC's key, which moves the box's deadline.
pub fn certificate(session: &Session, b: &RemoteBox) -> Result<SshCertificate, Failure> {
    let path = format!("/v1/boxes/{}/ssh-certificate", b.id);
    // Over IPv4: the service opens port 22 to the address it sees, which must be the one the box
    // will. Sent again after a network failure: it sets the deadline, which twice does no harm.
    let by = Some(Instant::now() + client::BRIEF);
    let answer = session.call(&Request { ipv4: true, by, ..Request::repeatable("POST", &path) })?;
    if !answer.ok() {
        return Err(answer.problem().into());
    }
    answer.read()
}

/// The warning for a certificate `c` that came without the deadline moved.
pub fn deadline_stays(c: &SshCertificate) -> Option<String> {
    c.timer_failed.then(|| {
        let at = c.deadline_at.as_deref().and_then(util::parse_ts);
        let at = at.map(|t| format!(", at {}", super::status::local_at(t))).unwrap_or_default();
        format!(
            "taskman remote: the box's deadline couldn't be moved, so it stops as it would have{at}"
        )
    })
}

/// What the command says, and exits with, for how ssh `ended`.
fn ended_as(ended: Ended) -> Result<i32, Failure> {
    match ended {
        Ended::Code(0) => Ok(0),
        // ssh says why itself, a box whose key doesn't match included.
        Ended::Code(SSH_FAILED) => Err(Failure::from(
            "the connection to the box ended, or couldn't be made (ssh says why above): if the box \
             stopped, `taskman remote status` says why",
        )),
        Ended::Code(code) => Err(Failure::from(format!(
            "the session on the box ended with code {code}: if taskman didn't start there, run \
             `taskman remote status`"
        ))),
        // The terminal closed: nobody to tell.
        Ended::HungUp => Ok(128 + libc::SIGHUP),
        Ended::Signal(signal) => Err(Failure::from(format!("ssh was ended by signal {signal}"))),
    }
}

/// The account's box, if it has one, read by `by` when there's a time to keep to.
pub fn the_box(session: &Session, by: Option<Instant>) -> Result<Option<RemoteBox>, Failure> {
    let answer = session.call(&Request { by, ..Request::repeatable("GET", "/v1/boxes") })?;
    let list: BoxList = answer.read()?;
    let b = list.boxes.into_iter().next();
    // Its id goes in a path.
    if let Some(b) = &b
        && !super::api::usable_id(&b.id)
    {
        return Err("the service sent a box id taskman won't use; try again".into());
    }
    Ok(b)
}

/// A command that needs the box running, as `running` refuses it.
pub struct Needs {
    pub name: &'static str,
    /// What to run instead, and what that does after it.
    up: &'static str,
    then: &'static str,
}

const ATTACH: Needs = Needs { name: "attach", up: "`taskman remote up`", then: " and attaches" };

pub const RUN: Needs = Needs { name: "run", up: "`taskman remote up --no-attach`", then: "" };

pub const UPDATE: Needs = Needs { name: "update", ..RUN };

pub const PARK: Needs = Needs { name: "park", ..RUN };

pub const SSH_CONFIG: Needs = Needs { name: "ssh-config", ..RUN };

/// `b` if it's running; else what to run instead, with the exit code a script acts on.
pub fn running(b: Option<RemoteBox>, needs: &Needs) -> Result<RemoteBox, Failure> {
    let Needs { name, up, then } = needs;
    let Some(b) = b else {
        return Err(Failure::new(
            exit::BOX_STOPPED,
            format!("you have no box yet: {up} creates it{then}"),
        ));
    };
    let failure = match b.state.as_str() {
        "running" => return Ok(b),
        "stopped" => Failure::new(
            exit::BOX_STOPPED,
            format!(
                "your box stopped{}; {name} never starts it: {up} starts it{then}",
                super::status::stopped_why(&b)
            ),
        ),
        "stopping" => Failure::new(
            exit::BOX_STOPPED,
            format!("your box is stopping: {up} starts it again once it has stopped"),
        ),
        "parked" => Failure::new(
            exit::BOX_STOPPED,
            format!(
                "your box is parked: {up} brings it back from its copy{then}, which takes some \
                 minutes"
            ),
        ),
        "parking" => Failure::new(
            exit::BOX_STOPPED,
            format!("your box is being parked: once that's done, {up} brings it back"),
        ),
        "creating" | "starting" | "replacing" => {
            Failure::from(format!("your box is on its way up: {up} waits for it{then}"))
        }
        "deleting" => Failure::from("your box is being deleted"),
        other => Failure::from(format!(
            "your box is {}, so {name} can't reach it: `taskman remote status` says more",
            untrusted::line(other)
        )),
    };
    Err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::replay;
    use crate::store;

    fn logged_in(name: &str) -> std::path::PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        dir
    }

    fn boxes(state: &str) -> String {
        serde_json::json!({"boxes": [{"id": "box_a1", "state": state}]}).to_string()
    }

    fn certificate() -> String {
        serde_json::json!({
            "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
            "certificate_expires_at": "2026-12-06T21:40:00Z",
            "address": "192.0.2.44", "port": 22, "ssh_user": "user_a",
            "host_keys": [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
            "deadline_at": "2026-12-06T21:40:00Z", "timer_failed": false
        })
        .to_string()
    }

    fn serve(answers: Vec<(u16, String)>) -> replay::Server {
        replay::serve_answers(answers.into_iter().map(|(s, b)| replay::Answer::new(s, b)).collect())
    }

    #[test]
    fn signs_the_key_then_runs_ssh_into_the_box() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("attach-ok");
        let server = serve(vec![(200, boxes("running")), (200, certificate())]);
        assert_eq!(attach(&Client::without_waits(&server.url), &dir, None).unwrap(), 0);
        let got = server.requests();
        assert_eq!(got[1].line, "POST /v1/boxes/box_a1/ssh-certificate HTTP/1.1");
        assert_eq!(got[1].header("authorization"), Some("Bearer secret_a"));
        let log = std::fs::read_to_string(bin.join("ssh.log")).unwrap();
        assert!(log.ends_with("taskman-box\nbash -lc 'taskman attach'\n"), "{log}");
        assert!(dir.join("known_hosts").exists() && dir.join("id_ed25519-cert.pub").exists());
        // ssh's failures, said in taskman's words.
        for (code, says) in [("255", "connection to the box ended"), ("127", "ended with code 127")]
        {
            std::fs::write(bin.join("ssh.exit"), code).unwrap();
            let server = serve(vec![(200, boxes("running")), (200, certificate())]);
            let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
            assert!(e.message.contains(says), "{}", e.message);
            assert_eq!(e.code, exit::FAILED);
        }
    }

    #[test]
    fn says_how_ssh_ended() {
        assert_eq!(ended_as(Ended::Code(0)).unwrap(), 0);
        let e = ended_as(Ended::Code(SSH_FAILED)).unwrap_err();
        assert!(e.message.contains("ended, or couldn't be made"), "{}", e.message);
        assert!(!e.message.contains("don't trust"), "ssh says that itself: {}", e.message);
        // A closed terminal has nobody to tell; another signal is named.
        assert_eq!(ended_as(Ended::HungUp).unwrap(), 128 + libc::SIGHUP);
        let e = ended_as(Ended::Signal(libc::SIGTERM)).unwrap_err();
        assert_eq!(e.message, format!("ssh was ended by signal {}", libc::SIGTERM));
    }

    #[test]
    fn a_stopped_box_says_why_it_stopped() {
        let _bin = ssh::stub_ssh();
        let dir = logged_in("attach-why");
        let iso = crate::app::test_support::iso(3600);
        let at = util::parse_ts(&iso).unwrap();
        let b = serde_json::json!({"boxes": [{"id": "box_a1", "state": "stopped",
            "last_stop": {"at": iso, "reason": "deadline"}}]});
        let server = serve(vec![(200, b.to_string())]);
        let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
        let when = super::super::status::local_at(at);
        assert!(
            e.message.contains(&format!("your box stopped at {when}: its deadline came; attach")),
            "{}",
            e.message
        );
    }

    #[test]
    fn never_starts_the_box() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("attach-stopped");
        for (state, code, says) in [
            ("stopped", exit::BOX_STOPPED, "`taskman remote up` starts it"),
            ("stopping", exit::BOX_STOPPED, "once it has stopped"),
            ("parked", exit::BOX_STOPPED, "`taskman remote up` brings it back from its copy"),
            ("parking", exit::BOX_STOPPED, "once that's done, `taskman remote up` brings it"),
            ("starting", exit::FAILED, "on its way up"),
            ("deleting", exit::FAILED, "being deleted"),
            ("hibernating\u{1b}[2J", exit::FAILED, "your box is hibernating"),
        ] {
            let server = serve(vec![(200, boxes(state))]);
            let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
            assert_eq!(e.code, code, "{state}");
            assert!(e.message.contains(says), "{state}: {}", e.message);
            assert!(!e.message.contains('\u{1b}'), "{state}: {}", e.message);
            assert_eq!(server.requests().len(), 1, "{state}");
        }
        let server = serve(vec![(200, r#"{"boxes": []}"#.into())]);
        let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
        assert_eq!(e.code, exit::BOX_STOPPED);
        assert!(e.message.contains("no box yet"), "{}", e.message);
        // Stopped between the two calls.
        let stopped = r#"{"code": "box_stopped", "detail": "The box is stopped."}"#;
        let server = serve(vec![(200, boxes("running")), (409, stopped.into())]);
        let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
        assert_eq!(e.code, exit::BOX_STOPPED);
        // Being deleted, or gone, between them.
        for (status, code, detail) in [
            (409, "box_deleting", "The box is on its way out."),
            (404, "not_found", "No such box."),
        ] {
            let body = format!(r#"{{"code": "{code}", "detail": "{detail}"}}"#);
            let server = serve(vec![(200, boxes("running")), (status, body)]);
            let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (exit::FAILED, detail));
        }
        assert!(!bin.join("ssh.log").exists());
    }

    #[test]
    fn refuses_what_it_wont_put_in_a_path_or_a_config() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("attach-bad");
        let odd = r#"{"boxes": [{"id": "../account", "state": "running"}]}"#.to_string();
        let server = serve(vec![(200, odd)]);
        let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
        assert!(e.message.contains("box id"), "{}", e.message);
        assert_eq!(server.requests().len(), 1);
        let bad = certificate().replace("192.0.2.44", "192.0.2.44\\n  ProxyCommand sh");
        let server = serve(vec![(200, boxes("running")), (200, bad)]);
        let e = attach(&Client::without_waits(&server.url), &dir, None).unwrap_err();
        assert!(e.message.contains("an address for the box"), "{}", e.message);
        assert!(!dir.join("ssh_config").exists() && !bin.join("ssh.log").exists());
    }
}
