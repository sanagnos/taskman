//! PulseAudio's protocol, as much of it as a program that records or plays needs: the key check,
//! the commands and their answers. Each client has a thread that reads and one that writes.

use super::samples::{frame_len, span, supported};
use super::streams::{Out, Play, Rec, Shared};
use super::{KEY_LEN, Key};
use pulseaudio::protocol::stream::BufferAttr;
use pulseaudio::protocol::{self as pulse, Command, CommandReply, ProtocolError, PulseError};
use pulseaudio::protocol::{SampleFormat, SampleSpec};
use std::ffi::{CStr, CString};
use std::io::{BufReader, Cursor, Read};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

/// The newest version it says it speaks. From 34 a microphone's description has a field that the
/// crate leaves out.
const VERSION: u16 = 32;
const MICROPHONE: &CStr = c"taskman_microphone";
const SPEAKERS: &CStr = c"taskman_speakers";
/// How long the devices are said to take before they're open, in microseconds.
const LATENCY: u64 = 10_000;

/// The most streams a client may have at once; Claude Code and Codex have one a client.
pub const MOST_STREAMS: usize = 8;
/// The longest message before the key is checked, the longest command, and the longest sound.
const FIRST: usize = 4 << 10;
const COMMAND: usize = 64 << 10;
const SOUND: usize = pulse::MAX_MEMBLOCKQ_LENGTH;

/// A message: the stream its sound is for, or None for a command.
type Message = (Option<u32>, Vec<u8>);

/// None at the end of the connection. The header is read by hand: the crate's `read_descriptor`
/// drops flags it doesn't know, shared memory's among them. How sound says where in the stream it
/// goes isn't looked at: no program seen says anything but "next".
fn read_message(r: &mut impl Read, command: usize) -> Result<Option<Message>, String> {
    let mut head = [0; pulse::DESCRIPTOR_SIZE];
    if r.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    let word = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let (len, channel, flags) = (word(0) as usize, word(4), word(16));
    let channel = (channel != u32::MAX).then_some(channel);
    if len > if channel.is_some() { SOUND } else { command } {
        return Err(format!("sent a message of {len} bytes, which is too long"));
    }
    // The lowest byte says how sound is placed; the rest is about shared memory.
    if flags > 0xff {
        return Err("used shared memory, which it was refused".into());
    }
    // Grows as the bytes come: a length alone takes no memory.
    let mut body = Vec::new();
    match r.take(len as u64).read_to_end(&mut body) {
        Ok(read) if read == len => Ok(Some((channel, body))),
        _ => Ok(None),
    }
}

/// Compares every byte whatever differs, so the time taken says nothing about the key.
fn is_key(given: &[u8], key: &Key) -> bool {
    given.len() == KEY_LEN && given.iter().zip(key).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

/// Serves one client until it leaves or breaks a rule, which is the error.
pub fn client(id: u32, sock: UnixStream, key: &Key, shared: &Arc<Shared>) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let mut direct = sock.try_clone().map_err(io)?;
    let out = sock.try_clone().map_err(io)?;
    sock.set_read_timeout(Some(Duration::from_secs(10))).map_err(io)?;
    let mut r = BufReader::new(sock);

    // Nothing else is answered, or read as anything but a first message, before the key.
    let Some((None, first)) = read_message(&mut r, FIRST)? else {
        return Err("refused: it said nothing, or sent sound before the key".into());
    };
    let (seq, version) =
        match Command::read_tag_prefixed(&mut Cursor::new(first), pulse::MIN_VERSION) {
            Ok((seq, Command::Auth(auth)))
                if is_key(&auth.cookie, key) && auth.version >= pulse::MIN_VERSION =>
            {
                (seq, auth.version.min(VERSION))
            }
            Ok((seq, _)) | Err(ProtocolError::Unimplemented(seq, _)) => {
                let _ = pulse::write_error(&mut direct, seq, &PulseError::AccessDenied);
                return Err("refused: no key, or a wrong one".into());
            }
            Err(e) => return Err(format!("refused: {e}")),
        };
    r.get_ref().set_read_timeout(None).map_err(io)?;

    let out = Arc::new(Out::new(out, version));
    let mut client = Client {
        id,
        out: out.clone(),
        who: format!("#{id}"),
        alsa: false,
        next: 0,
        told: false,
        shared: shared.clone(),
    };
    std::thread::spawn(move || out.write_all());
    client.reply(seq, &pulse::AuthReply { version: VERSION, use_memfd: false, use_shm: false });

    while let Some((channel, body)) = read_message(&mut r, COMMAND)? {
        if let Some(channel) = channel {
            if let Some(play) = shared.streams().play.get_mut(&(id, channel)) {
                play.write(&body);
            }
            continue;
        }
        match Command::read_tag_prefixed(&mut Cursor::new(body), version) {
            Ok((seq, command)) => client.command(seq, command),
            Err(ProtocolError::Unimplemented(seq, tag)) => client.refuse(seq, &tag),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

struct Client {
    id: u32,
    out: Arc<Out>,
    /// For the log.
    who: String,
    /// It's ALSA's PulseAudio plugin (`Client::early_timing`).
    alsa: bool,
    /// Its next stream's channel.
    next: u32,
    /// A command it was refused has been logged.
    told: bool,
    shared: Arc<Shared>,
}

/// However its thread ends, a panic included, a client's streams go with it, or the microphone
/// would stay open for nobody.
impl Drop for Client {
    fn drop(&mut self) {
        self.out.close();
        let Self { id, who, shared, .. } = &*self;
        let mut streams = shared.streams();
        streams.rec.retain(|key, rec| {
            let stays = key.0 != *id;
            if !stays {
                shared.end_rec(who, rec);
            }
            stays
        });
        streams.play.retain(|key, play| {
            let stays = key.0 != *id;
            if !stays {
                shared.end_play(who, play);
            }
            stays
        });
        drop(streams);
        shared.changed();
    }
}

/// Whether a request is for the only device there is: by number, by name, or as the default.
fn is_ours(index: Option<u32>, name: Option<&CString>, own: &CStr, default: &CStr) -> bool {
    match (index, name) {
        (Some(index), _) => index == 0,
        (None, Some(name)) => [own, default].contains(&name.as_c_str()),
        (None, None) => true,
    }
}

fn is_speakers(index: Option<u32>, name: Option<&CString>) -> bool {
    is_ours(index, name, SPEAKERS, pulse::DEFAULT_SINK)
}

fn is_microphone(index: Option<u32>, name: Option<&CString>) -> bool {
    is_ours(index, name, MICROPHONE, pulse::DEFAULT_SOURCE)
}

fn device_spec(channels: u8) -> SampleSpec {
    SampleSpec { format: SampleFormat::Float32Le, channels, sample_rate: 48_000 }
}

fn pcm() -> pulse::FormatInfo {
    pulse::FormatInfo::new(pulse::FormatEncoding::Pcm)
}

impl Client {
    fn reply(&self, seq: u32, reply: &impl CommandReply) {
        let mut b = Vec::new();
        match pulse::write_reply_message(&mut b, seq, reply, self.out.version) {
            Ok(()) => self.out.send(b),
            Err(_) => self.error(seq, PulseError::Internal),
        }
    }

    fn error(&self, seq: u32, error: PulseError) {
        let mut b = Vec::new();
        if pulse::write_error(&mut b, seq, &error).is_ok() {
            self.out.send(b);
        }
    }

    fn refuse(&mut self, seq: u32, what: &impl std::fmt::Debug) {
        if !std::mem::replace(&mut self.told, true) {
            (self.shared.log)(&format!("{} asked for {what:?}, which isn't offered", self.who));
        }
        self.error(seq, PulseError::NotSupported);
    }

    /// Answers with what `f` makes of the stream, or that there's no such stream.
    fn play<R: CommandReply>(&self, seq: u32, channel: u32, f: impl FnOnce(&mut Play) -> R) {
        let reply = self.shared.streams().play.get_mut(&(self.id, channel)).map(f);
        match reply {
            Some(reply) => self.reply(seq, &reply),
            None => self.error(seq, PulseError::NoEntity),
        }
    }

    fn rec<R: CommandReply>(&self, seq: u32, channel: u32, f: impl FnOnce(&mut Rec) -> R) {
        let reply = self.shared.streams().rec.get_mut(&(self.id, channel)).map(f);
        match reply {
            Some(reply) => self.reply(seq, &reply),
            None => self.error(seq, PulseError::NoEntity),
        }
    }

    /// For the commands answered by an empty reply. It's sent before `f` runs, so that what `f`
    /// sends comes after it.
    fn play_ack(&self, seq: u32, channel: u32, f: impl FnOnce(&mut Play)) {
        match self.shared.streams().play.get_mut(&(self.id, channel)) {
            Some(play) => {
                self.out.ack(seq);
                f(play);
            }
            None => self.error(seq, PulseError::NoEntity),
        }
        self.shared.changed();
    }

    fn rec_ack(&self, seq: u32, channel: u32, f: impl FnOnce(&mut Rec)) {
        match self.shared.streams().rec.get_mut(&(self.id, channel)) {
            Some(rec) => {
                self.out.ack(seq);
                f(rec);
            }
            None => self.error(seq, PulseError::NoEntity),
        }
        self.shared.changed();
    }

    fn speakers(&self) -> pulse::SinkInfo {
        let running = self.shared.streams().play.values().any(|p| !p.corked);
        pulse::SinkInfo {
            name: SPEAKERS.into(),
            description: Some(c"Speakers, through taskman".into()),
            state: if running { pulse::SinkState::Running } else { pulse::SinkState::Idle },
            sample_spec: device_spec(2),
            channel_map: pulse::ChannelMap::stereo(),
            cvolume: pulse::ChannelVolume::norm(2),
            base_volume: pulse::Volume::NORM,
            flags: pulse::SinkFlags::LATENCY | pulse::SinkFlags::HARDWARE,
            driver: Some(c"taskman".into()),
            formats: vec![pcm()],
            ..Default::default()
        }
    }

    fn microphone(&self) -> pulse::SourceInfo {
        let running = self.shared.streams().rec.values().any(|r| !r.corked);
        pulse::SourceInfo {
            name: MICROPHONE.into(),
            description: Some(c"Microphone, through taskman".into()),
            state: if running { pulse::SourceState::Running } else { pulse::SourceState::Idle },
            sample_spec: device_spec(1),
            channel_map: pulse::ChannelMap::mono(),
            cvolume: pulse::ChannelVolume::norm(1),
            base_volume: pulse::Volume::NORM,
            flags: pulse::SourceFlags::LATENCY | pulse::SourceFlags::HARDWARE,
            driver: Some(c"taskman".into()),
            formats: vec![pcm()],
            ..Default::default()
        }
    }

    fn command(&mut self, seq: u32, command: Command) {
        match command {
            Command::SetClientName(props) => {
                self.name(&props);
                self.reply(seq, &pulse::SetClientNameReply { client_id: self.id });
            }
            Command::GetServerInfo => self.reply(
                seq,
                &pulse::ServerInfo {
                    server_name: Some(c"pulseaudio".into()),
                    server_version: Some(c"17.0.0".into()),
                    user_name: Some(c"taskman".into()),
                    host_name: Some(c"taskman".into()),
                    sample_spec: device_spec(2),
                    cookie: 1,
                    default_sink_name: Some(SPEAKERS.into()),
                    default_source_name: Some(MICROPHONE.into()),
                    channel_map: pulse::ChannelMap::stereo(),
                },
            ),
            Command::GetSinkInfoList => self.reply(seq, &vec![self.speakers()]),
            Command::GetSourceInfoList => self.reply(seq, &vec![self.microphone()]),
            Command::GetSinkInfo(q) if is_speakers(q.index, q.name.as_ref()) => {
                self.reply(seq, &self.speakers());
            }
            Command::GetSourceInfo(q) if is_microphone(q.index, q.name.as_ref()) => {
                self.reply(seq, &self.microphone());
            }
            Command::LookupSink(name) if is_speakers(None, Some(&name)) => {
                self.reply(seq, &pulse::LookupReply(0));
            }
            Command::LookupSource(name) if is_microphone(None, Some(&name)) => {
                self.reply(seq, &pulse::LookupReply(0));
            }
            Command::GetSinkInfo(_)
            | Command::GetSourceInfo(_)
            | Command::LookupSink(_)
            | Command::LookupSource(_) => self.error(seq, PulseError::NoEntity),
            // Empty lists, which are empty replies; and what makes no difference here.
            Command::GetCardInfoList
            | Command::GetModuleInfoList
            | Command::GetClientInfoList
            | Command::GetSinkInputInfoList
            | Command::GetSourceOutputInfoList
            | Command::GetSampleInfoList
            | Command::Subscribe(_)
            | Command::UpdateClientProplist(_)
            | Command::UpdatePlaybackStreamProplist(_)
            | Command::UpdateRecordStreamProplist(_)
            | Command::SetPlaybackStreamName(_)
            | Command::SetRecordStreamName(_) => self.out.ack(seq),

            Command::CreateRecordStream(q) => self.create_rec(seq, &q),
            Command::CreatePlaybackStream(q) => self.create_play(seq, &q),
            Command::DeleteRecordStream(channel) => {
                let gone = self.shared.streams().rec.remove(&(self.id, channel));
                match gone {
                    Some(rec) => {
                        self.out.ack(seq);
                        self.shared.end_rec(&self.who, &rec);
                    }
                    None => self.error(seq, PulseError::NoEntity),
                }
                self.shared.changed();
            }
            Command::DeletePlaybackStream(channel) => {
                let gone = self.shared.streams().play.remove(&(self.id, channel));
                match gone {
                    Some(play) => {
                        self.out.ack(seq);
                        self.shared.end_play(&self.who, &play);
                    }
                    None => self.error(seq, PulseError::NoEntity),
                }
                self.shared.changed();
            }
            Command::CorkRecordStream(q) => self.rec_ack(seq, q.channel, |r| r.cork(q.cork)),
            Command::FlushRecordStream(channel) => self.rec_ack(seq, channel, Rec::flush),
            Command::CorkPlaybackStream(q) => self.play_ack(seq, q.channel, |p| {
                p.corked = q.cork;
                p.request();
            }),
            Command::FlushPlaybackStream(channel) => self.play_ack(seq, channel, Play::flush),
            Command::TriggerPlaybackStream(channel) => self.play_ack(seq, channel, Play::start),
            Command::PrebufPlaybackStream(channel) => {
                self.play_ack(seq, channel, |p| p.playing = false);
            }
            Command::DrainPlaybackStream(channel) => {
                // Answered by the stream, once it has played.
                match self.shared.streams().play.get_mut(&(self.id, channel)) {
                    Some(play) => play.drain(seq),
                    None => self.error(seq, PulseError::NoEntity),
                }
            }
            Command::GetRecordLatency(q) => self.rec(seq, q.channel, |r| pulse::RecordLatency {
                sink_usec: 0,
                source_usec: self.shared.heard_after.load(Ordering::Relaxed),
                playing: !r.corked,
                local_time: q.now,
                remote_time: SystemTime::now(),
                write_offset: signed(r.sent),
                read_offset: signed(r.sent),
            }),
            Command::GetPlaybackLatency(q) => {
                self.play(seq, q.channel, |p| pulse::PlaybackLatency {
                    sink_usec: self.shared.played_after.load(Ordering::Relaxed),
                    source_usec: 0,
                    playing: p.playing && !p.corked,
                    local_time: q.now,
                    remote_time: SystemTime::now(),
                    write_offset: signed(p.written),
                    read_offset: signed(p.read),
                    underrun_for: if p.playing { 0 } else { p.dry_for },
                    playing_for: if p.playing { p.playing_for } else { 0 },
                });
            }
            Command::SetRecordStreamBufferAttr(q) => self.rec(seq, q.index, |r| {
                r.fragment = fragment(q.buffer_attr.fragment_size, &r.spec);
                pulse::SetRecordStreamBufferAttrReply {
                    buffer_attr: rec_attr(r.fragment),
                    configured_source_latency: LATENCY,
                }
            }),
            Command::SetPlaybackStreamBufferAttr(q) => {
                self.play(seq, q.index, |p| {
                    p.attr = play_attr(&q.buffer_attr, &p.spec);
                    pulse::SetPlaybackStreamBufferAttrReply {
                        buffer_attr: p.attr,
                        configured_sink_latency: LATENCY,
                    }
                });
                if let Some(play) = self.shared.streams().play.get_mut(&(self.id, q.index)) {
                    play.request();
                }
            }
            // Loading modules, volumes, moving and killing streams, samples: one microphone and
            // one speaker is all there is.
            other => self.refuse(seq, &other.tag()),
        }
    }

    fn name(&mut self, props: &pulse::Props) {
        let get = |prop| props.get(prop).map(String::from_utf8_lossy);
        let app = get(pulse::Prop::ApplicationName).unwrap_or_default();
        self.alsa = app.starts_with("ALSA plug-in");
        let name = get(pulse::Prop::ApplicationProcessBinary).unwrap_or(app);
        // The box's text: only plain characters go to the log.
        let name = name.chars().filter(char::is_ascii_graphic).take(40).collect::<String>();
        self.who = format!("#{} {name}", self.id);
    }

    /// Why a stream can't be made, if it can't.
    fn no_stream(&self, ours: bool, spec: &SampleSpec, channels: u8) -> Option<PulseError> {
        let streams = self.shared.streams();
        if !ours {
            Some(PulseError::NoEntity)
        } else if !supported(spec) || channels != spec.channels {
            Some(PulseError::NotSupported)
        } else if streams.of(self.id) >= MOST_STREAMS {
            Some(PulseError::TooLarge)
        } else {
            streams.closing.then_some(PulseError::ConnectionTerminated)
        }
    }

    fn channel(&mut self) -> u32 {
        let channel = self.next;
        self.next = self.next.wrapping_add(1);
        channel
    }

    fn create_rec(&mut self, seq: u32, q: &pulse::RecordStreamParams) {
        let ours = is_microphone(q.source_index, q.source_name.as_ref());
        if let Some(e) = self.no_stream(ours, &q.sample_spec, q.channel_map.num_channels()) {
            return self.error(seq, e);
        }
        let channel = self.channel();
        let fragment = fragment(q.buffer_attr.fragment_size, &q.sample_spec);
        // Answered before the stream runs: a client drops sound for one it doesn't know of yet.
        self.reply(
            seq,
            &pulse::CreateRecordStreamReply {
                channel,
                stream_index: channel,
                buffer_attr: rec_attr(fragment),
                sample_spec: q.sample_spec,
                channel_map: q.channel_map,
                stream_latency: LATENCY,
                sink_index: 0,
                sink_name: Some(MICROPHONE.into()),
                suspended: false,
                format: pcm(),
            },
        );
        let (rate, piece) = (q.sample_spec.sample_rate, millis(fragment, &q.sample_spec));
        (self.shared.log)(&format!("{} records at {rate} Hz, {piece} ms at once", self.who));
        let rec = Rec::new(self.out.clone(), q.sample_spec, q.flags.start_corked, fragment);
        self.shared.streams().rec.insert((self.id, channel), rec);
        self.shared.changed();
    }

    fn create_play(&mut self, seq: u32, q: &pulse::PlaybackStreamParams) {
        let ours = is_speakers(q.sink_index, q.sink_name.as_ref());
        if let Some(e) = self.no_stream(ours, &q.sample_spec, q.channel_map.num_channels()) {
            return self.error(seq, e);
        }
        let channel = self.channel();
        let attr = play_attr(&q.buffer_attr, &q.sample_spec);
        self.reply(
            seq,
            &pulse::CreatePlaybackStreamReply {
                channel,
                stream_index: channel,
                requested_bytes: attr.target_length,
                buffer_attr: attr,
                sample_spec: q.sample_spec,
                channel_map: q.channel_map,
                stream_latency: LATENCY,
                sink_index: 0,
                sink_name: Some(SPEAKERS.into()),
                suspended: false,
                format: pcm(),
            },
        );
        if self.alsa {
            self.early_timing(seq);
        }
        let ms = |bytes: u32| millis(bytes as usize, &q.sample_spec);
        (self.shared.log)(&format!(
            "{} plays at {} Hz, {} ms ahead, from {} ms, asked for by {} ms",
            self.who,
            q.sample_spec.sample_rate,
            ms(attr.target_length),
            ms(attr.pre_buffering),
            ms(attr.minimum_request_length),
        ));
        let corked = q.flags.start_corked;
        let play = Play::new(self.out.clone(), channel, q.sample_spec, attr, corked);
        self.shared.streams().play.insert((self.id, channel), play);
        self.shared.changed();
    }

    /// Answers a new stream's first question about timing before it's asked. ALSA's plugin takes
    /// "no timing yet" for a fatal error (alsa-plugins issue 65; Ubuntu 24.04 has it), which is
    /// what a program gets that asks how far a stream has played before the first answer is back,
    /// a round trip over ssh later. The plugin's library asks as soon as the stream is made, with
    /// the next number, and the plugin does nothing else meanwhile, so the answer can go along
    /// with the stream. The one to the question itself comes to a number already answered, which
    /// the library passes over, as it does this one where a version asks nothing.
    ///
    /// It narrows a race and is no guarantee: the program may still ask in the moment between the
    /// library reading the stream's answer and this one. And it relies on how the library numbers
    /// its questions and on the name the plugin gives itself (`Client::name`); if either changes,
    /// the error is back as it was. Only to the plugin, as another client may have asked something
    /// else with that number. docs/design.md has what was measured.
    fn early_timing(&self, seq: u32) {
        // Both times the same, and before the client's own clock whatever that says: it reads
        // them as clocks that agree and no time on the way.
        let start = SystemTime::UNIX_EPOCH;
        self.reply(
            seq.wrapping_add(1),
            &pulse::PlaybackLatency {
                sink_usec: 0,
                source_usec: 0,
                playing: false,
                local_time: start,
                remote_time: start,
                write_offset: 0,
                read_offset: 0,
                underrun_for: 0,
                playing_for: 0,
            },
        );
    }
}

fn millis(bytes: usize, spec: &SampleSpec) -> usize {
    bytes / frame_len(spec) * 1000 / spec.sample_rate as usize
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn attr_len(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// How much sound a recording client gets at once: what it asks for, within limits, or 40 ms.
fn fragment(asked: u32, spec: &SampleSpec) -> usize {
    if asked == u32::MAX || asked == 0 {
        return span(40, spec);
    }
    let len = frame_len(spec);
    (asked as usize / len * len).clamp(span(5, spec), span(2000, spec))
}

fn rec_attr(fragment: usize) -> BufferAttr {
    let max_length = attr_len(pulse::MAX_MEMBLOCKQ_LENGTH);
    BufferAttr { max_length, fragment_size: attr_len(fragment), ..Default::default() }
}

/// What a playing client asks for, in whole frames and within limits, with PulseAudio's rules
/// for what it leaves open, except that the buffer is half a second then, not two.
fn play_attr(asked: &BufferAttr, spec: &SampleSpec) -> BufferAttr {
    let len = frame_len(spec);
    let most = pulse::MAX_MEMBLOCKQ_LENGTH / len * len;
    let or = |v: u32, open: usize| if v == u32::MAX { open } else { v as usize / len * len };
    let max = or(asked.max_length, most).clamp(len * 2, most);
    let target = or(asked.target_length, span(500, spec)).clamp(len * 2, max);
    let half = max / 2 / len * len;
    let least = (target / 4).min(span(20, spec)) / len * len;
    let least = or(asked.minimum_request_length, least).clamp(len, half);
    let target = target.max(least * 2);
    let full = target + len - least;
    let before = or(asked.pre_buffering, full).min(full);
    BufferAttr {
        max_length: attr_len(max),
        target_length: attr_len(target),
        pre_buffering: attr_len(before),
        minimum_request_length: attr_len(least),
        fragment_size: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn attr(max: u32, target: u32, before: u32, least: u32) -> BufferAttr {
        BufferAttr {
            max_length: max,
            target_length: target,
            pre_buffering: before,
            minimum_request_length: least,
            fragment_size: 0,
        }
    }

    #[test]
    fn a_client_gets_the_buffer_it_asks_for() {
        // Claude Code's: 100 ms, starting at 75, asked for by 25.
        let spec = device_spec(2);
        let got = play_attr(&attr(4 << 20, 38_400, 28_800, 9_600), &spec);
        assert_eq!(got, attr(4 << 20, 38_400, 28_800, 9_600));
        let open = play_attr(&attr(u32::MAX, u32::MAX, u32::MAX, u32::MAX), &spec);
        assert_eq!(open, attr(4 << 20, 192_000, 192_008 - 7_680, 7_680));
        assert_eq!(fragment(9_600, &spec), 9_600);
        assert_eq!(fragment(u32::MAX, &spec), 15_360);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn any_buffer_asked_for_can_be_filled_and_played(
            max: u32, target: u32, before: u32, least: u32, piece: u32,
            channels in 1u8..=8, sample_rate in 4_000u32..=192_000, wide: bool,
        ) {
            let format = if wide { SampleFormat::S32Le } else { SampleFormat::S24Le };
            let spec = SampleSpec { format, channels, sample_rate };
            let len = attr_len(frame_len(&spec));
            for asked in [attr(max, target, before, least), attr(u32::MAX, target % 9, 0, least)] {
                let got = play_attr(&asked, &spec);
                let all = [
                    got.max_length, got.target_length, got.pre_buffering,
                    got.minimum_request_length,
                ];
                prop_assert!(all.iter().all(|v| v % len == 0), "{:?}", got);
                prop_assert!(got.max_length as usize <= pulse::MAX_MEMBLOCKQ_LENGTH);
                prop_assert!(got.target_length <= got.max_length);
                prop_assert!(got.pre_buffering <= got.target_length, "it could never start");
                prop_assert!(got.minimum_request_length >= len);
                prop_assert!(got.minimum_request_length * 2 <= got.target_length);
            }
            let piece = fragment(piece, &spec);
            prop_assert!(piece > 0 && piece.is_multiple_of(frame_len(&spec)));
        }

        #[test]
        fn any_bytes_are_read_as_a_message_or_refused(bytes: Vec<u8>) {
            if let Ok(Some((_, body))) = read_message(&mut bytes.as_slice(), COMMAND) {
                prop_assert!(body.len() + pulse::DESCRIPTOR_SIZE <= bytes.len());
            }
        }
    }
}
