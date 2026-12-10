//! The quit dialog's `d` in the service's taskman: detaches the terminal that pressed it, and only
//! that one, while every other terminal attached stays and taskman runs on.
//!
//! taskman reads keys from its pane, which doesn't say which of the attached terminals (tmux's
//! clients) sent them, and a bare `detach-client` guesses: it takes the client last active, which
//! any other terminal becomes by moving its mouse over the window (taskman asks for every motion,
//! and tmux asks each attached terminal for it). A key binding knows: its commands run as the
//! client that pressed the key, as tmux's own `prefix d` does. So while the dialog is open, `d` is
//! bound in tmux's root table to note the presser's name on the pane it was sent to and then send
//! the `d` on; taskman, reading the `d`, detaches the client noted on its own pane.
//!
//! The steps run in order on one thread of their own (`step`), off the UI thread, each a call to
//! tmux on the service's socket by its path (`-S`), from the pane's `TMUX`.

use std::path::PathBuf;
use std::sync::mpsc;

/// The pane option the binding notes the presser's client name in.
const PRESSER: &str = "@taskman-detach";

/// The quit dialog's key that detaches, as taskman and tmux both name it.
pub const KEY: char = 'd';

/// A step of the detach key, as the quit dialog opens and closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The dialog opened: bind the key.
    Arm,
    /// The dialog closed another way: unbind it.
    Disarm,
    /// The dialog's `d`: unbind it and detach the client that pressed it.
    Detach,
}

/// Runs `step` on the detach thread, after any step before it: a `Detach` that came before the
/// `Arm` it follows had bound the key would leave it bound.
pub fn step(step: Step) {
    static STEPS: std::sync::OnceLock<std::sync::Mutex<mpsc::Sender<Step>>> =
        std::sync::OnceLock::new();
    let steps = STEPS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for step in rx {
                run(step);
            }
        });
        std::sync::Mutex::new(tx)
    });
    let _ = steps.lock().map(|tx| tx.send(step));
}

/// Runs `step` now, waiting for tmux, as taskman quits with the dialog open.
pub fn run(step: Step) {
    let Some((socket, pane)) = here() else { return };
    let run = |args: &[String]| {
        let out = crate::proc::run(&mut super::tmux_on(&socket, &strs(args)), super::CALL).ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if step == Step::Detach {
        test_wait();
    }
    let presser = if step == Step::Detach {
        run(&words(&["show-options", "-pqv", "-t", &pane, PRESSER])).filter(|p| !p.is_empty())
    } else {
        None
    };
    run(&commands(step, &pane, presser.as_deref()));
}

/// tests/service.rs: the detach waits up to 10 seconds for the file `TASKMAN_TEST_DETACH_WAITS`
/// names, so another terminal can be active between the key and the detach, as a guess would
/// take for the presser. Debug builds only.
fn test_wait() {
    let Some(file) = super::test_var("TASKMAN_TEST_DETACH_WAITS") else { return };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !std::path::Path::new(&file).exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The tmux commands for `step`, on taskman's pane `pane`; for `Detach`, the client noted as the
/// presser, if one was.
fn commands(step: Step, pane: &str, presser: Option<&str>) -> Vec<String> {
    let key = KEY.to_string();
    // The note goes first, so one left by an earlier opening can't be taken for this one's.
    let mut args = words(&["set-option", "-pu", "-t", pane, PRESSER, ";"]);
    match step {
        // Each command as the client that pressed the key, on the pane it was sent to. `\;`
        // keeps the `;` for the binding rather than ending `bind-key`.
        Step::Arm => args.extend(words(&[
            "bind-key",
            "-n",
            &key,
            "set-option",
            "-pF",
            PRESSER,
            "#{client_name}",
            "\\;",
            "send-keys",
            &key,
        ])),
        Step::Disarm => args.extend(words(&["unbind-key", "-qn", &key])),
        Step::Detach => {
            // `detach-client` last: it ends the commands after it.
            args.extend(words(&["unbind-key", "-qn", &key, ";", "detach-client"]));
            // No note: the `d` came before the binding was made, just as the dialog opened. Then
            // tmux's guess (the client last active, which pressing the key made the presser) is
            // what's left, and right unless another terminal was active since.
            if let Some(presser) = presser {
                args.extend(words(&["-t", presser]));
            }
        }
    }
    args
}

fn words(w: &[&str]) -> Vec<String> {
    w.iter().map(|w| w.to_string()).collect()
}

fn strs(w: &[String]) -> Vec<&str> {
    w.iter().map(String::as_str).collect()
}

/// The service's socket and taskman's pane, from the pane's `TMUX` and `TMUX_PANE`.
fn here() -> Option<(PathBuf, String)> {
    let socket = socket_of(&std::env::var("TMUX").ok()?)?;
    let pane = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty())?;
    Some((socket, pane))
}

/// The socket's path in a `TMUX` value: socket, server pid, session, the socket's path possibly
/// holding a comma.
fn socket_of(tmux: &str) -> Option<PathBuf> {
    let socket = tmux.rsplitn(3, ',').nth(2)?;
    (!socket.is_empty()).then(|| PathBuf::from(socket))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While the dialog is open, `d` notes its presser and goes on to the pane; the dialog's `d`
    /// detaches the client noted, or the one tmux takes for it without a note.
    #[test]
    fn the_steps_commands() {
        let line = |step, presser| commands(step, "%0", presser).join(" ");
        let forget = "set-option -pu -t %0 @taskman-detach ;";
        assert_eq!(
            line(Step::Arm, None),
            format!(
                "{forget} bind-key -n d set-option -pF @taskman-detach #{{client_name}} \\; \
                 send-keys d"
            )
        );
        assert_eq!(line(Step::Disarm, None), format!("{forget} unbind-key -qn d"));
        assert_eq!(
            line(Step::Detach, Some("/dev/pts/3")),
            format!("{forget} unbind-key -qn d ; detach-client -t /dev/pts/3")
        );
        assert_eq!(line(Step::Detach, None), format!("{forget} unbind-key -qn d ; detach-client"));
    }

    #[test]
    fn the_socket_is_tmuxs_first_part() {
        assert_eq!(
            socket_of("/tmp/tmux-1000/taskman,123,0"),
            Some("/tmp/tmux-1000/taskman".into())
        );
        assert_eq!(socket_of("/tmp/a,b/taskman,123,0"), Some("/tmp/a,b/taskman".into()));
        assert_eq!(socket_of("123,0"), None);
        assert_eq!(socket_of(",123,0"), None);
    }
}
