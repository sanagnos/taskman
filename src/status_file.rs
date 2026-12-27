//! The status record each session's hooks write (`taskman hook`) and everything else reads: the
//! TUI's poll, `taskman status`, `taskman resume` and the leftovers check at startup.
//!
//! Sessions run the installed binary's hook, which after a background update is newer than the TUI
//! reading its file, and a debug build often runs beside the installed one. So the record must stay
//! readable both ways: add fields, never rename or remove them, and read whatever a field holds
//! without failing the record. A change an older release can't read is breaking under the 0.x rule.

use crate::store::{self, Ticket};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What the session's last hook said it's doing.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum HookState {
    Idle,
    Working,
    Needs,
    Done,
    Ended,
    /// A word this release doesn't know, from a newer one, or none: read as idle.
    #[default]
    #[serde(other)]
    Unknown,
}

impl HookState {
    /// The state `taskman hook <word>` reports.
    pub fn from_word(word: &str) -> Self {
        lenient_value(Value::from(word))
    }

    /// What the sidebar, the pane header and `taskman status` call the state.
    pub fn word(self) -> &'static str {
        match self {
            HookState::Working => "working",
            HookState::Needs => "needs you",
            HookState::Done => "your turn",
            HookState::Ended => "exited",
            HookState::Idle | HookState::Unknown => "idle",
        }
    }
}

/// What a session that hasn't started is called, beside `HookState::word`.
pub const NOT_STARTED: &str = "not started";

/// Why a "needs" session waits on the user, or that the user stopped a "done" one's turn.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// A permission prompt, which one key answers, so the TUI may clear it as soon as that key is
    /// pressed (`app::poll::prompt_key`).
    Permission,
    /// Written with "done": the user stopped the turn (Codex's Interrupt hook).
    Stopped,
    /// Questions, a plan, or a prompt of a kind taskman doesn't know: only a hook clears it.
    #[serde(other)]
    Question,
}

/// A session's status file. Every field may be missing or hold something else, as an older or
/// newer release wrote it; it then reads as its default.
///
/// The fields are in alphabetical order, the order `serde_json::Value` wrote them in before this
/// struct, so the file is the same byte for byte.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct Record {
    /// The subagent whose permission prompt it is (the hook's `agent_id`); none for the session's
    /// own. It tells what answers the prompt from what else the session does meanwhile
    /// (`hook::still_asked`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// How many tasks the CLI said it still ran in the background as its turn ended
    /// (`Cli::background_tasks`): subagents and the like, which have no process under it, so
    /// the session isn't put to sleep under them (`app::sleep`). Only a turn's end sets or
    /// clears it, and every record until the next one repeats it (`hook::background`); written
    /// only when there are some. A release from before it reads the record as one without it.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub background: Option<u32>,
    /// What the session does beside this permission prompt, a background subagent's, which stays
    /// open (`hook::still_asked`): "done" once a turn has ended since, "working" once one has
    /// begun. The record is that event's too, and no new prompt.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub beside: Option<HookState>,
    /// What a permission prompt asks to run: the tool's command, path or input, as the CLI's
    /// PermissionRequest hook gave it, cut short. Untrusted text; written for "needs" only.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// Which start of the session wrote it (the hook's `--launch`, or `TASKMAN_LAUNCH` for a
    /// session an older taskman started), so the TUI can tell a record of an earlier one written
    /// late (`app::TicketView::takes`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub launch: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub message: String,
    /// The session's name (the hook's `--name`, or `TASKMAN_SESSION_NAME` for a session an older
    /// taskman started), which `taskman status` shows agents; sessions a much older taskman
    /// started have none.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The user's last prompt, by when it came, in milliseconds since the epoch: every record
    /// repeats it until the next, so the TUI can tell a prompt of theirs it hasn't seen from the
    /// turns other sessions start. Only for a CLI that's told of messages by a hook
    /// (`Cli::told_by_hook`), as is `stopped`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prompted: Option<i64>,
    /// Written for "needs", where older hooks write none, which reads as a question, and for a
    /// turn the user stopped.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// The CLI's conversation id, written as `null` when the hook wasn't told one.
    #[serde(default, deserialize_with = "lenient")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub state: HookState,
    /// Whether the user has stopped a turn, by its Interrupt hook, and not prompted since.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// The tool a permission prompt asks to use.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// When the hook wrote it, in seconds since the epoch.
    #[serde(default, deserialize_with = "lenient")]
    pub ts: i64,
}

impl Record {
    /// Whether the session waits on a permission prompt, rather than on something only a hook
    /// clears.
    pub fn permission(&self) -> bool {
        self.reason == Some(Reason::Permission)
    }
}

impl std::fmt::Display for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).map_err(|_| std::fmt::Error)?)
    }
}

/// A field as its type, or its default when it holds something else: a record with one odd field
/// still says what the rest do.
pub(crate) fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(lenient_value(Value::deserialize(d)?))
}

pub(crate) fn lenient_value<T: DeserializeOwned + Default>(v: Value) -> T {
    T::deserialize(v).unwrap_or_default()
}

/// A record from a status file's text. None when it isn't JSON, as while a file is half written by
/// something that doesn't rename it into place; JSON that isn't an object reads as an empty record.
pub fn parse(text: &str) -> Option<Record> {
    match serde_json::from_str(text).ok()? {
        // Through a `Value`, so a key given twice is the last one, not an error.
        v @ Value::Object(_) => Some(lenient_value(v)),
        _ => Some(Record::default()),
    }
}

/// The file beside the status file `path` where the TUI says what the sidebar shows instead of the
/// record's "needs you" (`TicketView::note_shown`), a word as the record has it: no hook runs when
/// a permission prompt is answered. For `taskman status`, which has no screen or keys to go by.
pub fn shown(path: &Path) -> PathBuf {
    path.with_extension("shown")
}

/// What the file `shown` says of the record at `path`: nothing when it's older, from a prompt
/// before this one, as when taskman quit since or `taskman resume` runs the session.
pub fn shown_instead(path: &Path) -> Option<HookState> {
    let file = shown(path);
    let at = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if at(&file)? < at(path)? {
        return None;
    }
    Some(HookState::from_word(std::fs::read_to_string(file).ok()?.trim()))
}

/// The record at `path`, if there's one to read.
pub fn read(path: &Path) -> Option<Record> {
    parse(&std::fs::read_to_string(path).ok()?)
}

/// Writes `record` to `path` whole: to a file beside it, then renamed over it. The file is this
/// process's own, since two hooks of one session can fire at once and a shared name lets one
/// rename the other's half-written file.
pub fn write(path: &Path, record: &Record) -> std::io::Result<()> {
    write_whole(path, &record.to_string())
}

/// Writes `text` to `path` whole, as `write` does a record: the files beside a status file that
/// other processes read while a session's commands write them (`limits::save`).
pub(crate) fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = temp_beside(path);
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

/// A new name beside `path` for a file written whole. The process id keeps apart the writers that
/// can write one file at once: the TUI and a session's hook or status line, or two hooks. The
/// count keeps two writes of one process apart too, which none makes today: the TUI writes these
/// files on its UI thread only.
fn temp_beside(path: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_extension(format!("{}-{n}.tmp", std::process::id()))
}

/// Removes the files `write_whole` writes first and renames into place that are still there and
/// older than `older`, in each project's folder under `status_dir`: what a run that was ended
/// between the two left (Claude Code ends a status line run still going when the next is due).
/// Only old ones, as a session running in another terminal may be writing one now.
pub fn remove_stale_temps(status_dir: &Path, older: std::time::Duration) {
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
    for project in entries(status_dir).filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        for file in entries(&project.path()) {
            let stale = file.metadata().is_ok_and(|m| {
                m.is_file() && m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|a| a > older))
            });
            if stale && file.path().extension().is_some_and(|e| e == "tmp") {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

/// The names of the sessions of `tickets` that run now, as their hooks recorded them, which
/// `store::session_name` mustn't give another session. `running` says which run: a command asks
/// each one's owner file (`resume::runs`), as only a process holding it runs one. `dir` is the
/// status folder (`store::status_dir`). The TUI goes by its own panes instead
/// (`App::qualified`): a session it just started has a name before its first hook writes it.
pub fn running_names<'a>(
    dir: &Path,
    tickets: impl IntoIterator<Item = &'a Ticket>,
    running: impl Fn(&Ticket) -> bool,
) -> Vec<String> {
    tickets
        .into_iter()
        .filter_map(|t| {
            // The record first: asking whether a session runs can take a few milliseconds.
            let name = read(&store::status_file_in(dir, &t.repo, &t.key))?.name?;
            running(t).then_some(name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn each_whole_write_has_its_own_temporary_file() {
        let path = Path::new("/state/acme/ENG-52.limits");
        let (a, b) = (temp_beside(path), temp_beside(path));
        assert_ne!(a, b);
        for tmp in [&a, &b] {
            assert_eq!(tmp.parent(), path.parent());
            let name = tmp.file_name().unwrap().to_str().unwrap();
            let pid = format!("ENG-52.{}-", std::process::id());
            assert!(name.starts_with(&pid) && name.ends_with(".tmp"), "{name}");
        }
        // Written whole all the same.
        let dir = crate::store::scratch::dir().join("whole");
        let file = dir.join("ENG-52.limits");
        write_whole(&file, "one").unwrap();
        write_whole(&file, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
    }

    /// The record as releases up to v0.1.10 wrote it: a `Value` built field by field.
    fn as_v0_1_10(r: &Record) -> String {
        let state = serde_json::to_value(r.state).unwrap();
        let mut v =
            json!({ "state": state, "session_id": r.session_id, "message": r.message, "ts": r.ts });
        if let Some(name) = &r.name {
            v["name"] = json!(name);
        }
        if let Some(reason) = r.reason {
            v["reason"] = serde_json::to_value(reason).unwrap();
        }
        if let Some(launch) = &r.launch {
            v["launch"] = json!(launch);
        }
        // Added since: fields an older release never wrote, so absent when none.
        for (field, value) in [("tool", &r.tool), ("input", &r.input), ("agent", &r.agent)] {
            if let Some(value) = value {
                v[field] = json!(value);
            }
        }
        if let Some(tasks) = r.background {
            v["background"] = json!(tasks);
        }
        if let Some(at) = r.prompted {
            v["prompted"] = json!(at);
        }
        if r.stopped {
            v["stopped"] = json!(true);
        }
        if let Some(beside) = r.beside {
            v["beside"] = json!(beside);
        }
        v.to_string()
    }

    /// The record as the release before `background` reads it (v0.1.48's `Record`, field for
    /// field): sessions run the installed hook, which can be newer than the TUI that reads its
    /// file.
    #[derive(Deserialize, PartialEq, Debug, Default)]
    struct Before {
        #[serde(default, deserialize_with = "lenient")]
        input: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        launch: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        message: String,
        #[serde(default, deserialize_with = "lenient")]
        name: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        reason: Option<Reason>,
        #[serde(default, deserialize_with = "lenient")]
        session_id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        state: HookState,
        #[serde(default, deserialize_with = "lenient")]
        tool: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        ts: i64,
    }

    /// A turn's end with tasks still running in the background is, to a TUI from before the
    /// field, the turn's end it always was: every field it knows reads as written, and the new
    /// one is passed over. To this one, a record without it, or with anything else under it,
    /// has none.
    #[test]
    fn an_older_release_reads_a_record_with_background_tasks_as_one_without() {
        let r = Record {
            background: Some(3),
            state: HookState::Done,
            session_id: Some("5f0c-11".into()),
            message: "Started the three reviews".into(),
            ts: 1760000000,
            launch: Some("4242-1".into()),
            name: Some("acme/lead".into()),
            ..Record::default()
        };
        let text = r.to_string();
        assert_eq!(
            text,
            r#"{"background":3,"launch":"4242-1","message":"Started the three reviews","name":"acme/lead","session_id":"5f0c-11","state":"done","ts":1760000000}"#
        );
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            lenient_value::<Before>(v),
            Before {
                state: HookState::Done,
                session_id: Some("5f0c-11".into()),
                message: "Started the three reviews".into(),
                ts: 1760000000,
                launch: Some("4242-1".into()),
                name: Some("acme/lead".into()),
                ..Before::default()
            }
        );
        assert_eq!(parse(&text), Some(r));
        // None is not written, so every other record is byte for byte what it was.
        let none = Record { state: HookState::Done, ts: 1, ..Record::default() };
        assert!(!none.to_string().contains("background"));
        for odd in [r#""3""#, "-1", "2.5", "4294967296", "true", "[3]", "null"] {
            let text = format!(r#"{{"background":{odd},"state":"done","ts":7}}"#);
            let r = parse(&text).unwrap();
            assert_eq!((r.background, r.state, r.ts), (None, HookState::Done, 7), "{odd}");
        }
    }

    #[test]
    fn writes_what_older_releases_wrote() {
        let r = Record {
            state: HookState::Needs,
            session_id: Some("5f0c-11".into()),
            message: "Run the build".into(),
            ts: 1760000000,
            reason: Some(Reason::Permission),
            launch: Some("4242-1".into()),
            name: Some("alpha/WP-1".into()),
            ..Record::default()
        };
        assert_eq!(
            r.to_string(),
            r#"{"launch":"4242-1","message":"Run the build","name":"alpha/WP-1","reason":"permission","session_id":"5f0c-11","state":"needs","ts":1760000000}"#
        );
        let bare = Record { state: HookState::Done, ts: 1, ..Record::default() };
        assert_eq!(bare.to_string(), r#"{"message":"","session_id":null,"state":"done","ts":1}"#);
    }

    #[test]
    fn reads_what_older_and_newer_releases_wrote() {
        // v0.1.8's hook, in a session it started: every field it writes.
        let r = parse(r#"{"launch":"4242-1","message":"Claude needs your permission to use Bash","name":"WP-1","reason":"permission","session_id":"5f0c-11","state":"needs","ts":1760000000}"#).unwrap();
        assert_eq!(
            r,
            Record {
                state: HookState::Needs,
                session_id: Some("5f0c-11".into()),
                message: "Claude needs your permission to use Bash".into(),
                ts: 1760000000,
                reason: Some(Reason::Permission),
                launch: Some("4242-1".into()),
                name: Some("WP-1".into()),
                ..Record::default()
            }
        );
        // v0.1.14 and later: what a permission prompt asks for.
        let r = parse(r#"{"input":"cargo test","message":"","session_id":null,"state":"needs","tool":"Bash","ts":1}"#).unwrap();
        assert_eq!((r.tool.as_deref(), r.input.as_deref()), (Some("Bash"), Some("cargo test")));
        assert_eq!(parse(&r.to_string()), Some(r));
        // Odd values read as none.
        let r = parse(r#"{"input":["a"],"tool":3,"state":"needs"}"#).unwrap();
        assert_eq!((r.tool, r.input), (None, None));
        // The first releases' fields only.
        let r = parse(r#"{"state":"ended","session_id":"s","message":"","ts":2}"#).unwrap();
        assert_eq!((r.state, r.reason, r.launch, r.name), (HookState::Ended, None, None, None));
        // A newer release's state, reason and fields; and odd values, which read as defaults.
        let r = parse(r#"{"state":"blocked","reason":"review","cwd":"/r","ts":"soon","session_id":7,"message":null}"#).unwrap();
        assert_eq!(
            r,
            Record {
                state: HookState::Unknown,
                reason: Some(Reason::Question),
                ..Record::default()
            }
        );
        assert_eq!(r.state.word(), "idle");
        assert!(!r.permission());
        assert_eq!(parse("[1]"), Some(Record::default()));
        assert_eq!(parse(r#"{"state":"done""#), None);
        assert_eq!(HookState::from_word("needs"), HookState::Needs);
        assert_eq!(HookState::from_word("nonsense"), HookState::Unknown);
    }

    #[test]
    fn writes_whole_files() {
        let dir = store::scratch::dir().join("status_file");
        let path = dir.join("a/WP-1.json");
        let r = Record { state: HookState::Working, ts: 3, ..Record::default() };
        write(&path, &r).unwrap();
        assert_eq!(read(&path), Some(r));
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp file");
    }

    fn state() -> impl Strategy<Value = HookState> {
        prop::sample::select(vec![
            HookState::Idle,
            HookState::Working,
            HookState::Needs,
            HookState::Done,
            HookState::Ended,
        ])
    }

    fn record() -> impl Strategy<Value = Record> {
        let text = || "\\PC{0,12}";
        (
            state(),
            prop::option::of(text()),
            text(),
            any::<i64>(),
            prop::option::of(prop::sample::select(vec![Reason::Permission, Reason::Question])),
            prop::option::of(text()),
            prop::option::of(text()),
            prop::option::of(text()),
            prop::option::of(text()),
            prop::option::of(any::<u32>()),
            prop::option::of(any::<i64>()),
            any::<bool>(),
        )
            .prop_map(
                |(
                    state,
                    session_id,
                    message,
                    ts,
                    reason,
                    launch,
                    name,
                    tool,
                    input,
                    background,
                    prompted,
                    stopped,
                )| {
                    Record {
                        agent: name.clone(),
                        beside: stopped.then_some(HookState::Done),
                        background,
                        state,
                        session_id,
                        message,
                        ts,
                        reason,
                        launch,
                        name,
                        tool,
                        input,
                        prompted,
                        stopped,
                    }
                },
            )
    }

    /// Anything a field might hold.
    fn value() -> impl Strategy<Value = Value> {
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>().prop_map(Value::from),
            "\\PC{0,8}".prop_map(Value::from),
            prop::sample::select(vec!["idle", "working", "needs", "done", "ended", "permission"])
                .prop_map(Value::from),
            Just(json!([1, "a"])),
            Just(json!({ "state": "done" })),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// The bytes are the ones releases before this struct wrote, which those read back.
        #[test]
        fn writes_the_same_bytes_and_reads_them_back(r in record()) {
            prop_assert_eq!(r.to_string(), as_v0_1_10(&r));
            prop_assert_eq!(parse(&r.to_string()), Some(r));
        }

        /// Other processes write these files: any JSON object reads, each field as what it holds
        /// when that's its type and as its default otherwise.
        #[test]
        fn reads_any_object(fields in prop::collection::btree_map(
            prop::sample::select(vec!["state", "session_id", "message", "ts", "reason", "launch", "name", "tool", "input", "cwd", "background", "prompted", "stopped"]),
            value(),
            0..8,
        )) {
            let v = Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
            let r = parse(&v.to_string()).unwrap();
            let s = |k: &str| v[k].as_str().map(str::to_string);
            prop_assert_eq!(r.state, HookState::from_word(v["state"].as_str().unwrap_or("")));
            prop_assert_eq!(&r.session_id, &s("session_id"));
            prop_assert_eq!(&r.message, &s("message").unwrap_or_default());
            prop_assert_eq!(r.ts, v["ts"].as_i64().unwrap_or(0));
            prop_assert_eq!(r.permission(), v["reason"] == "permission");
            prop_assert_eq!(r.reason.is_some(), v["reason"].is_string());
            prop_assert_eq!(r.launch, s("launch"));
            prop_assert_eq!(r.name, s("name"));
            let tasks = v["background"].as_u64().and_then(|n| u32::try_from(n).ok());
            prop_assert_eq!(r.background, tasks);
        }

        #[test]
        fn takes_any_text(s in "\\PC{0,60}") {
            parse(&s);
        }
    }
}
