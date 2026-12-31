//! The default microphone and speakers on Linux and WSL, through the sound server that runs there
//! already: PulseAudio, PipeWire's stand-in for it, or the one WSL has. Each device is a
//! connection of its own with a thread that reads it, so closing one is closing its socket, which
//! waits for no answer. Not the `pulseaudio` crate's own client: that says nothing of a recording
//! that was moved or ended, and waits for its answers without end.

use super::device::{Device, Devices, Signs};
use super::ring::{Reader, Writer, ring};
use super::samples::{micros, span};
use super::server::{COMMAND, Until, VERSION, is_whole, read_message};
use super::{KEY_LEN, Key};
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{self as pulse, Command, CommandReply, ProtocolError};
use pulseaudio::protocol::{ChannelMap, Prop, Props, SampleFormat, SampleSpec, TagStructReader};
use std::ffi::OsString;
use std::io::{BufReader, Cursor, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub struct Pulse;

/// How long the sound server may take for each answer.
const ANSWER: Duration = Duration::from_secs(5);
/// As on the Mac: far more than is ever waiting.
const ROOM: usize = 1 << 15;
const RATE: u32 = 48_000;
/// How much recorded sound comes at once, and how much the server is to keep ready for the
/// speakers, its own part of them included, in milliseconds.
const PIECE: usize = 20;
const READY: usize = 40;
/// WSL's own sound server.
const WSL: &str = "/mnt/wslg/PulseServer";
/// The speakers PulseAudio and PipeWire make up when there are none.
const NO_SPEAKERS: &[u8] = b"auto_null";

impl Devices for Pulse {
    fn microphone(&self) -> Result<Device<Reader>, String> {
        microphone(connect()?, &key())
    }

    fn speakers(&self) -> Result<Device<Writer>, String> {
        speakers(connect()?, &key())
    }
}

fn connect() -> Result<UnixStream, String> {
    let path = server(|name| std::env::var_os(name), Path::exists)?;
    UnixStream::connect(&path)
        .map_err(|e| format!("the sound server at {} can't be reached: {e}", path.display()))
}

/// Where the sound server's socket is, looked for where PulseAudio's own programs mostly look
/// (not in their settings files), and then where WSL has it, for a login without WSL's variables.
fn server(
    var: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let var = |name| var(name).filter(|v| !v.is_empty());
    if let Some(named) = var("PULSE_SERVER") {
        let named = named.to_string_lossy();
        // A list, each with the computer it's for before it in braces, if it says.
        let local = named.split_whitespace().find_map(|one| {
            let one = one.strip_prefix('{').and_then(|s| s.split_once('}')).map_or(one, |s| s.1);
            let path = one.strip_prefix("unix:").unwrap_or(one);
            path.starts_with('/').then(|| path.into())
        });
        return local.ok_or_else(|| {
            format!(
                "PULSE_SERVER is {named}, which isn't a socket on this computer. Unset it, or set \
                 it to unix: and the socket's path"
            )
        });
    }
    let at = |name, rest: &str| var(name).map(|folder| Path::new(&folder).join(rest));
    [at("PULSE_RUNTIME_PATH", "native"), at("XDG_RUNTIME_DIR", "pulse/native"), Some(WSL.into())]
        .into_iter()
        .flatten()
        .find(|path| exists(path))
        .ok_or_else(|| {
            "no sound server was found. Start PulseAudio, or PipeWire with pipewire-pulse. On WSL, \
             run `wsl --update` and then `wsl --shutdown` in Windows, and open WSL again"
                .into()
        })
}

/// PulseAudio's cookie, for a server that asks for one. Without it zeros, as its own programs
/// send: the server hangs up on any other length, also when it asks for none.
fn key() -> Key {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("HOME").unwrap_or_default();
    let config = var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    [var("PULSE_COOKIE"), Some(config.join("pulse/cookie")), Some(home.join(".pulse-cookie"))]
        .into_iter()
        .flatten()
        .find_map(|path| std::fs::read(path).ok()?.try_into().ok())
        .unwrap_or([0; KEY_LEN])
}

pub fn microphone(sock: UnixStream, key: &Key) -> Result<Device<Reader>, String> {
    let mut wire = Wire::new(sock, key)?;
    let none = "there's no microphone. Connect one, or choose one in the sound settings";
    let info: pulse::ServerInfo = wire.ask(&Command::GetServerInfo)?;
    let name = info.default_source_name.ok_or(none)?;
    // With no microphone the default is the speakers' monitor: what the computer plays.
    let asked = pulse::GetSourceInfo { index: None, name: Some(name.clone()) };
    let source: pulse::SourceInfo = wire.ask(&Command::GetSourceInfo(asked))?;
    if source.monitor_of_sink_index.is_some() || source.monitor_of_sink_name.is_some() {
        return Err(none.into());
    }
    let spec = SampleSpec { format: SampleFormat::Float32Le, channels: 1, sample_rate: RATE };
    let made: pulse::CreateRecordStreamReply =
        wire.ask(&Command::CreateRecordStream(pulse::RecordStreamParams {
            sample_spec: spec,
            channel_map: ChannelMap::mono(),
            // By name, and never moved, or it would go on with a monitor when it's unplugged.
            source_name: Some(name.clone()),
            buffer_attr: BufferAttr { fragment_size: bytes(span(PIECE, &spec)), ..open() },
            flags: StreamFlags { no_move: true, adjust_latency: true, ..Default::default() },
            ..Default::default()
        }))?;
    // The crate calls the source a sink here.
    if made.sink_name.as_ref() != Some(&name) {
        return Err("the sound server gave another source than the microphone".into());
    }
    let latency = Duration::from_micros(made.stream_latency) + millis(PIECE);
    let (mut to, sound) = ring(ROOM);
    let signs = Arc::new(Signs::default());
    let said = signs.clone();
    let open = wire.listen(&signs, move |_, message| match message {
        Message::Sound(channel, heard) if channel == made.channel => {
            said.called(latency);
            for sample in heard.as_chunks().0 {
                if !to.push(f32::from_le_bytes(*sample)) {
                    said.short.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
            true
        }
        // One that can't be read may say that it was moved.
        Message::Command(Command::RecordStreamKilled(_) | Command::RecordStreamMoved(_))
        | Message::Unread => false,
        _ => true,
    })?;
    Ok(Device { rate: RATE, sound, signs, _open: Box::new(open) })
}

pub fn speakers(sock: UnixStream, key: &Key) -> Result<Device<Writer>, String> {
    let mut wire = Wire::new(sock, key)?;
    let info: pulse::ServerInfo = wire.ask(&Command::GetServerInfo)?;
    let name = info.default_sink_name.filter(|name| name.as_bytes() != NO_SPEAKERS);
    let name = name.ok_or("there are none. Connect some, or choose some in the sound settings")?;
    let spec = SampleSpec { format: SampleFormat::Float32Le, channels: 2, sample_rate: RATE };
    let made: pulse::CreatePlaybackStreamReply =
        wire.ask(&Command::CreatePlaybackStream(pulse::PlaybackStreamParams {
            sample_spec: spec,
            channel_map: ChannelMap::stereo(),
            sink_name: Some(name),
            buffer_attr: BufferAttr { target_length: bytes(span(READY, &spec)), ..open() },
            flags: StreamFlags { adjust_latency: true, ..Default::default() },
            ..Default::default()
        }))?;
    let channel = made.channel;
    let holds = |attr: &BufferAttr, device: u64| {
        let ready = attr.target_length as usize / FRAME;
        (ready, Duration::from_micros(device.saturating_add(micros(ready, RATE))))
    };
    let (mut ready, mut latency) = holds(&made.buffer_attr, made.stream_latency);
    let (sound, mut from) = ring(ROOM);
    let signs = Arc::new(Signs::default());
    let said = signs.clone();
    // Silence to begin with, as nothing has been mixed yet. It isn't counted in `most`: it fills
    // the whole buffer, and later requests are for a part of it.
    give(&wire.sock, channel, &vec![0; asked(made.requested_bytes)])?;
    let mut begun = false;
    let open = wire.listen(&signs, move |sock, message| match message {
        Message::Command(Command::Request(request)) if request.channel == channel => {
            said.called(latency);
            let mut out = vec![0; asked(request.length)];
            said.most.fetch_max((out.len() / FRAME).min(ready), Ordering::Relaxed);
            for frame in out.as_chunks_mut::<FRAME>().0 {
                let Some([left, right]) = from.pop_frame() else {
                    said.short.fetch_add(usize::from(begun), Ordering::Relaxed);
                    break;
                };
                begun = true;
                frame[..4].copy_from_slice(&left.to_le_bytes());
                frame[4..].copy_from_slice(&right.to_le_bytes());
            }
            give(sock, channel, &out).is_ok()
        }
        // Other speakers, or the same ones, may take more at once than was known at first.
        Message::Command(Command::PlaybackStreamMoved(now)) => {
            (ready, latency) = holds(&now.buffer_attr, now.configured_sink_latency);
            true
        }
        Message::Command(Command::PlaybackBufferAttrChanged(now)) => {
            (ready, latency) = holds(&now.buffer_attr, now.sink_input_latency);
            true
        }
        Message::Command(Command::PlaybackStreamKilled(_)) => false,
        _ => true,
    })?;
    Ok(Device { rate: RATE, sound, signs, _open: Box::new(open) })
}

/// The bytes of a frame for the speakers.
const FRAME: usize = 8;

/// How much to give for a request: no more than a message may hold.
fn asked(length: u32) -> usize {
    (length as usize).min(pulse::MAX_MEMBLOCKQ_LENGTH)
}

fn give(mut sock: &UnixStream, channel: u32, sound: &[u8]) -> Result<(), String> {
    let mut message = Vec::with_capacity(sound.len() + pulse::DESCRIPTOR_SIZE);
    pulse::write_memblock(&mut message, channel, sound, 0).map_err(|e| e.to_string())?;
    sock.write_all(&message).map_err(|e| e.to_string())
}

/// All of it left to the server.
fn open() -> BufferAttr {
    BufferAttr {
        max_length: u32::MAX,
        target_length: u32::MAX,
        pre_buffering: u32::MAX,
        minimum_request_length: u32::MAX,
        fragment_size: u32::MAX,
    }
}

fn bytes(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn millis(n: usize) -> Duration {
    Duration::from_millis(n as u64)
}

enum Message<'a> {
    /// Recorded sound, and its stream.
    Sound(u32, &'a [u8]),
    Command(&'a Command),
    /// A command that can't be read.
    Unread,
}

/// A connection to the sound server, while a device is opened.
struct Wire {
    sock: UnixStream,
    version: u16,
    asked: u32,
}

impl Wire {
    fn new(sock: UnixStream, key: &Key) -> Result<Self, String> {
        // A server that hangs mustn't hold a write up either, now or later.
        sock.set_write_timeout(Some(ANSWER)).map_err(|e| e.to_string())?;
        let mut wire = Self { sock, version: VERSION, asked: 0 };
        let auth: pulse::AuthReply = wire
            .ask(&Command::Auth(pulse::AuthParams {
                version: VERSION,
                supports_shm: false,
                supports_memfd: false,
                cookie: key.to_vec(),
            }))
            .map_err(|e| format!("the sound server didn't let taskman in: {e}"))?;
        wire.version = auth.version.min(VERSION);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, c"taskman");
        wire.ask::<pulse::SetClientNameReply>(&Command::SetClientName(props))?;
        Ok(wire)
    }

    fn ask<R: CommandReply>(&mut self, command: &Command) -> Result<R, String> {
        self.asked += 1;
        pulse::write_command_message(&mut self.sock, self.asked, command, self.version)
            .map_err(|e| e.to_string())?;
        let mut answers = Until(&self.sock, Instant::now() + ANSWER);
        loop {
            let (channel, body) = read_message(&mut answers, COMMAND)?
                .ok_or("the sound server hung up, or didn't answer in time")?;
            if channel.is_some() {
                continue;
            }
            if !is_whole(&body) {
                return Err("the sound server's answer can't be read".into());
            }
            let mut body = Cursor::new(&body);
            match Command::read_tag_prefixed(&mut body, self.version) {
                Ok((seq, Command::Reply)) if seq == self.asked => {
                    return TagStructReader::new(&mut body, self.version)
                        .read()
                        .map_err(|e| e.to_string());
                }
                Ok((seq, Command::Error(e))) if seq == self.asked => return Err(e.to_string()),
                Ok(_) | Err(ProtocolError::Unimplemented(..)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Reads what comes on a thread of its own, until `hear` gives false, the server hangs up or
    /// the device is dropped.
    fn listen(
        self,
        signs: &Arc<Signs>,
        mut hear: impl FnMut(&UnixStream, Message) -> bool + Send + 'static,
    ) -> Result<Open, String> {
        let Self { sock, version, .. } = self;
        sock.set_read_timeout(None).map_err(|e| e.to_string())?;
        let mut from = BufReader::new(sock.try_clone().map_err(|e| e.to_string())?);
        let signs = signs.clone();
        let thread = std::thread::spawn(move || {
            while let Ok(Some((channel, body))) = read_message(&mut from, COMMAND) {
                let goes_on = if let Some(channel) = channel {
                    hear(from.get_ref(), Message::Sound(channel, &body))
                } else if is_whole(&body) {
                    match Command::read_tag_prefixed(&mut Cursor::new(&body), version) {
                        Ok((_, command)) => hear(from.get_ref(), Message::Command(&command)),
                        // One the crate knows and leaves out: none about a stream like these.
                        Err(ProtocolError::Unimplemented(..)) => true,
                        Err(_) => hear(from.get_ref(), Message::Unread),
                    }
                } else {
                    hear(from.get_ref(), Message::Unread)
                };
                if !goes_on {
                    break;
                }
            }
            signs.gone.store(true, Ordering::Relaxed);
        });
        Ok(Open(sock, Some(thread)))
    }
}

/// An open device: the server closes it when the connection ends.
struct Open(UnixStream, Option<JoinHandle<()>>);

impl Drop for Open {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
        if let Some(thread) = self.1.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    /// What a made-up sound server has, and what it says once a stream is open.
    struct Has {
        source: Option<&'static CStr>,
        monitor: bool,
        /// The source a recording gets.
        gives: &'static CStr,
        sink: Option<&'static CStr>,
        then: Option<Command>,
        more: Option<Command>,
    }

    const ALL: Has = Has {
        source: Some(c"mic"),
        monitor: false,
        gives: c"mic",
        sink: Some(c"out"),
        then: None,
        more: None,
    };

    fn reply(mut sock: &UnixStream, seq: u32, reply: &impl CommandReply) {
        pulse::write_reply_message(&mut sock, seq, reply, VERSION).unwrap();
    }

    /// Answers as PulseAudio does until the other end hangs up, and gives what it was asked.
    fn serve(mut sock: &UnixStream, has: &Has) -> Vec<Command> {
        let mut heard = Vec::new();
        while let Ok(Some((channel, body))) = read_message(&mut sock, COMMAND) {
            if channel.is_some() {
                continue;
            }
            let (seq, command) =
                Command::read_tag_prefixed(&mut Cursor::new(&body), VERSION).unwrap();
            let mut opened = false;
            match &command {
                Command::Auth(_) => reply(
                    sock,
                    seq,
                    &pulse::AuthReply { version: 35, use_memfd: false, use_shm: false },
                ),
                Command::SetClientName(_) => {
                    reply(sock, seq, &pulse::SetClientNameReply { client_id: 1 });
                }
                Command::GetServerInfo => reply(
                    sock,
                    seq,
                    &pulse::ServerInfo {
                        default_source_name: has.source.map(CString::from),
                        default_sink_name: has.sink.map(CString::from),
                        ..Default::default()
                    },
                ),
                Command::GetSourceInfo(_) => reply(
                    sock,
                    seq,
                    &pulse::SourceInfo {
                        name: c"mic".into(),
                        monitor_of_sink_index: has.monitor.then_some(0),
                        ..Default::default()
                    },
                ),
                Command::CreateRecordStream(_) => {
                    reply(
                        sock,
                        seq,
                        &pulse::CreateRecordStreamReply {
                            channel: 3,
                            sink_name: Some(has.gives.into()),
                            ..Default::default()
                        },
                    );
                    opened = true;
                }
                Command::CreatePlaybackStream(_) => {
                    reply(
                        sock,
                        seq,
                        &pulse::CreatePlaybackStreamReply { channel: 3, ..Default::default() },
                    );
                    opened = true;
                }
                other => panic!("asked for {other:?}"),
            }
            for then in has.then.iter().chain(&has.more).filter(|_| opened) {
                pulse::write_command_message(&mut sock, u32::MAX, then, VERSION).unwrap();
            }
            heard.push(command);
        }
        heard
    }

    /// Opens a device on a made-up server, and gives what became of it and what was asked for.
    fn with<S: Send>(
        has: &Has,
        open: fn(UnixStream, &Key) -> Result<Device<S>, String>,
        then: impl FnOnce(&Device<S>),
    ) -> (Option<String>, Vec<Command>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        std::thread::scope(|s| {
            let server = s.spawn(move || serve(&theirs, has));
            let device = open(ours, &[0; KEY_LEN]);
            let why = device.as_ref().err().cloned();
            if let Ok(device) = &device {
                then(device);
            }
            drop(device);
            (why, server.join().unwrap())
        })
    }

    fn goes<S>(device: &Device<S>) {
        let start = Instant::now();
        while !device.signs.gone.load(Ordering::Relaxed) {
            assert!(start.elapsed() < Duration::from_secs(20), "it's still open");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_speakers_monitor_is_no_microphone() {
        for has in [Has { monitor: true, ..ALL }, Has { source: None, ..ALL }] {
            let (why, asked) = with(&has, microphone, |_| {});
            assert!(why.unwrap().starts_with("there's no microphone"));
            assert!(!asked.iter().any(|c| matches!(c, Command::CreateRecordStream(_))));
        }
    }

    #[test]
    fn a_recording_is_of_the_source_that_was_checked_and_stays_there() {
        let (why, asked) = with(&ALL, microphone, |_| {});
        assert_eq!(why, None);
        let Some(Command::CreateRecordStream(params)) = asked.last() else { panic!("{asked:?}") };
        assert_eq!(params.source_name.as_deref(), Some(c"mic"));
        assert!(params.flags.no_move);
    }

    #[test]
    fn a_recording_of_another_source_is_refused() {
        let (why, _) = with(&Has { gives: c"out.monitor", ..ALL }, microphone, |_| {});
        assert!(why.unwrap().contains("another source"));
    }

    #[test]
    fn speakers_that_take_more_at_once_get_it() {
        let attr = BufferAttr { target_length: 9600 * 8, ..open() };
        let then = Some(Command::PlaybackBufferAttrChanged(pulse::PlaybackBufferAttrChanged {
            stream_index: 3,
            buffer_attr: attr,
            sink_input_latency: 0,
        }));
        let more = Some(Command::Request(pulse::Request { channel: 3, length: 4096 * 8 }));
        let (why, _) = with(&Has { then, more, ..ALL }, speakers, |device| {
            let start = Instant::now();
            while device.signs.most.load(Ordering::Relaxed) != 4096 {
                assert!(start.elapsed() < Duration::from_secs(20), "it isn't asked for more");
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        assert_eq!(why, None);
    }

    #[test]
    fn a_device_that_is_moved_or_ended_has_gone() {
        let moved = Command::RecordStreamMoved(pulse::RecordStreamMovedParams {
            stream_index: 3,
            device_index: 1,
            device_name: c"out.monitor".into(),
            device_suspended: false,
            buffer_attr: open(),
            configured_source_latency: 0,
        });
        for then in [moved, Command::RecordStreamKilled(3)] {
            let (why, _) = with(&Has { then: Some(then), ..ALL }, microphone, goes);
            assert_eq!(why, None);
        }
        let then = Some(Command::PlaybackStreamKilled(3));
        assert_eq!(with(&Has { then, ..ALL }, speakers, goes).0, None);
    }

    #[test]
    fn made_up_speakers_are_none() {
        for sink in [Some(c"auto_null"), None] {
            let (why, _) = with(&Has { sink, ..ALL }, speakers, |_| {});
            assert!(why.unwrap().starts_with("there are none"));
        }
    }

    #[test]
    fn a_server_that_hangs_up_is_said() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || read_message(&mut &theirs, COMMAND).map(drop));
        let why = microphone(ours, &[0; KEY_LEN]).err().unwrap();
        server.join().unwrap().unwrap();
        assert!(why.starts_with("the sound server didn't let taskman in"), "{why}");
    }

    #[test]
    fn the_sound_server_is_found_where_programs_look_and_then_where_wsl_has_it() {
        let find = |vars: &[(&str, &str)], there: &[&str]| {
            let var = |name: &str| vars.iter().find(|v| v.0 == name).map(|v| v.1.into());
            server(var, |path| there.iter().any(|t| Path::new(t) == path))
        };
        let run = ("XDG_RUNTIME_DIR", "/run/user/1");
        let at = |path: &str| Ok(PathBuf::from(path));
        assert_eq!(
            find(&[run], &["/run/user/1/pulse/native", WSL]),
            at("/run/user/1/pulse/native")
        );
        assert_eq!(find(&[run, ("PULSE_SERVER", "")], &[WSL]), at(WSL));
        assert_eq!(find(&[("PULSE_RUNTIME_PATH", "/p"), run], &["/p/native"]), at("/p/native"));
        assert!(find(&[run], &[]).unwrap_err().starts_with("no sound server was found"));
        // What the user names is used, whether or not it's there.
        for named in ["unix:/s", "/s", "{0123abcd}unix:/s", "tcp:203.0.113.7 unix:/s"] {
            assert_eq!(find(&[("PULSE_SERVER", named)], &[WSL]), at("/s"), "{named}");
        }
        for named in ["tcp:203.0.113.7:4713", "acme-box"] {
            let why = find(&[("PULSE_SERVER", named), run], &[WSL]).unwrap_err();
            assert!(why.contains(named) && why.contains("isn't a socket"), "{why}");
        }
    }
}
