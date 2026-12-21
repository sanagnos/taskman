//! `taskman remote ssh-config`: what the user's own `ssh -F`, `scp` and port forwards need to reach
//! the running box: a fresh certificate and a config of the client's own, never `~/.ssh/config`.
//! It never starts the box. A person's counts as an attach, which moves the box's deadline; an
//! agent's leaves it alone, as `run` does.

use super::Failure;
use super::attach::{self, can_attach, deadline_stays, running, the_box};
use super::client::{self, Client};
use super::run::{Asks, left_alone};
use super::ssh::{self, HOST, Target};
use super::status::{local_at, session};
use crate::resume::quote;
use crate::{cli, util};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

const ASKS: Asks = Asks { needs: attach::SSH_CONFIG, undone: "nothing was written" };

/// Writes the config and says how to use it: the file's path, then an example each for ssh, scp
/// and a port forward, on stdout, for a script; the rest on stderr.
pub fn ssh_config(client: &Client, dir: &Path, by_agent: bool) -> Result<i32, Failure> {
    // First, so that the certificate can only be for this key or one made since.
    let key = ssh::key_now(dir);
    let session = session(client, dir)?;
    let c = if by_agent {
        left_alone(&session, dir, &ASKS)?
    } else {
        let by = Some(Instant::now() + client::BRIEF);
        let b = running(the_box(&session, by)?, &ASKS.needs)?;
        // Before the call that moves the deadline.
        can_attach(dir)?;
        attach::certificate(&session, &b)?
    };
    let config = ssh::write_plain(dir, &Target::read(&c)?, key.as_deref())?;
    match deadline_stays(&c) {
        Some(w) => say(&w),
        None if by_agent => {}
        None => say(&moved(c.deadline_at.as_deref().and_then(util::parse_ts))),
    }
    say("The box's ssh config, then an example each for ssh, scp and a port forward:");
    for line in examples(&config) {
        cli::out!("{line}");
    }
    say(&works_until(c.certificate_expires_at.as_deref().and_then(util::parse_ts)));
    say(IDLE);
    Ok(0)
}

/// The config's path, then the commands, each ready to paste in a shell.
fn examples(config: &Path) -> [String; 4] {
    let path = config.display().to_string();
    let f = quote(&path);
    [
        path,
        format!("ssh -F {f} {HOST}"),
        format!("scp -F {f} notes.txt {HOST}:"),
        // ExitOnForwardFailure: a port taken here would leave an ssh that forwards nothing.
        // 127.0.0.1, not localhost, which with IPv6 is two addresses, one of them enough for ssh.
        format!(
            "ssh -F {f} -N -o ExitOnForwardFailure=yes -L 127.0.0.1:8080:localhost:8080 {HOST}"
        ),
    ]
}

/// That a person's run moved the box's deadline, to `to`.
fn moved(to: Option<i64>) -> String {
    let to = to.map(|t| format!(", to {}", local_at(t))).unwrap_or_default();
    format!("This moved your box's deadline{to}, as an attach does.")
}

/// How long the config works, to `until`, and what to do then: plain ssh renews nothing.
fn works_until(until: Option<i64>) -> String {
    let until = match until {
        Some(t) => format!("New connections work until {}", local_at(t)),
        None => "New connections work until the certificate expires (the service didn't say when)"
            .into(),
    };
    format!(
        "{until}. After that, or once the box has a new address or this PC is on another network, \
         run `taskman remote ssh-config` again: ssh by itself renews nothing."
    )
}

/// What keeps the box on, and what doesn't.
const IDLE: &str = "An open port forward, or a shell nobody types in, doesn't count as activity, so \
the box can stop as idle. `taskman-box-idle keep 3h`, run on the box, holds that off (whole hours or \
minutes, such as 90m), but not the box's deadline: it still stops then.";

/// Says `line` on stderr, a terminal that may have gone.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::remote::exit;
    use crate::replay::{self, Answer};
    use crate::store;
    use serde_json::json;
    use std::path::PathBuf;

    fn logged_in(name: &str) -> PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        dir
    }

    const DEADLINE: &str = "2026-12-06T21:40:00Z";
    const LATER: &str = "2026-12-07T05:15:00Z";

    fn boxes(state: &str) -> Answer {
        let b = json!({"id": "box_a1", "state": state, "deadline_at": DEADLINE});
        Answer::new(200, json!({ "boxes": [b] }).to_string())
    }

    fn signed(address: &str, deadline: &str) -> Answer {
        let c = json!({
            "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
            "certificate_expires_at": deadline, "address": address, "port": 22,
            "ssh_user": "user_a", "deadline_at": deadline, "timer_failed": false,
            "host_keys": [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
        });
        Answer::new(200, c.to_string())
    }

    fn ran(
        dir: &Path,
        answers: Vec<Answer>,
        by_agent: bool,
    ) -> (Result<i32, Failure>, Vec<replay::Request>) {
        let server = replay::serve_answers(answers);
        let result = ssh_config(&Client::without_waits(&server.url), dir, by_agent);
        (result, server.requests())
    }

    #[test]
    fn a_persons_moves_the_deadline_and_an_agents_doesnt() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("ssh-config-ok");
        let (result, got) = ran(&dir, vec![boxes("running"), signed("192.0.2.44", LATER)], false);
        assert_eq!(result.unwrap(), 0);
        assert_eq!(got[1].line, "POST /v1/boxes/box_a1/ssh-certificate HTTP/1.1");
        assert_eq!(got[1].body, "");
        let config = std::fs::read_to_string(dir.join("box_ssh_config")).unwrap();
        assert!(config.contains("  HostName 192.0.2.44\n"), "{config}");
        // An agent's asks for it to stay, and takes nothing from a service that moves it.
        let (result, got) = ran(&dir, vec![boxes("running"), signed("192.0.2.11", DEADLINE)], true);
        assert_eq!(result.unwrap(), 0);
        assert_eq!(got[1].json(), json!({"extend_deadline": false}));
        let written = std::fs::read_to_string(dir.join("box_ssh_config")).unwrap();
        assert!(written.contains("  HostName 192.0.2.11\n"), "{written}");
        let moving = (0..3).flat_map(|_| [boxes("running"), signed("192.0.2.12", LATER)]);
        let e = ran(&dir, moving.collect(), true).0.unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(
            e.message.ends_with("too old for `taskman remote ssh-config`, so nothing was written"),
            "{}",
            e.message
        );
        assert_eq!(std::fs::read_to_string(dir.join("box_ssh_config")).unwrap(), written);
        // ssh is the user's to run.
        assert!(!bin.join("ssh.log").exists());
    }

    #[test]
    fn never_starts_the_box_nor_writes_what_it_cant_check() {
        let _bin = ssh::stub_ssh();
        let dir = logged_in("ssh-config-stopped");
        for by_agent in [false, true] {
            for (answer, says) in [
                (boxes("stopped"), "ssh-config never starts it: `taskman remote up --no-attach`"),
                (Answer::new(200, r#"{"boxes": []}"#), "you have no box yet"),
            ] {
                let (result, got) = ran(&dir, vec![answer], by_agent);
                let e = result.unwrap_err();
                assert_eq!((e.code, got.len()), (exit::BOX_STOPPED, 1));
                assert!(e.message.contains(says), "{}", e.message);
            }
            let bad = signed("192.0.2.44\n  ProxyCommand sh", DEADLINE);
            let e = ran(&dir, vec![boxes("running"), bad], by_agent).0.unwrap_err();
            assert!(e.message.contains("an address for the box"), "{}", e.message);
        }
        // Nothing to sign in with: said before the call that moves the deadline.
        std::fs::remove_file(dir.join("id_ed25519")).unwrap();
        let (result, got) = ran(&dir, vec![boxes("running")], false);
        assert!(result.unwrap_err().message.contains("ssh key is gone"));
        assert_eq!(got.len(), 1);
        assert!(!dir.join("box_ssh_config").exists());
    }

    #[test]
    fn the_examples_can_be_pasted_whatever_the_folder() {
        let [path, ssh, scp, forward] = examples(Path::new("/home/a b/it's/box_ssh_config"));
        assert_eq!(path, "/home/a b/it's/box_ssh_config");
        let f = r"'/home/a b/it'\''s/box_ssh_config'";
        assert_eq!(ssh, format!("ssh -F {f} taskman-box"));
        assert_eq!(scp, format!("scp -F {f} notes.txt taskman-box:"));
        assert_eq!(
            forward,
            format!(
                "ssh -F {f} -N -o ExitOnForwardFailure=yes -L 127.0.0.1:8080:localhost:8080 \
                 taskman-box"
            )
        );
        assert_eq!(moved(None), "This moved your box's deadline, as an attach does.");
        // With no time from the service, it says so rather than leave it out.
        assert!(works_until(None).contains("the service didn't say when"));
        let at = util::parse_ts(DEADLINE).unwrap();
        assert!(
            works_until(Some(at))
                .starts_with(&format!("New connections work until {}.", local_at(at)))
        );
    }
}
