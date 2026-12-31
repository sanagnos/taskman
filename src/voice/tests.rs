//! The whole server with made-up devices, driven by a client that speaks the protocol to it over
//! a pair of sockets. No test opens a real device.

mod commands;

use super::device::{Device, Devices, Signs};
use super::ring::{Reader, Writer, ring};
use super::streams::Shared;
use super::{Inner, KEY_LEN, Key, Log, Server, pulse as local};
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{self as pulse, Command, CommandReply, CommandTag, PulseError};
use pulseaudio::protocol::{SampleFormat, SampleSpec, TagStructReader};
use std::collections::VecDeque;
use std::io::{Cursor, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

const KEY: Key = [7; KEY_LEN];
const VERSION: u16 = 32;
const LONG: Duration = Duration::from_secs(20);

/// A microphone that hears `tone` and speakers that keep what they're given, at 48 kHz.
#[derive(Clone, Default)]
struct Fake(Arc<Made>);

#[derive(Default)]
struct Made {
    played: Mutex<Vec<f32>>,
    /// The microphones and speakers open now, and the microphones ever opened.
    mics: AtomicUsize,
    speakers: AtomicUsize,
    opened: AtomicUsize,
    /// The next microphone doesn't open.
    refuse: AtomicBool,
    /// The open microphone goes away, once; or every one does, as soon as it opens.
    go: AtomicBool,
    brief: AtomicBool,
    /// How many samples of the tone a microphone hears before silence; 0 is no end.
    only: AtomicUsize,
    /// The speakers take nothing for now.
    held: AtomicBool,
}

/// Sample `n` of a 440 Hz tone at half of full scale.
#[expect(clippy::cast_precision_loss, reason = "a few seconds of samples")]
fn tone(n: usize, rate: u32) -> f32 {
    (n as f32 * 440.0 / rate as f32 * std::f32::consts::TAU).sin() * 0.5
}

/// Calls `f` every 10 ms, as a device calls its callback, until it's dropped. On a busy machine it
/// may be late and then catch up, and so may the server: a test can go by which samples came and
/// in what order, never by when they did or the silence between them.
struct Ticking(Arc<AtomicBool>, Option<JoinHandle<()>>, Arc<Made>, fn(&Made) -> &AtomicUsize);

impl Ticking {
    fn new(
        made: &Arc<Made>,
        open: fn(&Made) -> &AtomicUsize,
        mut f: impl FnMut() + Send + 'static,
    ) -> Self {
        open(made).fetch_add(1, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut next = Instant::now();
            while !stopped.load(Ordering::SeqCst) {
                f();
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Self(stop, Some(thread), made.clone(), open)
    }
}

impl Drop for Ticking {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        self.1.take().unwrap().join().unwrap();
        (self.3)(&self.2).fetch_sub(1, Ordering::SeqCst);
    }
}

impl Devices for Fake {
    fn microphone(&self) -> Result<Device<Reader>, String> {
        if self.0.refuse.load(Ordering::SeqCst) {
            return Err("made up".into());
        }
        self.0.opened.fetch_add(1, Ordering::SeqCst);
        let (mut to, sound) = ring(1 << 15);
        let signs = Arc::new(Signs::default());
        let (said, made, mut n) = (signs.clone(), self.0.clone(), 0);
        let open = Ticking::new(
            &self.0,
            |m| &m.mics,
            move || {
                said.called(Duration::from_millis(10));
                if made.go.swap(false, Ordering::SeqCst) || made.brief.load(Ordering::SeqCst) {
                    said.gone.store(true, Ordering::SeqCst);
                }
                let only = made.only.load(Ordering::SeqCst);
                // No more than there's room for: nothing is lost if the server is late.
                for _ in 0..to.room().min(480) {
                    to.push(if only == 0 || n < only { tone(n, 48_000) } else { 0.0 });
                    n += 1;
                }
            },
        );
        Ok(Device { rate: 48_000, sound, signs, _open: Box::new(open) })
    }

    fn speakers(&self) -> Result<Device<Writer>, String> {
        let (sound, mut from) = ring(1 << 15);
        let signs = Arc::new(Signs::default());
        signs.most.store(480, Ordering::SeqCst);
        let (said, made) = (signs.clone(), self.0.clone());
        let open = Ticking::new(
            &self.0,
            |m| &m.speakers,
            move || {
                said.called(Duration::from_millis(10));
                if made.held.load(Ordering::SeqCst) {
                    return;
                }
                let mut played = made.played.lock().unwrap();
                for _ in 0..480 {
                    played.extend(from.pop_frame().unwrap_or_default());
                }
            },
        );
        Ok(Device { rate: 48_000, sound, signs, _open: Box::new(open) })
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < LONG, "still waiting: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct Setup {
    server: Server,
    fake: Fake,
    log: Arc<Mutex<Vec<String>>>,
}

impl Setup {
    fn new() -> Self {
        let (fake, log) = (Fake::default(), Arc::new(Mutex::new(Vec::new())));
        let lines = log.clone();
        let log_to: Log = Arc::new(move |line| lines.lock().unwrap().push(line.to_owned()));
        Self { server: Server::start(KEY, fake.clone(), log_to), fake, log }
    }

    fn shared(&self) -> &Shared {
        &self.server.inner.shared
    }

    /// A connection that has said nothing yet.
    fn connect(&self) -> Client {
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(LONG)).unwrap();
        Inner::serve(&self.server.inner, theirs);
        Client { sock: ours, seq: 0, events: VecDeque::new(), sound: Vec::new() }
    }

    fn client(&self) -> Client {
        let mut client = self.connect();
        client.auth(&KEY).unwrap();
        client
    }

    fn logged(&self, part: &str) -> bool {
        self.log.lock().unwrap().iter().any(|line| line.contains(part))
    }

    fn mics(&self) -> usize {
        self.fake.0.mics.load(Ordering::SeqCst)
    }
}

/// However a test ends, its server's devices close.
impl Drop for Setup {
    fn drop(&mut self) {
        let closed = self.server.close(LONG);
        if !std::thread::panicking() {
            assert!(closed && self.server.inner.shared.streams().closing);
            assert_eq!((self.mics(), self.fake.0.speakers.load(Ordering::SeqCst)), (0, 0));
        }
    }
}

struct Client {
    sock: UnixStream,
    seq: u32,
    /// What came while it waited for something else: commands, and recorded sound.
    events: VecDeque<Command>,
    sound: Vec<u8>,
}

/// An answer: its number, whether it's an error, and the rest.
type Answer = (u32, Result<Vec<u8>, PulseError>);

impl Client {
    fn send(&mut self, command: &Command) -> u32 {
        self.seq += 1;
        pulse::write_command_message(&mut self.sock, self.seq, command, VERSION).unwrap();
        self.seq
    }

    /// Reads one message, and gives it if it's an answer; None at the end of the connection.
    fn read(&mut self) -> Option<Option<Answer>> {
        let head = pulse::read_descriptor(&mut self.sock).ok()?;
        let mut body = vec![0; head.length as usize];
        self.sock.read_exact(&mut body).ok()?;
        if head.channel != u32::MAX {
            self.sound.extend(body);
            return Some(None);
        }
        let mut rest = Cursor::new(&body);
        let mut words = TagStructReader::new(&mut rest, VERSION);
        let (tag, seq) = (words.read_enum().unwrap(), words.read_u32().unwrap());
        match tag {
            CommandTag::Reply => Some(Some((seq, Ok(body[10..].to_vec())))),
            CommandTag::Error => Some(Some((seq, Err(words.read_enum().unwrap())))),
            _ => {
                let mut whole = Cursor::new(&body);
                let (_, event) = Command::read_tag_prefixed(&mut whole, VERSION).unwrap();
                self.events.push_back(event);
                Some(None)
            }
        }
    }

    fn answer(&mut self, seq: u32) -> Result<Vec<u8>, PulseError> {
        loop {
            match self.read().expect("the server hung up") {
                Some((got, answer)) if got == seq => return answer,
                _ => {}
            }
        }
    }

    fn ask<R: CommandReply>(&mut self, command: &Command) -> Result<R, PulseError> {
        let seq = self.send(command);
        let body = self.answer(seq)?;
        let mut body = Cursor::new(&body);
        Ok(TagStructReader::new(&mut body, VERSION).read().unwrap())
    }

    fn ack(&mut self, command: &Command) -> Result<(), PulseError> {
        let seq = self.send(command);
        self.answer(seq).map(|body| assert!(body.is_empty()))
    }

    fn auth(&mut self, key: &[u8]) -> Result<pulse::AuthReply, PulseError> {
        self.ask(&Command::Auth(pulse::AuthParams {
            version: 35,
            supports_shm: true,
            supports_memfd: true,
            cookie: key.to_vec(),
        }))
    }

    fn name(&mut self, name: &std::ffi::CStr) {
        let mut props = pulse::Props::new();
        props.set(pulse::Prop::ApplicationName, name);
        self.ask::<pulse::SetClientNameReply>(&Command::SetClientName(props)).unwrap();
    }

    fn record(&mut self, spec: SampleSpec) -> Result<u32, PulseError> {
        let made = self.ask::<pulse::CreateRecordStreamReply>(&Command::CreateRecordStream(
            pulse::RecordStreamParams {
                sample_spec: spec,
                channel_map: map(spec.channels),
                buffer_attr: BufferAttr { fragment_size: u32::MAX, ..open() },
                ..Default::default()
            },
        ))?;
        Ok(made.channel)
    }

    fn play_command(spec: SampleSpec, corked: bool) -> Command {
        Command::CreatePlaybackStream(pulse::PlaybackStreamParams {
            sample_spec: spec,
            channel_map: map(spec.channels),
            buffer_attr: open(),
            flags: StreamFlags { start_corked: corked, ..Default::default() },
            cvolume: Some(pulse::ChannelVolume::norm(spec.channels)),
            ..Default::default()
        })
    }

    fn play(&mut self, spec: SampleSpec) -> Result<pulse::CreatePlaybackStreamReply, PulseError> {
        self.ask(&Self::play_command(spec, false))
    }

    fn hear(&mut self, bytes: usize) -> Vec<u8> {
        while self.sound.len() < bytes {
            self.read().expect("the server hung up");
        }
        std::mem::take(&mut self.sound)
    }

    fn event(&mut self) -> Command {
        loop {
            if let Some(event) = self.events.pop_front() {
                return event;
            }
            self.read().expect("the server hung up");
        }
    }

    /// Whether the server hangs up, and well before it would on a client that shows no key.
    fn is_hung_up(&mut self) -> bool {
        // macOS takes no timeout for a socket whose other end has closed.
        if self.sock.set_read_timeout(Some(Duration::from_secs(5))).is_err() {
            return true;
        }
        loop {
            match self.sock.read(&mut [0; 4096]) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(e) => return e.kind() == std::io::ErrorKind::ConnectionReset,
            }
        }
    }
}

fn open() -> BufferAttr {
    BufferAttr {
        max_length: u32::MAX,
        target_length: u32::MAX,
        pre_buffering: u32::MAX,
        minimum_request_length: u32::MAX,
        fragment_size: u32::MAX,
    }
}

fn map(channels: u8) -> pulse::ChannelMap {
    if channels == 1 { pulse::ChannelMap::mono() } else { pulse::ChannelMap::stereo() }
}

const VOICE: SampleSpec =
    SampleSpec { format: SampleFormat::S16Le, channels: 1, sample_rate: 16_000 };
const CALL: SampleSpec =
    SampleSpec { format: SampleFormat::Float32Le, channels: 2, sample_rate: 48_000 };

/// The pitch and the loudest of a tone, by how often it rises through nothing.
#[expect(clippy::cast_precision_loss, reason = "a few seconds of samples")]
fn heard(sound: &[f32], rate: f64) -> (f64, f32) {
    let rises: Vec<_> =
        (1..sound.len()).filter(|&i| sound[i - 1] < 0.0 && sound[i] >= 0.0).collect();
    let (first, last) = (rises[0], rises[rises.len() - 1]);
    let pitch = (rises.len() - 1) as f64 * rate / (last - first) as f64;
    (pitch, sound.iter().fold(0.0, |a, v| a.max(v.abs())))
}

#[test]
fn the_right_key_opens_and_shares_no_memory() {
    let setup = Setup::new();
    let mut client = setup.connect();
    let reply = client.auth(&KEY).unwrap();
    assert_eq!((reply.version, reply.use_shm, reply.use_memfd), (VERSION, false, false));
    let info: pulse::ServerInfo = client.ask(&Command::GetServerInfo).unwrap();
    let source = info.default_source_name.unwrap();
    let source = Command::GetSourceInfo(pulse::GetSourceInfo { index: None, name: Some(source) });
    client.ask::<pulse::SourceInfo>(&source).unwrap();
    let mut other = setup.client();
    assert_eq!(other.ask::<Vec<pulse::SinkInfo>>(&Command::GetSinkInfoList).unwrap().len(), 1);
    assert_eq!(setup.fake.0.opened.load(Ordering::SeqCst), 0, "asking opens nothing");
}

#[test]
fn a_wrong_key_or_none_is_refused_and_hung_up_on() {
    let setup = Setup::new();
    let mut nearly = KEY;
    nearly[KEY_LEN - 1] ^= 1;
    for key in [&nearly[..], &KEY[1..], &[]] {
        let mut client = setup.connect();
        assert_eq!(client.auth(key).unwrap_err(), PulseError::AccessDenied);
        assert!(client.is_hung_up());
    }
    until("the log", || setup.logged("refused: no key, or a wrong one"));
}

#[test]
fn nothing_is_answered_before_the_key() {
    let setup = Setup::new();
    let mut client = setup.connect();
    let error = client.ask::<pulse::ServerInfo>(&Command::GetServerInfo).unwrap_err();
    assert_eq!(error, PulseError::AccessDenied);
    assert!(client.is_hung_up());
    let mut client = setup.connect();
    assert_eq!(client.record(VOICE).unwrap_err(), PulseError::AccessDenied);
    assert!(client.is_hung_up());
    // A key said to be longer than what's there, which would take that much memory to read.
    let mut client = setup.connect();
    let auth = [&b"L\0\0\0\x08L\0\0\0\x01L\0\0\0\x20x\xff\xff\xff\xff"[..], &KEY].concat();
    pulse::write_memblock(&mut client.sock, u32::MAX, &auth, 0).unwrap();
    assert!(client.is_hung_up());
    until("the log", || setup.logged("showed no key"));
    // And after the key, in a list of properties.
    let mut client = setup.client();
    let name = b"L\0\0\0\x09L\0\0\0\x02Pt\x61\0L\0\0\0\x01x\xff\xff\xff\xff";
    pulse::write_memblock(&mut client.sock, u32::MAX, name, 0).unwrap();
    assert!(client.is_hung_up());
    until("the log", || setup.logged("a command that isn't one"));
    // Sound, and bytes that are no command.
    for (channel, bytes) in [(0, [0; 8]), (u32::MAX, [0xff; 8])] {
        let mut client = setup.connect();
        pulse::write_memblock(&mut client.sock, channel, &bytes, 0).unwrap();
        assert!(client.is_hung_up());
    }
    assert_eq!(setup.fake.0.opened.load(Ordering::SeqCst), 0);
}

#[test]
fn an_overlong_message_is_hung_up_on_before_it_comes() {
    let setup = Setup::new();
    let head = |length: u32, channel: u32, flags: u32| {
        [length, channel, 0, 0, flags].map(u32::to_be_bytes).concat()
    };
    let mut client = setup.connect();
    client.sock.write_all(&head(4097, u32::MAX, 0)).unwrap();
    assert!(client.is_hung_up());
    // And after the key: a command, sound, and a message about shared memory.
    for head in [head(65 << 10, u32::MAX, 0), head(5 << 20, 0, 0), head(8, 0, 0x8000_0000)] {
        let mut client = setup.client();
        client.sock.write_all(&head).unwrap();
        assert!(client.is_hung_up());
    }
}

#[test]
fn the_microphone_is_heard_and_closes_after() {
    let setup = Setup::new();
    // Less than a client may leave unread, so none of it is lost however late this one reads.
    setup.fake.0.only.store(60_000, Ordering::SeqCst);
    let mut client = setup.client();
    let channel = client.record(VOICE).unwrap();
    let sound = client.hear(32_000);
    let sound: Vec<_> =
        sound.as_chunks().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0).collect();
    let (pitch, loudest) = heard(&sound[200..], 16_000.0);
    assert!((pitch - 440.0).abs() < 2.0, "{pitch} Hz");
    assert!((loudest - 0.5).abs() < 0.02, "{loudest}");
    assert_eq!(setup.mics(), 1);
    client.ack(&Command::DeleteRecordStream(channel)).unwrap();
    until("the microphone closes", || setup.mics() == 0);
    until("the log", || setup.logged("microphone closed"));
}

#[test]
fn a_corked_stream_leaves_the_microphone_closed() {
    let setup = Setup::new();
    let mut client = setup.client();
    let channel = client.record(VOICE).unwrap();
    client.hear(1);
    let cork = |cork| Command::CorkRecordStream(pulse::CorkStreamParams { channel, cork });
    client.ack(&cork(true)).unwrap();
    until("the microphone closes", || setup.mics() == 0);
    client.sound.clear();
    client.ack(&cork(false)).unwrap();
    client.hear(1);
}

/// Frame `n` of a sound with no two frames alike and none silent, so that one lost, repeated or
/// out of place shows, and the silence of a late machine can be told from it.
#[expect(clippy::cast_precision_loss, reason = "a second of frames")]
fn numbered(n: usize) -> [f32; 2] {
    let v = 0.1 + n as f32 / 100_000.0;
    [v, -v]
}

#[test]
fn sound_is_played_whole_and_a_drain_waits_for_it() {
    // Sent as it's asked for, then the last of it while the speakers take nothing.
    const ASKED: usize = 36_000;
    const LAST: usize = 9_600;
    let setup = Setup::new();
    let mut client = setup.client();
    let made = client.play(CALL).unwrap();
    let bytes = |frames: std::ops::Range<usize>| -> Vec<u8> {
        frames.flat_map(numbered).flat_map(f32::to_le_bytes).collect()
    };
    let sound = bytes(0..ASKED);
    let mut asked = made.requested_bytes as usize;
    assert!(asked < sound.len(), "it has to ask for the rest");
    let mut left = sound.as_slice();
    while !left.is_empty() {
        let (now, later) = left.split_at(asked.min(left.len()));
        pulse::write_memblock(&mut client.sock, made.channel, now, 0).unwrap();
        left = later;
        asked = 0;
        while asked == 0 && !left.is_empty() {
            if let Command::Request(request) = client.event() {
                asked = request.length as usize;
            }
        }
    }

    setup.fake.0.held.store(true, Ordering::SeqCst);
    pulse::write_memblock(&mut client.sock, made.channel, &bytes(ASKED..ASKED + LAST), 0).unwrap();
    let drain = client.send(&Command::DrainPlaybackStream(made.channel));
    let ask = pulse::LatencyParams { channel: made.channel, now: SystemTime::now() };
    let ask = Command::GetPlaybackLatency(ask);
    let asked = client.send(&ask);
    let (first, body) = loop {
        if let Some(answer) = client.read().expect("the server hung up") {
            break answer;
        }
    };
    assert_eq!(first, asked, "the drain is answered only once everything has played");
    let mut body = Cursor::new(body.unwrap());
    let at: pulse::PlaybackLatency = TagStructReader::new(&mut body, VERSION).read().unwrap();
    assert!(at.read_offset < at.write_offset, "{} of {}", at.read_offset, at.write_offset);

    setup.fake.0.held.store(false, Ordering::SeqCst);
    assert!(client.answer(drain).unwrap().is_empty());
    let at: pulse::PlaybackLatency = client.ask(&ask).unwrap();
    assert_eq!(at.read_offset, at.write_offset);
    let played = || -> Vec<[f32; 2]> {
        let played = setup.fake.0.played.lock().unwrap();
        played.as_chunks().0.iter().copied().filter(|frame| *frame != [0.0; 2]).collect()
    };
    until("the last of it", || played().len() >= ASKED + LAST);
    let played = played();
    assert_eq!(played.len(), ASKED + LAST);
    for (n, frame) in played.into_iter().enumerate() {
        assert_eq!(frame, numbered(n), "frame {n}: none lost, repeated or out of place");
    }
}

#[test]
fn both_ways_at_once_over_two_clients() {
    let setup = Setup::new();
    let (mut mic, mut speaker) = (setup.client(), setup.client());
    mic.record(CALL).unwrap();
    let made = speaker.play(CALL).unwrap();
    let loud = vec![0.25f32; made.requested_bytes as usize / 4];
    let loud: Vec<u8> = loud.into_iter().flat_map(f32::to_le_bytes).collect();
    pulse::write_memblock(&mut speaker.sock, made.channel, &loud, 0).unwrap();
    assert!(matches!(speaker.event(), Command::Started(_)));
    mic.hear(100_000);
    until("the speakers", || setup.fake.0.played.lock().unwrap().contains(&0.25));
    // Nothing more is sent, so it runs dry and says so.
    while !matches!(speaker.event(), Command::Underflow(_)) {}
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
    let ask = pulse::LatencyParams { channel: made.channel, now };
    let at: pulse::PlaybackLatency = speaker.ask(&Command::GetPlaybackLatency(ask)).unwrap();
    assert_eq!((at.write_offset, at.read_offset), (made.requested_bytes.into(), at.write_offset));
    assert_eq!((at.playing, at.local_time), (false, now));
}

#[test]
fn a_stream_closed_at_once_leaves_nothing_open() {
    let setup = Setup::new();
    let mut client = setup.client();
    for _ in 0..20 {
        let channel = client.record(CALL).unwrap();
        client.ack(&Command::DeleteRecordStream(channel)).unwrap();
        let made = client.play(CALL).unwrap();
        client.ack(&Command::DeletePlaybackStream(made.channel)).unwrap();
    }
    assert_eq!(client.ack(&Command::DeleteRecordStream(0)).unwrap_err(), PulseError::NoEntity);
    until("the microphone closes", || setup.mics() == 0);
    // And a program that's gone without a word.
    client.record(CALL).unwrap();
    client.hear(1);
    drop(client);
    until("the microphone closes", || setup.mics() == 0);
    assert_eq!(setup.shared().streams().rec.len(), 0);
}

#[test]
fn a_client_that_never_reads_loses_sound_and_then_its_connection() {
    let setup = Setup::new();
    let mut client = setup.client();
    client.record(CALL).unwrap();
    // Asks without end and reads nothing: the server must not keep every answer.
    client.sock.set_write_timeout(Some(LONG)).unwrap();
    let mut ask = Vec::new();
    pulse::write_command_message(&mut ask, 9, &Command::GetSourceInfoList, VERSION).unwrap();
    let start = Instant::now();
    while client.sock.write_all(&ask).is_ok() {
        assert!(start.elapsed() < LONG, "it's still served");
    }
    until("its streams end", || setup.shared().streams().rec.is_empty());
    until("the microphone closes", || setup.mics() == 0);
    setup.client().record(CALL).expect("others are served as before");
}

#[test]
fn a_client_has_a_few_streams_at_most() {
    let setup = Setup::new();
    let mut client = setup.client();
    for _ in 0..super::server::MOST_STREAMS {
        client.ask::<pulse::CreatePlaybackStreamReply>(&Client::play_command(CALL, true)).unwrap();
    }
    assert_eq!(client.record(CALL).unwrap_err(), PulseError::TooLarge);
    client.ack(&Command::DeletePlaybackStream(0)).unwrap();
    client.record(CALL).unwrap();
}

#[test]
fn clients_share_a_few_streams_at_most_even_all_at_once() {
    let setup = Setup::new();
    let most = super::server::MOST_STREAMS_IN_ALL;
    let mut clients: Vec<_> = (0..most + 8).map(|_| setup.client()).collect();
    // Several times, as clients that pass the most together do so only now and then.
    for _ in 0..20 {
        let made: Vec<_> = std::thread::scope(|scope| {
            let asked: Vec<_> = clients
                .iter_mut()
                .enumerate()
                .map(|(n, client)| {
                    scope.spawn(move || {
                        if n % 2 == 0 {
                            return client.record(CALL).map(Command::DeleteRecordStream);
                        }
                        let ask = Client::play_command(CALL, true);
                        let made = client.ask::<pulse::CreatePlaybackStreamReply>(&ask)?;
                        Ok(Command::DeletePlaybackStream(made.channel))
                    })
                })
                .collect();
            asked.into_iter().map(|thread| thread.join().unwrap()).collect()
        });
        assert_eq!(made.iter().filter(|made| made.is_ok()).count(), most);
        for (client, made) in clients.iter_mut().zip(made) {
            match made {
                Ok(delete) => client.ack(&delete).unwrap(),
                Err(e) => assert_eq!(e, PulseError::TooLarge),
            }
        }
    }
}

#[test]
fn a_client_with_a_short_buffer_is_told_of_and_asked_for_a_longer_one() {
    let setup = Setup::new();
    let mut client = setup.client();
    let millis = |ms: u32| ms * 48 * 8;
    let mut ask = Client::play_command(CALL, true);
    if let Command::CreatePlaybackStream(ask) = &mut ask {
        ask.buffer_attr = BufferAttr {
            target_length: millis(100),
            pre_buffering: millis(75),
            minimum_request_length: millis(25),
            ..open()
        };
    }
    let made: pulse::CreatePlaybackStreamReply = client.ask(&ask).unwrap();
    let channel = made.channel;
    assert_eq!(made.requested_bytes, millis(300));
    assert_eq!(made.buffer_attr.target_length, millis(300));
    assert_eq!(made.buffer_attr.pre_buffering, millis(75));

    // It starts at 75 ms and not before: each answer comes after what the sound before it did.
    for (ms, events) in [(74, vec![]), (1, vec![Command::Started(channel)])] {
        let sound = vec![0; millis(ms) as usize];
        pulse::write_memblock(&mut client.sock, channel, &sound, 0).unwrap();
        client.ask::<pulse::ServerInfo>(&Command::GetServerInfo).unwrap();
        assert_eq!(client.events, events);
    }
    client.events.clear();
    // With that gone, it's asked for again on top of the 225 ms still to come.
    client.ack(&Command::FlushPlaybackStream(channel)).unwrap();
    let length = millis(75);
    assert_eq!(client.event(), Command::Request(pulse::Request { channel, length }));
}

#[test]
fn a_client_that_makes_its_buffer_longer_is_asked_to_fill_it() {
    let setup = Setup::new();
    let mut client = setup.client();
    // Corked, so nothing is played that would be asked for again.
    let made: pulse::CreatePlaybackStreamReply =
        client.ask(&Client::play_command(CALL, true)).unwrap();
    let channel = made.channel;
    let target_length = made.requested_bytes * 2;
    let set = pulse::SetPlaybackStreamBufferAttrParams {
        index: channel,
        buffer_attr: BufferAttr { target_length, ..open() },
        adjust_latency: false,
        early_requests: false,
    };
    client
        .ask::<pulse::SetPlaybackStreamBufferAttrReply>(&Command::SetPlaybackStreamBufferAttr(set))
        .unwrap();
    let length = made.requested_bytes;
    assert_eq!(client.event(), Command::Request(pulse::Request { channel, length }));
}

#[test]
fn a_full_buffer_starts_when_a_command_changes_what_is_enough() {
    let setup = Setup::new();
    let mut client = setup.client();
    let made: pulse::CreatePlaybackStreamReply =
        client.ask(&Client::play_command(CALL, true)).unwrap();
    let channel = made.channel;
    let started = Command::Started(channel);
    let half = vec![0; made.requested_bytes as usize / 2];
    pulse::write_memblock(&mut client.sock, channel, &half, 0).unwrap();
    let buffer_attr = BufferAttr { pre_buffering: 0, ..open() };
    let set = pulse::SetPlaybackStreamBufferAttrParams {
        index: channel,
        buffer_attr,
        adjust_latency: false,
        early_requests: false,
    };
    client
        .ask::<pulse::SetPlaybackStreamBufferAttrReply>(&Command::SetPlaybackStreamBufferAttr(set))
        .unwrap();
    assert_eq!(client.event(), started);
    client.ack(&Command::PrebufPlaybackStream(channel)).unwrap();
    assert_eq!(client.event(), started, "again, as it still has enough");
}

#[test]
fn one_streams_impossible_sound_leaves_the_others_heard() {
    let setup = Setup::new();
    let (mut bad, mut good) = (setup.client(), setup.client());
    // Until both are there to be mixed.
    setup.fake.0.held.store(true, Ordering::SeqCst);
    for (client, v) in [(&mut bad, f32::NAN), (&mut good, 0.25)] {
        let made = client.play(CALL).unwrap();
        let sound = v.to_le_bytes().repeat(made.requested_bytes as usize / 4);
        pulse::write_memblock(&mut client.sock, made.channel, &sound, 0).unwrap();
        assert!(matches!(client.event(), Command::Started(_)));
    }
    setup.fake.0.held.store(false, Ordering::SeqCst);
    let heard = || setup.fake.0.played.lock().unwrap().iter().filter(|v| **v == 0.25).count();
    until("the good one", || heard() == 48_000);
}

#[test]
fn clients_past_the_most_are_turned_away() {
    let setup = Setup::new();
    let mut clients: Vec<_> = (0..super::MOST_CLIENTS).map(|_| setup.client()).collect();
    assert!(setup.connect().is_hung_up());
    clients.pop();
    until("one leaves", || setup.server.inner.clients.load(Ordering::SeqCst) < super::MOST_CLIENTS);
    setup.client();
}

#[test]
fn only_the_two_devices_and_their_streams_are_offered() {
    let setup = Setup::new();
    let mut client = setup.client();
    let module =
        pulse::LoadModuleParams { name: c"module-native-protocol-tcp".into(), arguments: None };
    let error = client.ack(&Command::LoadModule(module)).unwrap_err();
    assert_eq!(error, PulseError::NotSupported);
    assert_eq!(client.ack(&Command::Stat).unwrap_err(), PulseError::NotSupported);
    assert!(setup.logged("asked for LoadModule") && !setup.logged("asked for Stat"));
    let error = client.ask::<pulse::LookupReply>(&Command::LookupSource(c"other".into()));
    assert_eq!(error.unwrap_err(), PulseError::NoEntity);
    let odd = SampleSpec { format: SampleFormat::Alaw, ..VOICE };
    assert_eq!(client.record(odd).unwrap_err(), PulseError::NotSupported);
    assert_eq!(client.play(odd).unwrap_err(), PulseError::NotSupported);
}

#[test]
fn a_microphone_that_goes_away_is_opened_again() {
    let setup = Setup::new();
    let mut client = setup.client();
    client.record(VOICE).unwrap();
    client.hear(1);
    // Past the first second, in which it would count as never having worked.
    std::thread::sleep(Duration::from_millis(1100));
    setup.fake.0.go.store(true, Ordering::SeqCst);
    until("another is opened", || setup.fake.0.opened.load(Ordering::SeqCst) == 2);
    client.sound.clear();
    client.hear(64_000);
    assert!(setup.logged("microphone went away"));
}

#[test]
fn a_microphone_that_cant_be_opened_ends_the_stream_but_not_the_client() {
    let setup = Setup::new();
    setup.fake.0.refuse.store(true, Ordering::SeqCst);
    let mut client = setup.client();
    let channel = client.record(VOICE).unwrap();
    assert_eq!(client.event(), Command::RecordStreamKilled(channel));
    assert!(setup.logged("microphone didn't open: made up"));
    setup.fake.0.refuse.store(false, Ordering::SeqCst);
    client.record(VOICE).unwrap();
    client.hear(1);
    // One that goes as soon as it opens isn't tried for ever.
    setup.fake.0.brief.store(true, Ordering::SeqCst);
    assert!(matches!(client.event(), Command::RecordStreamKilled(_)));
}

#[test]
fn closing_ends_the_streams_and_refuses_new_ones() {
    let setup = Setup::new();
    let mut client = setup.client();
    client.record(VOICE).unwrap();
    client.hear(1);
    assert!(setup.server.is_running());
    assert!(setup.server.close(LONG));
    assert_eq!(setup.mics(), 0);
    assert!(!setup.server.is_running());
    assert_eq!(client.record(VOICE).unwrap_err(), PulseError::ConnectionTerminated);
}

#[test]
fn alsas_plugin_has_timing_before_it_asks_and_no_other_client_does() {
    let setup = Setup::new();
    for (name, early) in [(c"ALSA plug-in [codex]", true), (c"paplay", false)] {
        let mut client = setup.client();
        client.name(name);
        let made = client.send(&Client::play_command(CALL, false));
        client.answer(made).unwrap();
        let next = made + 1;
        if early {
            // Before anything else is sent.
            let body = client.answer(next).unwrap();
            let mut body = Cursor::new(&body);
            let at: pulse::PlaybackLatency =
                TagStructReader::new(&mut body, VERSION).read().unwrap();
            assert_eq!((at.write_offset, at.read_offset, at.playing), (0, 0, false));
        }
        let ask = pulse::LatencyParams { channel: 0, now: SystemTime::now() };
        let ask = Command::GetPlaybackLatency(ask);
        let at: pulse::PlaybackLatency = client.ask(&ask).unwrap();
        assert_ne!(at.local_time, SystemTime::UNIX_EPOCH, "the question's own answer");
    }
}

/// A folder in /tmp, as a test's own scratch folder has a longer path than a socket may.
struct Short(std::path::PathBuf);

impl Drop for Short {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_socket_is_the_users_alone() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new();
    let folder = Short(format!("/tmp/taskman-voice-{}", std::process::id()).into());
    std::fs::create_dir(&folder.0).unwrap();
    let socket = folder.0.join("s");
    std::fs::set_permissions(&folder.0, PermissionsExt::from_mode(0o750)).unwrap();
    let why = setup.server.listen(&socket).unwrap_err().to_string();
    assert!(why.contains("others can reach /tmp/taskman-voice-"), "{why}");
    std::fs::set_permissions(&folder.0, PermissionsExt::from_mode(0o700)).unwrap();
    setup.server.listen(&socket).unwrap();
    assert_eq!(socket.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let sock = UnixStream::connect(&socket).unwrap();
    let mut client = Client { sock, seq: 0, events: VecDeque::new(), sound: Vec::new() };
    client.auth(&KEY).unwrap();
}

/// The devices of Linux and WSL, with this server in the local one's place.
#[test]
fn a_sound_servers_devices_hear_and_play() {
    let setup = Setup::new();
    let connect = || {
        let (ours, theirs) = UnixStream::pair().unwrap();
        Inner::serve(&setup.server.inner, theirs);
        ours
    };
    let mut mic = local::microphone(connect(), &KEY).unwrap();
    let mut heard = Vec::new();
    until("it hears the tone", || {
        heard.extend(std::iter::from_fn(|| mic.sound.pop()));
        heard.len() > 9600
    });
    for (n, v) in heard.iter().enumerate() {
        assert!((v - tone(n, 48_000)).abs() < 0.01, "sample {n}");
    }
    let mut speakers = local::speakers(connect(), &KEY).unwrap();
    for n in 0..4800 {
        assert!(speakers.sound.push(tone(n, 48_000)) && speakers.sound.push(0.25));
    }
    // Without the silence it plays when a request comes before the sound for it.
    let played = || {
        let played = setup.fake.0.played.lock().unwrap();
        let sound = played.as_chunks::<2>().0.iter().filter(|frame| frame[1] != 0.0);
        sound.copied().collect::<Vec<_>>()
    };
    until("it plays it all", || played().len() >= 4800);
    for (n, [left, right]) in played().into_iter().enumerate() {
        assert!((left - tone(n, 48_000)).abs() < 0.01 && right == 0.25, "frame {n}");
    }
    assert_eq!(setup.mics(), 1);
    drop((mic, speakers));
    until("the microphone closes", || setup.mics() == 0);
    let why = local::microphone(connect(), &[0; KEY_LEN]).err().unwrap();
    assert!(why.contains("didn't let taskman in"), "{why}");
}

/// Serves the made-up devices to real programs, in a container say, for ten minutes or until
/// `stop` is made: `TASKMAN_VOICE_BY_HAND=FOLDER cargo test by_hand_made_up -- --ignored
/// --nocapture`. The folder, the user's alone, gets the socket, `s`, and the key, `cookie`.
#[test]
#[ignore = "a server to try programs against by hand"]
fn by_hand_made_up() {
    by_hand(Fake::default());
}

/// The same with the devices of the PulseAudio or PipeWire that runs here: `by_hand_pulse`.
#[test]
#[ignore = "a server to try programs against by hand"]
fn by_hand_pulse() {
    by_hand(local::Pulse);
}

fn by_hand(devices: impl Devices) {
    let folder = std::env::var_os("TASKMAN_VOICE_BY_HAND").expect("TASKMAN_VOICE_BY_HAND");
    let folder = std::path::Path::new(&folder);
    let start = Instant::now();
    let log: Log = Arc::new(move |line| println!("{:8.3} {line}", start.elapsed().as_secs_f64()));
    let server = Server::start(KEY, devices, log);
    std::fs::write(folder.join("cookie"), KEY).unwrap();
    server.listen(&folder.join("s")).unwrap();
    while start.elapsed() < Duration::from_secs(600) && !folder.join("stop").exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(server.close(LONG));
}
