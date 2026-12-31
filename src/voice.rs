//! Voice on a remote box: a small stand-in for a PulseAudio server that runs on the
//! user's computer and lends its microphone and speakers to the programs on the box, which reach
//! its socket over ssh. It offers one microphone and one speaker and nothing else, to clients that
//! have the key.
//!
//! The process that runs it holds the microphone. It's a command of its own (`command`), never the
//! TUI: then the microphone closes when that process ends, however it ends, and a fault here
//! can't reach the TUI.
//!
//! `server` speaks the protocol, `streams` has the clients' streams and the thread that moves
//! their sound, `device` is what a microphone and speakers are to it, `mac` the Mac's, and `pulse`
//! those of Linux and WSL.
//! `setup` writes what a box needs, and `open` runs the server and carries it there over `link`.

mod command;
mod device;
mod link;
#[cfg(target_os = "macos")]
mod mac;
mod open;
// The unit tests cover it on every system.
#[cfg(any(not(target_os = "macos"), test))]
mod pulse;
mod ring;
mod samples;
mod server;
mod setup;
mod streams;
#[cfg(test)]
mod tests;

pub use command::run;
use device::Devices;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What a client must show, made anew for each opening: PulseAudio's cookie, whose length is
/// fixed.
pub type Key = [u8; KEY_LEN];
pub const KEY_LEN: usize = 256;

/// Told what happens, a line at a time: for people, and safe to print, as names from the box are
/// cut to plain characters. Called with locks held, so it mustn't wait for long.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The most clients at once.
const MOST_CLIENTS: usize = 32;

pub struct Server {
    inner: Arc<Inner>,
    sound: JoinHandle<()>,
}

struct Inner {
    key: Key,
    shared: Arc<streams::Shared>,
    clients: AtomicUsize,
    next: AtomicU32,
}

impl Server {
    /// Starts it, with no client yet.
    pub fn start<D: Devices>(key: Key, devices: D, log: Log) -> Self {
        let shared = Arc::new(streams::Shared::new(log));
        let sound = {
            let (shared, devices) = (shared.clone(), Arc::new(devices));
            std::thread::spawn(move || streams::run(&shared, &devices))
        };
        let (clients, next) = (AtomicUsize::new(0), AtomicU32::new(1));
        Self { inner: Arc::new(Inner { key, shared, clients, next }), sound }
    }

    /// Takes clients from a new socket at `path`, in a folder that must be the user's alone.
    pub fn listen(&self, path: &Path) -> io::Result<()> {
        let folder = path.parent().unwrap_or(Path::new("."));
        if folder.metadata()?.permissions().mode() & 0o077 != 0 {
            let why = format!("others can reach {}, where the socket goes", folder.display());
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o600))?;
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                match sock {
                    Ok(sock) => Inner::serve(&inner, sock),
                    // Out of files, say: not to be tried again without a pause.
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        Ok(())
    }

    /// Whether it can still carry sound: not after a fault in the thread that does.
    pub fn is_running(&self) -> bool {
        !self.sound.is_finished()
    }

    /// Ends every stream and closes the devices, for a process that's about to end: clients aren't
    /// told, and the socket and its file stay. True once the devices are closed, which one that
    /// hangs may not be in time: then only the end of the process closes it.
    pub fn close(&self, within: Duration) -> bool {
        self.inner.shared.close();
        let until = Instant::now() + within;
        while !self.sound.is_finished() {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

impl Inner {
    fn serve(inner: &Arc<Self>, sock: UnixStream) {
        let log = inner.shared.log.clone();
        if inner.clients.fetch_add(1, Ordering::SeqCst) >= MOST_CLIENTS {
            inner.clients.fetch_sub(1, Ordering::SeqCst);
            return log("too many programs at once: one was turned away");
        }
        let counted = Counted(inner.clone());
        std::thread::spawn(move || {
            let inner = &counted.0;
            let id = inner.next.fetch_add(1, Ordering::SeqCst);
            if let Err(why) = server::client(id, sock, &inner.key, &inner.shared) {
                (inner.shared.log)(&format!("#{id} {why}"));
            }
        });
    }
}

/// One of the clients at once, until its thread ends, however it does.
struct Counted(Arc<Inner>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::SeqCst);
    }
}
