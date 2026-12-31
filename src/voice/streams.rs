//! The clients' streams, and the thread that moves sound between them and the devices. The
//! devices' callbacks only fill and empty their rings: everything that takes a lock or memory is
//! done here, on a thread that may be late by a few milliseconds without anyone hearing it.

use super::Log;
use super::device::{Change, Devices, Port};
use super::ring::{Reader, Writer};
use super::samples::{self, Frame, Limiter, Resampler, frame_len, frames, micros, seconds, span};
use pulseaudio::protocol::stream::BufferAttr;
use pulseaudio::protocol::{self as pulse, Command, SampleSpec};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How often sound is moved while a device is open.
const TURN: Duration = Duration::from_millis(5);
/// How much is kept ready for the speakers past what they take at once, in milliseconds: what the
/// sound thread may be late by.
const AHEAD: usize = 20;
/// The speakers stay open this long after the last stream: what they were given is still
/// sounding, and programs close a stream and open the next at once.
const LINGER: Duration = Duration::from_secs(2);

/// The most a client may leave unread. Recorded sound stops at less (`Rec::unread_limit`), so
/// only a client that asks and asks without reading the answers gets here, and it's cut off.
const MOST_UNREAD: usize = 5 << 20;
pub const MOST_UNREAD_SOUND: usize = 4 << 20;

pub fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Takes a lock whether or not a thread panicked with it: a stream left half changed sounds wrong
/// at worst, and the streams must still be there to be taken away.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What's waiting to be written to a client, which its own thread writes (`write_all`): nobody
/// else ever waits for a client to read.
pub struct Out {
    queue: Mutex<Queue>,
    more: Condvar,
    sock: UnixStream,
    pub version: u16,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Vec<u8>>,
    /// Of the messages, and of the one being written.
    bytes: usize,
    closed: bool,
}

impl Out {
    pub fn new(sock: UnixStream, version: u16) -> Self {
        Self { queue: Mutex::default(), more: Condvar::new(), sock, version }
    }

    pub fn send(&self, message: Vec<u8>) {
        let mut q = lock(&self.queue);
        if q.closed {
            return;
        }
        if q.bytes + message.len() > MOST_UNREAD {
            drop(q);
            return self.close();
        }
        q.bytes += message.len();
        q.messages.push_back(message);
        self.more.notify_one();
    }

    pub fn command(&self, command: &Command) {
        let mut b = Vec::new();
        if pulse::write_command_message(&mut b, u32::MAX, command, self.version).is_ok() {
            self.send(b);
        }
    }

    pub fn ack(&self, seq: u32) {
        let mut b = Vec::new();
        if pulse::write_ack_message(&mut b, seq).is_ok() {
            self.send(b);
        }
    }

    fn unread(&self) -> usize {
        lock(&self.queue).bytes
    }

    /// Ends the connection, which also ends the threads that read and write it.
    pub fn close(&self) {
        let mut q = lock(&self.queue);
        q.closed = true;
        q.messages.clear();
        let _ = self.sock.shutdown(Shutdown::Both);
        self.more.notify_all();
    }

    /// Writes what's sent, until the connection ends.
    pub fn write_all(&self) {
        let mut q = lock(&self.queue);
        while !q.closed {
            let Some(message) = q.messages.pop_front() else {
                q = self.more.wait(q).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            drop(q);
            let written = (&self.sock).write_all(&message);
            q = lock(&self.queue);
            q.bytes = q.bytes.saturating_sub(message.len());
            if written.is_err() {
                drop(q);
                return self.close();
            }
        }
    }
}

/// A resampler for the rate it was made for: a device opened again may have another.
#[derive(Default)]
struct Rate(Option<(u32, Resampler)>);

impl Rate {
    fn get(&mut self, device: u32, make: impl FnOnce() -> Resampler) -> &mut Resampler {
        if self.0.as_ref().is_some_and(|(rate, _)| *rate != device) {
            self.0 = None;
        }
        &mut self.0.get_or_insert_with(|| (device, make())).1
    }
}

/// A stream recording the microphone.
pub struct Rec {
    pub out: Arc<Out>,
    pub spec: SampleSpec,
    pub corked: bool,
    /// How many bytes the client gets at once.
    pub fragment: usize,
    /// How many bytes it was sent.
    pub sent: u64,
    dropped: u64,
    ready: Vec<u8>,
    rate: Rate,
}

impl Rec {
    pub fn new(out: Arc<Out>, spec: SampleSpec, corked: bool, fragment: usize) -> Self {
        let (ready, rate) = (Vec::new(), Rate::default());
        Self { out, spec, corked, fragment, sent: 0, dropped: 0, ready, rate }
    }

    pub fn cork(&mut self, cork: bool) {
        self.corked = cork;
        self.flush();
    }

    pub fn flush(&mut self) {
        self.rate = Rate::default();
        self.ready.clear();
    }

    /// About three seconds: past that new sound is lost, so that a link that was stuck doesn't
    /// come back with old sound.
    fn unread_limit(&self) -> usize {
        span(3000, &self.spec).min(MOST_UNREAD_SOUND)
    }

    fn feed(&mut self, channel: u32, mono: &[f32], rate: u32) {
        let resampler = self.rate.get(rate, || Resampler::new(rate, self.spec.sample_rate));
        for &v in mono {
            resampler.push([v, v]);
            while let Some([v, _]) = resampler.pull() {
                samples::encode(&self.spec, v, &mut self.ready);
            }
        }
        let whole = self.ready.len() / self.fragment * self.fragment;
        for piece in self.ready[..whole].chunks(self.fragment) {
            if self.out.unread() + piece.len() > self.unread_limit() {
                self.dropped += piece.len() as u64;
                continue;
            }
            let mut b = Vec::with_capacity(piece.len() + pulse::DESCRIPTOR_SIZE);
            if pulse::write_memblock(&mut b, channel, piece, 0).is_ok() {
                self.sent += piece.len() as u64;
                self.out.send(b);
            }
        }
        self.ready.drain(..whole);
    }
}

/// A stream playing on the speakers.
pub struct Play {
    pub out: Arc<Out>,
    pub channel: u32,
    pub spec: SampleSpec,
    pub attr: BufferAttr,
    pub corked: bool,
    pub playing: bool,
    /// Where the client writes and the speakers read, in bytes from the start.
    pub written: u64,
    pub read: u64,
    /// The bytes since it last began to play, and since it last ran dry.
    pub playing_for: u64,
    pub dry_for: u64,
    /// A `Drain` to answer once everything has played.
    drain: Option<u32>,
    /// What the client was asked for and hasn't sent yet; below nothing when it sent more, which
    /// it counts against what it's asked for next, as libpulse does.
    asked: i64,
    waiting: VecDeque<u8>,
    rate: Rate,
    /// It ran dry and nothing has been written since.
    dry: bool,
    ran_dry: u32,
}

impl Play {
    pub fn new(
        out: Arc<Out>,
        channel: u32,
        spec: SampleSpec,
        attr: BufferAttr,
        corked: bool,
    ) -> Self {
        Self {
            out,
            channel,
            spec,
            attr,
            corked,
            playing: false,
            written: 0,
            read: 0,
            playing_for: 0,
            dry_for: 0,
            drain: None,
            // The answer to its creation asks for this much.
            asked: attr.target_length.into(),
            waiting: VecDeque::new(),
            rate: Rate::default(),
            dry: false,
            ran_dry: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.waiting.len() < frame_len(&self.spec)
    }

    pub fn write(&mut self, data: &[u8]) {
        self.written += data.len() as u64;
        self.asked -= signed(data.len() as u64);
        self.waiting.extend(data);
        // More than it was told fits: the oldest goes, in whole frames.
        let over = self.waiting.len().saturating_sub(self.attr.max_length as usize);
        let over = over.next_multiple_of(frame_len(&self.spec)).min(self.waiting.len());
        self.waiting.drain(..over);
        self.read += over as u64;
        if self.dry && !self.is_empty() {
            self.dry = false;
            self.playing_for = 0;
            // As PulseAudio does; `start` says it for a stream that had stopped.
            if self.playing {
                self.out.command(&Command::Started(self.channel));
            }
        }
        self.start_if_full();
    }

    /// Stops until there's enough again, which there may be: with the buffer full the client
    /// writes nothing more to start it.
    pub fn stop(&mut self) {
        self.playing = false;
        self.start_if_full();
    }

    /// Changes the buffer, and with it how much is enough to start.
    pub fn set_attr(&mut self, attr: BufferAttr) {
        self.attr = attr;
        if self.dry && attr.pre_buffering > 0 {
            self.playing = false;
        }
        self.start_if_full();
    }

    /// What's there is enough for a client that waits for it to be played: it sends no more.
    fn start_if_full(&mut self) {
        if self.drain.is_some() || self.waiting.len() >= self.attr.pre_buffering as usize {
            self.start();
        }
    }

    /// Whether there's sound to play. With no `pre_buffering` it goes on playing while it's dry.
    pub fn is_sounding(&self) -> bool {
        self.playing && !self.dry
    }

    pub fn start(&mut self) {
        if !self.playing && !self.is_empty() {
            self.playing = true;
            self.playing_for = 0;
            self.out.command(&Command::Started(self.channel));
        }
    }

    pub fn flush(&mut self) {
        self.waiting.clear();
        self.read = self.written;
        self.rate = Rate::default();
        self.playing = false;
        self.drained();
        self.request();
    }

    pub fn drain(&mut self, seq: u32) {
        self.start();
        if let Some(earlier) = self.drain.replace(seq) {
            self.out.ack(earlier);
        }
        if self.is_empty() {
            self.drained();
        }
    }

    fn drained(&mut self) {
        if let Some(seq) = self.drain.take() {
            self.out.ack(seq);
            self.playing = false;
        }
    }

    /// Asks for what's missing up to the target, but for no less than the client's least.
    pub fn request(&mut self) {
        let have = signed(self.waiting.len() as u64) + self.asked;
        let missing = i64::from(self.attr.target_length) - have;
        if missing > 0 && missing >= self.attr.minimum_request_length.into() {
            let length = u32::try_from(missing).unwrap_or(u32::MAX);
            self.asked += i64::from(length);
            self.out.command(&Command::Request(pulse::Request { channel: self.channel, length }));
        }
    }

    /// Adds its sound to `mix`.
    fn mix(&mut self, mix: &mut [Frame], rate: u32) {
        let len = frame_len(&self.spec) as u64;
        if self.corked || !self.is_sounding() {
            self.dry_for += mix.len() as u64 * len;
            return;
        }
        let resampler = self.rate.get(rate, || Resampler::new(self.spec.sample_rate, rate));
        'mix: for to in mix {
            let frame = loop {
                if let Some(frame) = resampler.pull() {
                    break frame;
                }
                let Some(frame) = samples::decode(&self.spec, &mut self.waiting) else {
                    break 'mix;
                };
                self.read += len;
                self.playing_for += len;
                resampler.push(frame);
            };
            to[0] += frame[0];
            to[1] += frame[1];
        }
        if self.is_empty() {
            if self.drain.is_some() {
                self.drained();
            } else {
                self.dry = true;
                self.ran_dry += 1;
                self.dry_for = 0;
                self.playing = self.attr.pre_buffering == 0;
                let offset = signed(self.read);
                let channel = self.channel;
                self.out.command(&Command::Underflow(pulse::Underflow { channel, offset }));
            }
        }
        self.request();
    }
}

/// The streams by client and channel.
type Key = (u32, u32);

#[derive(Default)]
pub struct Streams {
    pub rec: BTreeMap<Key, Rec>,
    pub play: BTreeMap<Key, Play>,
    /// The server is closing: no stream runs again.
    pub closing: bool,
}

impl Streams {
    fn wanted(&self) -> (bool, bool) {
        let open = !self.closing;
        (
            open && self.rec.values().any(|r| !r.corked),
            open && self.play.values().any(|p| !p.corked),
        )
    }

    pub fn of(&self, client: u32) -> usize {
        self.rec.keys().chain(self.play.keys()).filter(|k| k.0 == client).count()
    }

    pub fn count(&self) -> usize {
        self.rec.len() + self.play.len()
    }
}

/// What the clients' threads and the sound thread share.
pub struct Shared {
    streams: Mutex<Streams>,
    changed: Condvar,
    /// How long sound takes from the microphone and to the speakers, in microseconds.
    pub heard_after: AtomicU64,
    pub played_after: AtomicU64,
    pub log: Log,
}

impl Shared {
    pub fn new(log: Log) -> Self {
        let (heard_after, played_after) = (AtomicU64::new(0), AtomicU64::new(0));
        let (streams, changed) = (Mutex::default(), Condvar::new());
        Self { streams, changed, heard_after, played_after, log }
    }

    pub fn streams(&self) -> MutexGuard<'_, Streams> {
        lock(&self.streams)
    }

    /// Wakes the sound thread, for a stream that came, went, or was corked or uncorked.
    pub fn changed(&self) {
        self.changed.notify_all();
    }

    pub fn end_rec(&self, who: &str, rec: &Rec) {
        let (sent, lost) = (seconds(rec.sent, &rec.spec), seconds(rec.dropped, &rec.spec));
        (self.log)(&format!("{who} recorded {sent:.1}s, {lost:.1}s of it lost"));
    }

    pub fn end_play(&self, who: &str, play: &Play) {
        let (played, dry) = (seconds(play.read, &play.spec), play.ran_dry);
        (self.log)(&format!("{who} played {played:.1}s, and ran dry {dry} times"));
    }

    /// Ends every stream there is.
    pub fn close(&self) {
        self.streams().closing = true;
        self.changed();
    }
}

/// The sound thread: opens and closes the devices as streams come and go, and moves the sound.
/// Returns once `Shared::close` was called and both devices are closed. If it panics, the devices
/// it holds are dropped with it, which closes them.
pub fn run<D: Devices>(shared: &Shared, devices: &Arc<D>) {
    let mut mic = Port::<Reader>::new("microphone");
    let mut speakers = Port::<Writer>::new("speakers");
    let (mut loud_in, mut loud_out) = (Limiter::new(), Limiter::new());
    let (mut mono, mut mix) = (Vec::new(), Vec::new());
    let mut last_played: Option<Instant> = None;
    loop {
        let mut streams = shared.streams();
        let (mut hear, mut play) = streams.wanted();
        while !hear && !play && mic.is_closed() && speakers.is_closed() {
            if streams.closing {
                return;
            }
            streams = shared.changed.wait(streams).unwrap_or_else(PoisonError::into_inner);
            (hear, play) = streams.wanted();
        }
        if play {
            last_played = Some(Instant::now());
        } else if !streams.closing && !speakers.is_closed() {
            play = last_played.is_some_and(|t| t.elapsed() < LINGER);
        }

        if let Some(mic) = mic.device() {
            mono.clear();
            while let Some(v) = mic.sound.pop() {
                mono.push(loud_in.frame([v, v])[0]);
            }
            shared.heard_after.store(mic.signs.latency.load(Ordering::Relaxed), Ordering::Relaxed);
            for ((_, channel), rec) in streams.rec.iter_mut().filter(|(_, r)| !r.corked) {
                rec.feed(*channel, &mono, mic.rate);
            }
        }
        if let Some(speakers) = speakers.device() {
            let ready = speakers.sound.len() / 2;
            let want = speakers.signs.most.load(Ordering::Relaxed) + frames(AHEAD, speakers.rate);
            let want = want.saturating_sub(ready).min(speakers.sound.room() / 2);
            mix.clear();
            mix.resize(want, [0.0; 2]);
            for play in streams.play.values_mut() {
                play.mix(&mut mix, speakers.rate);
            }
            for v in mix.iter().flat_map(|frame| loud_out.frame(*frame)) {
                speakers.sound.push(v);
            }
            let held = speakers.signs.latency.load(Ordering::Relaxed);
            let held = held + micros(ready + want, speakers.rate);
            shared.played_after.store(held, Ordering::Relaxed);
        }
        drop(streams);

        // How the device did, before it's gone.
        let heard = mic.device().map(|d| d.signs.short.load(Ordering::Relaxed));
        let short = speakers.device().map(|d| d.signs.short.load(Ordering::Relaxed));
        match mic.turn(hear, devices, D::microphone) {
            Change::None => {}
            Change::Note(what) => (shared.log)(&what),
            Change::Failed(why) => {
                (shared.log)(&why);
                for ((_, channel), rec) in std::mem::take(&mut shared.streams().rec) {
                    rec.out.command(&Command::RecordStreamKilled(channel));
                }
            }
        }
        if let (Some(lost), None) = (heard, mic.device()) {
            let loudest = std::mem::replace(&mut loud_in, Limiter::new()).loudest;
            (shared.log)(&format!("loudest heard {loudest:.3} of full scale, {lost} pieces lost"));
        }
        match speakers.turn(play, devices, D::speakers) {
            Change::None => {}
            Change::Note(what) => (shared.log)(&what),
            Change::Failed(why) => {
                (shared.log)(&why);
                for ((_, channel), play) in std::mem::take(&mut shared.streams().play) {
                    play.out.command(&Command::PlaybackStreamKilled(channel));
                }
            }
        }
        if let (Some(short), None) = (short, speakers.device()) {
            loud_out = Limiter::new();
            (shared.log)(&format!("the speakers ran short {short} times"));
        }
        std::thread::sleep(TURN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulseaudio::protocol::SampleFormat;

    const SPEC: SampleSpec =
        SampleSpec { format: SampleFormat::Float32Le, channels: 2, sample_rate: 48_000 };

    /// What a client was sent, with nobody writing it to the client.
    fn sent(out: &Out) -> Vec<Command> {
        let messages = std::mem::take(&mut lock(&out.queue).messages);
        let command = |m: Vec<u8>| {
            let mut body = std::io::Cursor::new(&m[pulse::DESCRIPTOR_SIZE..]);
            Command::read_tag_prefixed(&mut body, 32).unwrap().1
        };
        messages.into_iter().map(command).collect()
    }

    fn out() -> Arc<Out> {
        Arc::new(Out::new(UnixStream::pair().unwrap().0, 32))
    }

    /// A stream with a buffer of a hundred frames.
    fn play(pre_buffering: u32) -> Play {
        let attr = BufferAttr {
            max_length: 1600,
            target_length: 800,
            pre_buffering,
            minimum_request_length: 80,
            fragment_size: 0,
        };
        Play::new(out(), 0, SPEC, attr, false)
    }

    fn turn(play: &mut Play, frames: usize) -> usize {
        let mut mix = vec![[0.0; 2]; frames];
        play.mix(&mut mix, 48_000);
        mix.iter().filter(|frame| frame[0] != 0.0).count()
    }

    fn sound(frames: usize) -> Vec<u8> {
        [0.5f32.to_le_bytes(); 2].concat().repeat(frames)
    }

    #[test]
    fn running_dry_is_said_once_until_more_comes() {
        for before in [0, 800] {
            let mut play = play(before);
            for _ in 0..2 {
                play.write(&sound(100));
                assert!(play.is_sounding());
                assert_eq!((0..9).map(|_| turn(&mut play, 30)).sum::<usize>(), 100);
                let sent = sent(&play.out);
                let count = |what: &Command| sent.iter().filter(|c| c.tag() == what.tag()).count();
                assert_eq!(count(&Command::Started(0)), 1);
                let underflow = Command::Underflow(pulse::Underflow { channel: 0, offset: 0 });
                assert_eq!(count(&underflow), 1);
                assert!(!play.is_sounding() && play.dry_for > 0);
            }
            assert_eq!(play.ran_dry, 2);
        }
    }

    #[test]
    fn a_full_buffer_plays_when_what_is_enough_changes() {
        let mut play = play(800);
        play.write(&sound(100));
        play.stop();
        assert_eq!(turn(&mut play, 10), 10);
        play.stop();
        assert_eq!(turn(&mut play, 10), 0, "90 frames aren't enough");
        play.set_attr(BufferAttr { pre_buffering: 0, ..play.attr });
        assert_eq!(turn(&mut play, 100), 90);
        // Dry, and now it waits for enough.
        play.set_attr(BufferAttr { pre_buffering: 800, ..play.attr });
        play.write(&sound(50));
        assert_eq!(turn(&mut play, 10), 0);
        play.write(&sound(50));
        assert_eq!(turn(&mut play, 10), 10);
    }

    #[test]
    fn a_drain_is_answered_though_the_client_then_asks_to_wait_for_more() {
        let mut play = play(800);
        play.write(&sound(50));
        play.drain(7);
        play.stop();
        assert_eq!((0..9).map(|_| turn(&mut play, 10)).sum::<usize>(), 50);
        assert_eq!(play.drain, None);
        assert!(!play.playing);
    }

    #[test]
    fn a_client_that_sends_more_than_asked_gets_its_whole_buffer_back() {
        let mut play = play(800);
        // As libpulse counts: what it was asked for less what it sent.
        let mut may_send = 800;
        for _ in 0..5 {
            play.write(&sound(200));
            may_send -= 1600;
            while turn(&mut play, 10) > 0 {}
            for command in sent(&play.out) {
                if let Command::Request(asked) = command {
                    may_send += i64::from(asked.length);
                }
            }
            assert_eq!(may_send, 800);
        }
    }

    #[test]
    fn a_flush_asks_for_no_more_than_the_target() {
        let mut play = play(800);
        play.write(&sound(60));
        play.flush();
        let asked: Vec<_> = sent(&play.out);
        let request = Command::Request(pulse::Request { channel: 0, length: 480 });
        assert_eq!(asked, [request], "the other 40 frames were asked for already");
    }

    #[test]
    fn a_client_that_reads_no_sound_loses_what_is_past_three_seconds() {
        let out = out();
        let mut rec = Rec::new(out.clone(), SPEC, false, 3840);
        for _ in 0..1000 {
            rec.feed(0, &[0.5; 480], 48_000);
        }
        let second = 48_000 * 8;
        assert!(out.unread() <= 3 * second && rec.sent > 2 * second as u64, "{}", rec.sent);
        assert_eq!(rec.sent + rec.dropped, 10 * second as u64);
        assert!(!lock(&out.queue).closed, "it's late, and no more than that");
    }
}
