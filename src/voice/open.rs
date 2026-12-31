//! `taskman voice open`: this process holds the microphone, so it closes when this ends, however it
//! does. Everything is tried before it says it's open, and it says it's closed only once it is.

use super::device::Devices;
use super::link::{Link, Look, State, said_there};
use super::{KEY_LEN, Key, Log, Server};
use crate::cli::out;
use crate::{proc, store, util};
use pulseaudio::protocol::{self as pulse, Command, ProtocolError, PulseError};
use std::fs::File;
use std::io::{BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{TrySendError, sync_channel};
use std::time::{Duration, Instant};

/// How long the microphone may give nothing: macOS's question may be waiting for an answer.
const LISTEN: Duration = Duration::from_secs(30);

const CHECKING: &str = if cfg!(target_os = "macos") {
    "Checking the microphone. If macOS asks, allow it."
} else {
    "Checking the microphone. This can take half a minute."
};
const SILENT: &str = if cfg!(target_os = "macos") {
    "the microphone gives only silence. Allow it for your terminal in System Settings, Privacy & \
     Security, Microphone, and check that it isn't muted"
} else {
    "the microphone gives only silence. Check in the sound settings that it isn't muted and is the \
     one you use. On WSL, check that in Windows, and let desktop apps use the microphone in \
     Settings, Privacy & security, Microphone"
};

/// Records on the box with a wrong key, then with the right one: only then does the first's
/// failure mean that the key was refused.
const TRY: &str = r#"umask 077
cd "$HOME/.taskman-voice" || exit 1
hear() { timeout 10 arecord -q -d 1 -f S16_LE -r 16000 -c 1 /dev/null 2>&1; }
head -c 256 /dev/urandom > wrong
if (export PULSE_COOKIE="$PWD/wrong"; hear) > /dev/null; then echo let-in; fi
rm -f wrong
if why=$(hear); then echo heard; else echo "$why"; fi"#;

const OPEN: &str = "
OPEN. Until it closes, any program running as you on the box can use your microphone and speakers,
and so can the box's administrators. Use /voice there, in another window.

";

/// Why it closed.
#[derive(Debug, PartialEq)]
pub enum End {
    Asked,
    Time,
    Slept,
    /// Nothing can show that it's open: its terminal is gone.
    Unseen,
    Dropped,
    Fault,
}

pub fn open<D: Devices>(
    devices: D,
    connect: impl FnOnce() -> Result<(Link, Look), String>,
    dir: &Path,
    limit: Duration,
    asked: &AtomicBool,
) -> Result<i32, String> {
    out!("{CHECKING}");
    if !hears(&devices, LISTEN)? {
        return Err(SILENT.into());
    }
    out!("Connecting to the box.");
    let (mut link, look) = connect()?;
    look.others()?;
    if look.asoundrc == State::None || look.client == State::None {
        return Err("the box isn't set up: run `taskman voice setup` with it first".into());
    }
    if let Some(packages) = look.packages() {
        return Err(packages);
    }

    let key = random()?;
    let (socket, log) = (dir.join("sound"), dir.join("log"));
    let server = Server::start(key, devices, log_to(&log)?);
    let end = carry(&server, &mut link, &key, &look.home, &socket).map(|()| {
        let held = proc::hold("Closing.", "Ended at once.");
        (watch(&server, &mut link, limit, asked), held)
    });
    // The microphone first: the box may not answer.
    let closed = server.close(Duration::from_secs(2));
    let _ = std::fs::remove_file(&socket);
    drop(link);
    // For the log's last lines.
    std::thread::sleep(Duration::from_millis(50));
    if !closed {
        // Only the end of the process closes it, so a stopped terminal mustn't hold that up.
        std::thread::spawn(|| {
            out!("\r\x1b[KA sound device didn't close, so taskman ends to close it.");
        });
        std::thread::sleep(Duration::from_millis(500));
        std::process::exit(1);
    }
    let (end, held) = end?;
    let why = match end {
        End::Asked => String::new(),
        End::Time => format!(": its {} hours are up", limit.as_secs() / 3600),
        End::Slept => ": the computer slept".into(),
        End::Unseen => ": its window is gone".into(),
        End::Dropped => ": the connection to the box ended".into(),
        End::Fault => format!(": the sound server failed. Its log is {}", store::tilde(&log)),
    };
    out!("\r\x1b[KClosed{why}.");
    drop(held);
    Ok(i32::from(matches!(end, End::Dropped | End::Fault)))
}

/// Carries the server's socket to the box, and has a wrong key refused at both ends and the right
/// one work.
fn carry(
    server: &Server,
    link: &mut Link,
    key: &Key,
    home: &str,
    socket: &Path,
) -> Result<(), String> {
    server.listen(socket).map_err(|e| format!("couldn't make the socket: {e}"))?;
    if !refuses(socket, &random()?) {
        return Err("the sound server didn't refuse a wrong key, so nothing was opened".into());
    }
    out!("Trying it from the box.");
    link.carry(key, home, socket)?;
    let tried = link.run(TRY, "").map_err(|e| format!("couldn't try it from the box: {e}"))?;
    // A login may print before it.
    if tried.lines().any(|l| l == "let-in") {
        Err("the box got in with a wrong key".into())
    } else if tried.lines().last() == Some("heard") {
        Ok(())
    } else {
        Err(format!("the box can't record: {}", said_there(&tried)))
    }
}

/// Shows that it's open until something ends it. The terminal has a thread of its own: one that's
/// stopped (ctrl+s) must not keep the microphone open.
fn watch(server: &Server, link: &mut Link, limit: Duration, asked: &AtomicBool) -> End {
    let (show, shown) = sync_channel::<String>(1);
    let _ = show.try_send(OPEN.into());
    let ended = Arc::new(AtomicBool::new(false));
    let over = ended.clone();
    std::thread::spawn(move || {
        for line in shown {
            let mut to = std::io::stdout().lock();
            // One that waited for a stopped terminal would come after "Closed".
            if over.load(Ordering::SeqCst)
                || write!(to, "\r\x1b[K{line}").and_then(|()| to.flush()).is_err()
            {
                return;
            }
        }
    });
    let (awake, all) = (Instant::now(), with_sleep());
    loop {
        let open = with_sleep().saturating_sub(all);
        let shown = show.try_send(status(limit.saturating_sub(open)));
        let end = if asked.load(Ordering::SeqCst) {
            Some(End::Asked)
        } else if matches!(shown, Err(TrySendError::Disconnected(_))) {
            Some(End::Unseen)
        } else {
            why_end(open, awake.elapsed(), limit)
                .or_else(|| (!server.is_running()).then_some(End::Fault))
                .or_else(|| (!link.is_up()).then_some(End::Dropped))
        };
        if let Some(end) = end {
            ended.store(true, Ordering::SeqCst);
            return end;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn status(left: Duration) -> String {
    let s = left.as_secs();
    let left = format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    format!("● The microphone is open to the box · {left} left · ctrl+c closes it")
}

/// What the clocks say: `open` counts the time asleep and `awake` doesn't.
pub fn why_end(open: Duration, awake: Duration, limit: Duration) -> Option<End> {
    if open.saturating_sub(awake) > Duration::from_secs(2) {
        Some(End::Slept)
    } else {
        (open >= limit).then_some(End::Time)
    }
}

/// A clock that goes on while the computer sleeps, which `Instant` doesn't. On a Mac not
/// `CLOCK_MONOTONIC`, which there follows corrections of the time too.
fn with_sleep() -> Duration {
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
    #[cfg(not(target_os = "macos"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes only the timespec it's given, which is ours.
    unsafe { libc::clock_gettime(CLOCK, &raw mut now) };
    Duration::new(now.tv_sec.unsigned_abs(), u32::try_from(now.tv_nsec).unwrap_or(0))
}

/// Whether the microphone gives anything but zeros, which is all it gives when the system refuses it.
pub fn hears(devices: &impl Devices, patience: Duration) -> Result<bool, String> {
    let mut mic = devices.microphone().map_err(|e| format!("the microphone didn't open: {e}"))?;
    let start = Instant::now();
    while start.elapsed() < patience {
        while let Some(sample) = mic.sound.pop() {
            if sample != 0.0 {
                return Ok(true);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(false)
}

fn random() -> Result<[u8; KEY_LEN], String> {
    util::random_bytes().map_err(|e| format!("couldn't make a key: {e}"))
}

/// Whether the server refuses `wrong`. No answer isn't a refusal.
fn refuses(socket: &Path, wrong: &Key) -> bool {
    let auth = Command::Auth(pulse::AuthParams {
        version: 32,
        supports_shm: false,
        supports_memfd: false,
        cookie: wrong.to_vec(),
    });
    let answer = || {
        let mut sock = UnixStream::connect(socket)?;
        sock.set_read_timeout(Some(Duration::from_secs(10)))?;
        pulse::write_command_message(&mut sock, 1, &auth, 32)?;
        pulse::read_reply_message::<pulse::AuthReply>(&mut BufReader::new(sock), 32)
    };
    matches!(answer(), Err(ProtocolError::ServerError(PulseError::AccessDenied)))
}

/// The most lines a log gets: a program on the box can cause them without end.
const MOST_LINES: usize = 10_000;

/// Writes the server's log to a file from a thread of its own, as the server calls it with locks
/// held. Lines that come faster than they're written are lost, and counted.
pub fn log_to(path: &Path) -> Result<Log, String> {
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (to, lines) = sync_channel::<String>(256);
    let lost = Arc::new(AtomicUsize::new(0));
    let missed = lost.clone();
    std::thread::spawn(move || {
        for line in lines.into_iter().take(MOST_LINES) {
            let missed = missed.swap(0, Ordering::Relaxed);
            if missed > 0 {
                let _ = writeln!(file, "({missed} lines lost)");
            }
            let _ = writeln!(file, "{line}");
        }
    });
    let start = Instant::now();
    Ok(Arc::new(move |line| {
        let line = format!("{:9.3} {line}", start.elapsed().as_secs_f64());
        if to.try_send(line).is_err() {
            lost.fetch_add(1, Ordering::Relaxed);
        }
    }))
}
