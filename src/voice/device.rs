//! The microphone and the speakers, behind a trait: the Mac's (`mac`), those of Linux and WSL
//! (`pulse`), and the tests' made-up ones.
//! A device is open only while a stream runs, so the system's microphone mark is lit only then.

use super::ring::{Reader, Writer};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// Where the sound comes from and goes to. Opening may take a while: it's done on a thread.
pub trait Devices: Send + Sync + 'static {
    fn microphone(&self) -> Result<Device<Reader>, String>;
    fn speakers(&self) -> Result<Device<Writer>, String>;
}

/// An open device; dropping it closes it. `sound` is the sound thread's end of the ring whose
/// other end the device's callback has: one channel for the microphone, two for the speakers.
pub struct Device<S> {
    pub rate: u32,
    pub sound: S,
    pub signs: Arc<Signs>,
    /// What keeps the device open.
    pub _open: Box<dyn Any + Send>,
}

/// What a device's callback says besides the sound. Atomics, as a callback must never wait.
#[derive(Default)]
pub struct Signs {
    /// How often the callback ran, which stops when the device has gone without a word.
    calls: AtomicUsize,
    /// The most frames the speakers asked for at once.
    pub most: AtomicUsize,
    /// How often the ring was full (the microphone's) or empty (the speakers').
    pub short: AtomicUsize,
    /// How long the device itself holds sound, in microseconds.
    pub latency: AtomicU64,
    /// It said that it has gone, or must be opened again.
    pub gone: AtomicBool,
}

impl Signs {
    /// The start of each callback.
    pub fn called(&self, latency: Duration) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let latency = u64::try_from(latency.as_micros()).unwrap_or(0);
        self.latency.store(latency, Ordering::Relaxed);
    }
}

/// No callback for this long, and the device has gone.
const SILENT: Duration = Duration::from_secs(3);
/// A device that goes this soon after opening isn't opened again: it would go on and on.
const SETTLED: Duration = Duration::from_secs(1);

/// One of the two devices as the sound thread keeps it. Opening and closing are done on a thread,
/// as either can take a tenth of a second, in which the other device would run dry.
pub struct Port<S> {
    name: &'static str,
    state: State<S>,
}

enum State<S> {
    Closed,
    Opening(Receiver<Result<Device<S>, String>>),
    Open { device: Device<S>, since: Instant, calls: usize, called: Instant },
    Closing(Receiver<()>),
}

/// What changed in a turn of `Port::turn`.
pub enum Change {
    None,
    Note(String),
    /// It didn't open, or went at once: its streams can't go on.
    Failed(String),
}

impl<S: Send + 'static> Port<S> {
    pub fn new(name: &'static str) -> Self {
        Self { name, state: State::Closed }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self.state, State::Closed)
    }

    pub fn device(&mut self) -> Option<&mut Device<S>> {
        match &mut self.state {
            State::Open { device, .. } => Some(device),
            _ => None,
        }
    }

    /// Moves it towards open or closed, never waiting.
    pub fn turn<D: Devices>(
        &mut self,
        wanted: bool,
        devices: &Arc<D>,
        open: fn(&D) -> Result<Device<S>, String>,
    ) -> Change {
        let name = self.name;
        match &mut self.state {
            State::Closed if wanted => {
                let (tx, rx) = channel();
                let devices = devices.clone();
                std::thread::spawn(move || {
                    // Nobody may be left to take it: then it's dropped here, which closes it.
                    let _ = tx.send(open(&devices));
                });
                self.state = State::Opening(rx);
                Change::None
            }
            State::Closed => Change::None,
            State::Opening(rx) => {
                let opened = match rx.try_recv() {
                    Ok(opened) => opened,
                    Err(TryRecvError::Empty) => return Change::None,
                    Err(TryRecvError::Disconnected) => Err("opening it failed".into()),
                };
                match opened {
                    Ok(device) => {
                        let now = Instant::now();
                        self.state = State::Open { device, since: now, calls: 0, called: now };
                        Change::Note(format!("{name} open"))
                    }
                    Err(e) => {
                        self.state = State::Closed;
                        Change::Failed(format!("{name} didn't open: {e}"))
                    }
                }
            }
            State::Open { device, since, calls, called } => {
                let now = device.signs.calls.load(Ordering::Relaxed);
                if *calls != now {
                    (*calls, *called) = (now, Instant::now());
                }
                let gone = device.signs.gone.load(Ordering::Relaxed) || called.elapsed() > SILENT;
                if wanted && !gone {
                    return Change::None;
                }
                let brief = since.elapsed() < SETTLED;
                self.close();
                match (gone, brief) {
                    (true, true) => Change::Failed(format!("{name} stopped as soon as it opened")),
                    (true, false) => Change::Note(format!("{name} went away")),
                    (false, _) => Change::None,
                }
            }
            State::Closing(rx) => match rx.try_recv() {
                Err(TryRecvError::Empty) => Change::None,
                _ => {
                    self.state = State::Closed;
                    Change::Note(format!("{name} closed"))
                }
            },
        }
    }

    fn close(&mut self) {
        let (tx, rx) = channel();
        if let State::Open { device, .. } = std::mem::replace(&mut self.state, State::Closing(rx)) {
            std::thread::spawn(move || {
                drop(device);
                let _ = tx.send(());
            });
        }
    }
}
