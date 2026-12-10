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

/// A step of the detach key, as the quit dialog opens and closes, or a question for its tip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The dialog opened: bind the key.
    Arm,
    /// The dialog closed another way: unbind it.
    Disarm,
    /// The dialog's `d`: unbind it and detach the client that pressed it.
    Detach,
    /// Taskman's window changed size: is a terminal attached? A new size can come with none
    /// (a tmux.conf's hook, say), and the focus an attach brings can be read late.
    Attached,
}

/// Told whether a step did what it's for (`Detach`: a client detached; `Attached`: one is).
pub type Done = Box<dyn FnOnce(bool) + Send>;

/// Whether this taskman can detach: it runs in the service's tmux, as the pane's `TMUX` and
/// `TMUX_PANE` say. Never a tmux of the user's own, should `--service-pane` be run by hand in one.
pub fn available() -> bool {
    here().is_some()
}

/// Runs `step` on the detach thread, then `done`. The steps go in order: one overtaking the one
/// before it (an `Arm` landing after its `Detach`) would leave `d` bound.
pub fn step(step: Step, done: Done) {
    type Steps = std::sync::Mutex<mpsc::Sender<(Step, Done)>>;
    static STEPS: std::sync::OnceLock<Steps> = std::sync::OnceLock::new();
    let steps = STEPS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(Step, Done)>();
        std::thread::spawn(move || {
            for (step, done) in rx {
                done(run(step));
            }
        });
        std::sync::Mutex::new(tx)
    });
    let _ = steps.lock().map(|tx| tx.send((step, done)));
}

/// Runs `step`, waiting for tmux; whether it did what it's for.
fn run(step: Step) -> bool {
    let Some((socket, pane)) = here() else { return false };
    let call = |args: Vec<String>| {
        let out = crate::proc::run(&mut super::tmux_on(&socket, &strs(&args)), super::CALL).ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    match step {
        Step::Arm => call(arm(&pane)).is_some(),
        Step::Disarm => call(disarm(&pane)).is_some(),
        Step::Detach => {
            test_wait();
            let presser = call(take_note(&pane)).filter(|p| !p.is_empty());
            call(detach(&pane, presser.as_deref())).is_some()
        }
        Step::Attached => call(words(&["list-clients", "-t", &pane, "-F", "#{client_name}"]))
            .is_some_and(|clients| !clients.is_empty()),
    }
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

/// Binds `d`, after forgetting any note an earlier opening left on taskman's pane `pane`. The
/// binding's commands run as the client that pressed the key, on the pane it was sent to: noting
/// its name there, then sending the `d` on. `\;` keeps the `;` for the binding rather than
/// ending `bind-key`.
fn arm(pane: &str) -> Vec<String> {
    let key = KEY.to_string();
    let note = ["set-option", "-pF", PRESSER, "#{client_name}", "\\;", "send-keys", &key];
    let mut args = forget(pane);
    args.extend(words(&["bind-key", "-n", &key]));
    args.extend(words(&note));
    args
}

fn disarm(pane: &str) -> Vec<String> {
    let mut args = forget(pane);
    args.extend(words(&["unbind-key", "-qn", &KEY.to_string()]));
    args
}

/// Unbinds `d` and reads the note in one call, so no `d` from another terminal can change it once
/// it's read.
fn take_note(pane: &str) -> Vec<String> {
    words(&[
        "unbind-key",
        "-qn",
        &KEY.to_string(),
        ";",
        "show-options",
        "-pqv",
        "-t",
        pane,
        PRESSER,
    ])
}

/// Detaches `presser`. With no note, the `d` came before the binding was made, just as the dialog
/// opened: then tmux's guess (the client last active, which pressing the key made the presser) is
/// what's left, and right unless another terminal was active since.
fn detach(pane: &str, presser: Option<&str>) -> Vec<String> {
    let mut args = forget(pane);
    // `detach-client` last: it ends the commands after it.
    args.push("detach-client".into());
    if let Some(presser) = presser {
        args.extend(words(&["-t", presser]));
    }
    args
}

fn forget(pane: &str) -> Vec<String> {
    words(&["set-option", "-pu", "-t", pane, PRESSER, ";"])
}

fn words(w: &[&str]) -> Vec<String> {
    w.iter().map(|w| w.to_string()).collect()
}

fn strs(w: &[String]) -> Vec<&str> {
    w.iter().map(String::as_str).collect()
}

/// The service's socket and taskman's pane, from the pane's `TMUX`, when it names the service's
/// server (`service::inside_service`), and `TMUX_PANE`.
fn here() -> Option<(PathBuf, String)> {
    let tmux = std::env::var("TMUX").ok()?;
    // SAFETY: getuid reads no memory and can't fail.
    let socket = super::service_socket(&tmux, unsafe { libc::getuid() })?.to_path_buf();
    let pane = std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty())?;
    Some((socket, pane))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While the dialog is open, `d` notes its presser and goes on to the pane; the dialog's `d`
    /// unbinds it and reads the note at once, then detaches the client noted, or the one tmux
    /// takes for it without a note.
    #[test]
    fn the_steps_commands() {
        let line = |args: Vec<String>| args.join(" ");
        let forget = "set-option -pu -t %0 @taskman-detach ;";
        assert_eq!(
            line(arm("%0")),
            format!(
                "{forget} bind-key -n d set-option -pF @taskman-detach #{{client_name}} \\; \
                 send-keys d"
            )
        );
        assert_eq!(line(disarm("%0")), format!("{forget} unbind-key -qn d"));
        assert_eq!(
            line(take_note("%0")),
            "unbind-key -qn d ; show-options -pqv -t %0 @taskman-detach"
        );
        assert_eq!(
            line(detach("%0", Some("/dev/pts/3"))),
            format!("{forget} detach-client -t /dev/pts/3")
        );
        assert_eq!(line(detach("%0", None)), format!("{forget} detach-client"));
    }
}
