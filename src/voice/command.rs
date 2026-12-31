//! `taskman voice`: sets a box up, opens the user's microphone and speakers to it, and takes the
//! setup away. What each does is in `setup` and `open`; here are the arguments and who may.

use super::link::{Link, plain};
#[cfg(target_os = "macos")]
use super::mac::Mac as Here;
#[cfg(not(target_os = "macos"))]
use super::pulse::Pulse as Here;
use super::{open, setup};
use crate::{cli, events, remote, store};
use std::fs::File;
use std::io::IsTerminal;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const USAGE: &str = "Usage: taskman voice COMMAND BOX

Experimental: lends a remote box your computer's microphone and speakers over ssh, for /voice in Claude
Code or Codex there. BOX is what you'd type after `ssh`, options included. Turn it on first in
Settings, General.

  setup BOX   show what it writes on the box, ask, and write it. If the box lacks packages, show the
              command that installs them there, with sudo, and ask before running it
  open BOX    open the microphone and speakers to the box, until you press ctrl+c, 8 hours pass, the
              connection drops or the computer sleeps. While it's open, any program running as you
              on the box can listen, and so can the box's administrators. An agent can't run it
  remove BOX  delete what setup wrote. The packages stay";

const OPEN_FOR: Duration = Duration::from_secs(8 * 3600);

pub fn run(args: &[String]) -> i32 {
    cli::run("voice", USAGE, args, |args| match args {
        [command, words @ ..] if !words.is_empty() => voice(command, words),
        _ => Err(format!("say what to do, and with which box\n\n{USAGE}")),
    })
}

fn voice(command: &str, words: &[String]) -> Result<i32, String> {
    if !["setup", "open", "remove"].contains(&command) {
        return Err(format!("unknown command {command}\n\n{USAGE}"));
    }
    // Not for `remove`, or turning it off would leave no way to clean up.
    if command != "remove" && !store::load_config()?.voice {
        return Err("it's off. Turn on \"Voice on remote boxes\" in Settings, General".into());
    }
    if command == "open" && remote::by_agent() {
        return Err("an agent can't open the microphone. Run it in a terminal of your own".into());
    }
    if command != "remove" && !(remote::terminal() && std::io::stdout().is_terminal()) {
        return Err("it needs a terminal, to ask you and to show that it's open".into());
    }
    let place = Place::take(store::state_dir().join("voice"))?;
    match command {
        "setup" => {
            let (link, look) = Link::open("ssh", words, &place.dir)?;
            let agrees = &mut |question: &str| {
                // What was typed before the question isn't an answer to it: one runs sudo.
                // SAFETY: tcflush takes no memory, and stdin is a terminal (above).
                unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
                remote::ask(question) == Some(true)
            };
            setup::setup(&link, &look, words, agrees)
        }
        "remove" => {
            let (link, look) = Link::open("ssh", words, &place.dir)?;
            setup::remove(&link, &look)
        }
        _ => {
            // For once it's open: until then a signal ends the command at once, and the
            // microphone with it (`proc::stop_on_signals`).
            let asked = Arc::new(AtomicBool::new(false));
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                signal_hook::flag::register(signal, asked.clone()).map_err(|e| e.to_string())?;
            }
            let connect = || Link::open("ssh", words, &place.dir);
            open::open(Here, connect, &place.dir, OPEN_FOR, &asked)
        }
    }
}

/// The folder for the sockets and the log, held by one command at a time.
pub struct Place {
    pub dir: PathBuf,
    _lock: File,
}

impl Place {
    pub fn take(dir: PathBuf) -> Result<Self, String> {
        let why = |e: std::io::Error| format!("{}: {e}", dir.display());
        // Both would mean something else to ssh, and a socket's path has a limit, which ssh's
        // own has 17 characters less of.
        if !plain(&dir.to_string_lossy()) || dir.as_os_str().len() > 75 {
            return Err(format!(
                "{} can't hold its sockets: ssh takes only a short path of plain characters. Set \
                 XDG_STATE_HOME to another folder",
                dir.display()
            ));
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(why)?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("lock"))
            .map_err(why)?;
        if !events::flock(&lock, libc::LOCK_EX).map_err(why)? {
            return Err("it's already running in another window. Press ctrl+c there first".into());
        }
        // Left by one that was killed.
        for name in ["ssh", "sound"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        Ok(Self { dir, _lock: lock })
    }
}
