use super::*;
use crate::app::TicketView;
use crate::app::messages::Opening;
use crate::app::test_support::{agent, settle_until, toast};
use crate::events_log::{self, Direction, Entry};
use crate::message;
use crate::store::Cli;
use crate::util;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---- `taskman send` through the inbox ------------------------------------------------------

const REPO: &str = "/src/acme";

/// What a fake `codex queue` was given.
type Queued = Arc<Mutex<Vec<Vec<String>>>>;

/// The mock project, with what's queued noted rather than run; ENG-61 is its Codex ticket.
fn app() -> (App, Queued) {
    let mut app = acme_app();
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    let i = index(&app, "ENG-61");
    app.tickets[i].status.state = AgentState::NotStarted;
    let queued = Queued::default();
    let noted = queued.clone();
    app.messages.queue = Arc::new(move |cli, _, args| {
        assert_eq!(cli, Cli::Codex);
        noted.lock().unwrap().push(args.to_vec());
        Ok(())
    });
    (app, queued)
}

/// Leaves a `taskman send` from `from` to `to`, whose command waits 30 seconds more.
fn send(id: &str, from: &str, to: &str, text: &str) {
    request(
        id,
        &serde_json::json!({
            "repo": REPO, "from": "✦ lead", "reply_by": util::now() + 30,
            "items": [{ "kind": "send", "to": to, "text": text, "from": from }],
        }),
    );
}

fn replied(id: &str) -> bool {
    store::state_dir().join("inbox").join(format!("{id}.reply.json")).exists()
}

/// The one line `id` was answered with.
#[track_caller]
fn answer(id: &str) -> (bool, String) {
    let [line] = &reply(id)[..] else { panic!("one line") };
    (line.ok, line.text.clone())
}

fn waiting(key: &str) -> Vec<message::Message> {
    message::saved(REPO.as_ref(), key)
}

/// Reads message `id`, as the session's own tool does, and says what it holds.
#[track_caller]
fn read(key: &str, id: u64) -> String {
    let message::Opened::Here(r) = message::open(REPO.as_ref(), key, id) else {
        panic!("message {id} waits")
    };
    let text = r.text.clone();
    r.done();
    text
}

/// The messages in `key`'s log, newest first: which way, who with and the text.
fn rows(key: &str) -> Vec<(Direction, String, String)> {
    let log = events_log::log_path(&store::status_file(REPO.as_ref(), key));
    let row = |e| match e {
        Entry::Message(m) => (m.dir, m.label(), m.text),
        Entry::Turn(t) => panic!("{t:?}"),
    };
    events_log::read_entries(&log).into_iter().map(row).collect()
}

/// The one row of a message sent to ENG-61.
fn sent(text: &str) -> [(Direction, String, String); 1] {
    [(Direction::Out, "ENG-61".into(), text.into())]
}

/// A Codex conversation `sid` its CLI has a transcript of, as ticket `key`'s.
fn conversation(app: &mut App, key: &str, sid: &str) {
    let dir = Cli::Codex.home().join("sessions/2026/01/02");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("rollout-1-{sid}.jsonl")), "").unwrap();
    let i = index(app, key);
    app.tickets[i].t.session_id = Some(sid.into());
}

/// `key`'s session runs, begun as `opening`, and no hook of it has reported.
fn runs(app: &mut App, key: &str, opening: Opening) {
    attach(app, key, "");
    let i = index(app, key);
    app.tickets[i].opening = opening;
    app.tickets[i].status.started(opening == Opening::Resumed);
}

/// A hook of `key`'s session reports `state` in conversation `sid`.
fn hook(app: &mut App, key: &str, state: crate::status_file::HookState, sid: &str) {
    report(app, key, state, None, sid);
}

fn report(
    app: &mut App,
    key: &str,
    state: crate::status_file::HookState,
    reason: Option<crate::status_file::Reason>,
    sid: &str,
) {
    let path = store::status_file(REPO.as_ref(), key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut r = crate::hook::status_record(state, Some(sid), None, "", 1);
    let i = index(app, key);
    r.launch = app.tickets[i].launch.clone();
    r.reason = reason;
    std::fs::write(&path, r.to_string()).unwrap();
    app.tickets[i].status.mtime = None;
    app.poll_status();
}

/// The inbox pass, and the queue's thread it may have started.
fn pass(app: &mut App) {
    app.take_inbox();
    settle_until(app, |app| !app.messages.queueing());
}

/// The command `key`'s session would start with now.
fn command(app: &App, key: &str) -> Vec<String> {
    let t = &app.tickets[index(app, key)].t;
    let given = crate::app::launch::Given::Token(None);
    let cmd = app.build_command(t, key, "launch", app.resume_id(t), given).unwrap();
    cmd.get_argv().iter().map(|a| a.to_string_lossy().into_owned()).collect()
}

/// A session on its conversation is woken through its CLI's queue with the fixed line, which
/// holds nothing the sender wrote; the send is answered once the message is read.
#[test]
fn a_running_session_is_woken_through_its_queue() {
    let (mut app, queued) = app();
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    send("0001", "acme-lead", "ENG-61", "the API is merged");
    pass(&mut app);
    let [m] = &waiting("ENG-61")[..] else { panic!("one message") };
    assert_eq!((m.from.as_deref(), m.wakes), (Some("acme-lead"), 1));
    let line = message::wake_up(Cli::Codex, m.id);
    let args = ["queue", "--thread", "sid-61", "--message", &line].map(String::from);
    assert_eq!(*queued.lock().unwrap(), [args]);
    assert!(!replied("0001"), "not read yet");
    // Told once, however many polls it takes to be read.
    pass(&mut app);
    assert_eq!(queued.lock().unwrap().len(), 1);

    read("ENG-61", m.id);
    pass(&mut app);
    assert_eq!(answer("0001"), (true, format!("ENG-61 has read message {}", m.id)));
    assert_eq!(waiting("ENG-61"), []);
}

/// One in a turn reads it after that, which the sender hears at once; two messages go in order.
#[test]
fn a_busy_session_is_told_and_the_sender_doesnt_wait() {
    let (mut app, queued) = app();
    runs(&mut app, "ENG-61", Opening::Empty);
    hook(&mut app, "ENG-61", crate::status_file::HookState::Working, "sid-61");
    send("0001", "acme-lead", "ENG-61", "one");
    send("0002", "acme-lead", "ENG-61", "two");
    for _ in 0..3 {
        pass(&mut app);
    }
    for id in ["0001", "0002"] {
        let (ok, text) = answer(id);
        assert!(ok && text.contains("in a turn") && text.contains("don't send it again"), "{text}");
    }
    let ids: Vec<u64> = waiting("ENG-61").iter().map(|m| m.id).collect();
    let told: Vec<String> = queued.lock().unwrap().iter().map(|a| a[4].clone()).collect();
    assert_eq!(told, [message::wake_up(Cli::Codex, ids[0]), message::wake_up(Cli::Codex, ids[1])]);
}

/// One that was never started starts with the wake-up as its first prompt, and one that runs with
/// nothing said is started again so; what's typed is never touched.
#[test]
fn a_session_with_no_conversation_starts_with_the_wake_up() {
    let (mut app, queued) = app();
    let i = index(&app, "ENG-61");
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    assert!(app.tickets[i].start, "it starts");
    let id = waiting("ENG-61")[0].id;
    assert_eq!(command(&app, "ENG-61").last(), Some(&message::wake_up(Cli::Codex, id)));
    assert_eq!(waiting("ENG-61")[0].wakes, 0, "not before its CLI has it");

    // Started: its CLI's question about the folder may wait for the user, so nothing is known
    // until a hook reports, and it's not started over meanwhile.
    app.tickets[i].start = false;
    runs(&mut app, "ENG-61", Opening::Prompt(Some(id)));
    pass(&mut app);
    assert!(app.tickets[i].session.is_some() && waiting("ENG-61")[0].wakes == 0);
    hook(&mut app, "ENG-61", crate::status_file::HookState::Working, "sid-61");
    pass(&mut app);
    assert_eq!(waiting("ENG-61")[0].wakes, 1);
    assert!(queued.lock().unwrap().is_empty(), "told once: {:?}", queued.lock().unwrap());
    assert!(!command(&app, "ENG-61").iter().any(|a| a.contains("taskman: message")));
}

#[test]
fn an_unused_session_restarts_and_one_typed_in_waits() {
    for typed in [None, Some("key"), Some("paste"), Some("wheel")] {
        let (mut app, queued) = app();
        let i = index(&app, "ENG-61");
        runs(&mut app, "ENG-61", Opening::Empty);
        let s = app.tickets[i].session.as_ref().unwrap();
        assert!(match typed {
            None => true,
            Some("key") => s.write(b"h"),
            Some("paste") => s.paste("half a prompt"),
            Some(_) => s.send_wheel(1, 1, true),
        });
        send("0001", "acme-lead", "ENG-61", "hello");
        pass(&mut app);
        assert_eq!(app.tickets[i].session.is_none(), typed.is_none(), "{typed:?}");
        assert_eq!(app.tickets[i].start, typed.is_none(), "{typed:?}");
        if typed.is_none() {
            continue;
        }
        let (ok, text) = answer("0001");
        assert!(ok && text.contains("the user has typed"), "{text}");
        // Not taken for long, as at its CLI's login: the user hears, once.
        for hears in [true, false] {
            app.toast = None;
            app.untell(Instant::now() + Duration::from_secs(300));
            assert_eq!(toast(&app).is_some_and(|t| t.contains("hasn't taken it")), hears);
        }
        // Its first turn gives it a conversation, and then it's told.
        hook(&mut app, "ENG-61", crate::status_file::HookState::Working, "sid-61");
        pass(&mut app);
        assert_eq!(queued.lock().unwrap()[0][2], "sid-61");
    }
}

/// Asleep on a conversation, it's queued for first and then started, on that conversation.
#[test]
fn a_sleeping_session_is_queued_for_and_started() {
    let (mut app, queued) = app();
    conversation(&mut app, "ENG-61", "sid-61");
    let i = index(&app, "ENG-61");
    app.tickets[i].asleep = true;
    send("0001", "acme-lead", "ENG-61", "hello");
    app.take_inbox();
    assert!(!app.tickets[i].start, "not before its CLI has the wake-up");
    pass(&mut app);
    assert!(app.tickets[i].start);
    assert_eq!(queued.lock().unwrap().len(), 1);
    let args = command(&app, "ENG-61");
    assert!(args.ends_with(&["resume".into(), "sid-61".into()]), "{args:?}");
}

/// A wake-up its CLI doesn't take is tried again, and then the sender is told why in the CLI's
/// words, and nothing is kept.
#[test]
fn a_failure_reaches_the_sender() {
    let (mut app, _) = app();
    let tries = Arc::new(Mutex::new(0));
    let counted = tries.clone();
    app.messages.queue = Arc::new(move |_, _, _| {
        *counted.lock().unwrap() += 1;
        Err("Codex refused it: no rollout found".into())
    });
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    send("0001", "acme-lead", "ENG-61", "hello");
    for _ in 0..3 {
        assert!(!replied("0001"));
        pass(&mut app);
        app.messages.retry_now();
    }
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(!ok && text.contains("ENG-61 wasn't messaged: Codex refused it: no rollout"), "{text}");
    assert_eq!((*tries.lock().unwrap(), waiting("ENG-61").len()), (3, 0));
    assert_eq!(rows("acme-lead"), [], "it wasn't sent");
    // Sent again, and taken: one row, of the one that was.
    app.messages.queue = Arc::new(|_, _, _| Ok(()));
    send("0002", "acme-lead", "ENG-61", "hello again");
    for _ in 0..3 {
        pass(&mut app);
    }
    assert_eq!(rows("acme-lead"), sent("hello again"));
}

/// A failure after the sender heard that the message is kept keeps it, and it's tried again.
#[test]
fn a_late_failure_loses_no_message() {
    let (mut app, _) = app();
    let works = Arc::new(Mutex::new(false));
    let now = works.clone();
    app.messages.queue = Arc::new(move |_, _, _| match *now.lock().unwrap() {
        true => Ok(()),
        false => Err("Codex isn't installed".into()),
    });
    let i = index(&app, "ENG-61");
    runs(&mut app, "ENG-61", Opening::Empty);
    assert!(app.tickets[i].session.as_ref().unwrap().write(b"h"));
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    assert!(answer("0001").1.contains("stays there until it's read"));
    assert_eq!(rows("acme-lead"), sent("hello"), "its sender was told it's kept");
    hook(&mut app, "ENG-61", crate::status_file::HookState::Working, "sid-61");
    for _ in 0..4 {
        pass(&mut app);
        app.messages.retry_now();
    }
    assert!(toast(&app).unwrap().contains("which taskman keeps"), "{:?}", toast(&app));
    assert_eq!(waiting("ENG-61")[0].wakes, 0);
    *works.lock().unwrap() = true;
    pass(&mut app);
    pass(&mut app);
    assert_eq!(waiting("ENG-61")[0].wakes, 1);
    assert_eq!(rows("acme-lead"), sent("hello"));
}

/// One its session was told of is kept when a later wake-up is refused, as after Codex's `/new`,
/// though its sender still waits: that hears that it's kept, and not that it wasn't sent.
#[test]
fn a_message_once_told_of_is_kept_when_the_next_wake_up_is_refused() {
    let (mut app, _) = app();
    let tries = Arc::new(Mutex::new(0));
    let counted = tries.clone();
    app.messages.queue = Arc::new(move |_, _, args| {
        if args.iter().any(|a| a == "sid-61") {
            return Ok(());
        }
        *counted.lock().unwrap() += 1;
        Err("no rollout found".into())
    });
    let i = index(&app, "ENG-61");
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    pass(&mut app);
    assert_eq!((waiting("ENG-61")[0].wakes, rows("acme-lead").len()), (1, 1));
    app.tickets[i].t.session_id = Some("sid-new".into());
    for _ in 0..5 {
        pass(&mut app);
        app.messages.retry_now();
    }
    assert!(*tries.lock().unwrap() >= 3 && !replied("0001"));
    app.messages.waited_long();
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(ok && text.contains("stays there until it's read"), "{text}");
    assert_eq!((waiting("ENG-61").len(), rows("acme-lead")), (1, sent("hello").to_vec()));
}

/// Told of but not read, it's told again after whatever took the wake-up away: taskman starting
/// again, the session started again, or its CLI on another conversation. Not without end.
#[test]
fn a_session_is_told_again_until_it_reads() {
    let repo = std::path::Path::new(REPO);
    let m = message::store(repo, "ENG-61", None, None, "hello", util::now(), 0).unwrap();
    message::save(repo, &message::Message { wakes: 1, ..m.clone() }).unwrap();
    let (mut app, queued) = app();
    let i = index(&app, "ENG-61");
    let told = || queued.lock().unwrap().len();
    let last = || queued.lock().unwrap().last().unwrap()[2].clone();
    conversation(&mut app, "ENG-61", "sid-61");
    app.load_messages();
    for _ in 0..2 {
        pass(&mut app);
    }
    assert!(app.tickets[i].start, "its session was down, and it's started");
    // The start brings the wake-up out of the queue: it's not told twice for that.
    app.tickets[i].start = false;
    runs(&mut app, "ENG-61", Opening::Resumed);
    app.tickets[i].launch = Some("launch-1".into());
    pass(&mut app);
    assert_eq!(told(), 1);
    // Started again.
    app.tickets[i].launch = Some("launch-2".into());
    pass(&mut app);
    pass(&mut app);
    assert_eq!((told(), last()), (2, "sid-61".into()));
    // `/new`, once its first prompt there says so.
    app.tickets[i].t.session_id = Some("sid-new".into());
    pass(&mut app);
    pass(&mut app);
    assert_eq!((told(), last()), (3, "sid-new".into()));
    for n in 3..9 {
        app.tickets[i].launch = Some(format!("launch-{n}"));
        pass(&mut app);
    }
    assert_eq!((told(), waiting("ENG-61")[0].wakes), (4, message::MOST_WAKES));
    // Past its age it goes, and the user hears.
    let old = message::Message { sent: util::now() - message::KEEP_SECS - 1, ..m };
    message::save(repo, &old).unwrap();
    app.messages = Default::default();
    app.load_messages();
    pass(&mut app);
    assert!(toast(&app).unwrap().contains("never read message"), "{:?}", toast(&app));
    assert_eq!(waiting("ENG-61"), []);
    // Quitting with a send still waiting answers it, and keeps the message.
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    app.end_sends();
    assert!(answer("0001").1.contains("it's kept"));
    assert_eq!(waiting("ENG-61").len(), 1);
}

/// A session at rest that hasn't read a message is told again, after waits that outlast a limit
/// of its CLI's own for hours, as the turn a wake-up starts can fail and take it along. The user
/// hears as it begins and once it's over, not each time.
#[test]
fn a_session_at_rest_is_told_again_after_growing_waits() {
    use crate::status_file::HookState;
    let (mut app, queued) = app();
    let told = || queued.lock().unwrap().len();
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", HookState::Done, "sid-61");
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    let minute = Duration::from_secs(60);
    for (n, wait) in [5, 30, 120, 360].into_iter().enumerate() {
        app.untell(Instant::now() + (wait - 1) * minute);
        pass(&mut app);
        assert_eq!(told(), n + 1, "before {wait} minutes");
        app.toast = None;
        app.untell(Instant::now() + wait * minute);
        pass(&mut app);
        assert_eq!(told(), n + 2, "after {wait} minutes");
        assert_eq!(toast(&app).is_some_and(|t| t.contains("hasn't read it: look")), n == 0);
    }
    for hours in [1, 24] {
        app.toast = None;
        app.untell(Instant::now() + hours * 60 * minute);
        pass(&mut app);
        assert_eq!(told(), message::MOST_WAKES as usize);
        assert_eq!(toast(&app).is_some_and(|t| t.contains("isn't told of it again")), hours == 1);
    }
    assert_eq!(waiting("ENG-61").len(), 1, "kept, for the user to have it read");
}

/// Codex holds what's queued once its user stopped a turn: the sender and the user hear so, and
/// it isn't told again until a turn has gone by without the message being read.
#[test]
fn a_stopped_session_reads_after_the_users_next_prompt() {
    use crate::status_file::{HookState, Reason};
    let (mut app, queued) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    report(&mut app, "ENG-61", HookState::Done, Some(Reason::Stopped), "sid-61");
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(ok && text.contains("the user stopped its last turn"), "{text}");
    assert!(toast(&app).unwrap().contains("after your next prompt"), "{:?}", toast(&app));
    let [note] = &waiting("acme-boss")[..] else { panic!("one note") };
    assert!(read("acme-boss", note.id).contains("The user stopped ENG-61"));
    // It holds its queue while the session sleeps and once it's resumed: nothing is told, no
    // session started for it, and the user hears no more.
    let i = index(&app, "ENG-61");
    let to_it = || queued.lock().unwrap().iter().filter(|a| a[2] == "sid-61").count();
    app.toast = None;
    for asleep in [true, false] {
        if asleep {
            app.tickets[i].session = None;
        } else {
            runs(&mut app, "ENG-61", Opening::Resumed);
            app.tickets[i].launch = Some("launch-2".into());
        }
        app.tickets[i].asleep = asleep;
        app.untell(Instant::now() + Duration::from_secs(24 * 3600));
        pass(&mut app);
        assert_eq!((to_it(), app.tickets[i].start), (0, false), "asleep: {asleep}");
        assert!(!toast(&app).is_some_and(|t| t.contains("ENG-61")), "asleep: {asleep}");
    }
    // Their next prompt: told in its turn, once.
    hook(&mut app, "ENG-61", HookState::Working, "sid-61");
    pass(&mut app);
    pass(&mut app);
    assert_eq!(to_it(), 1);
    // Stopped again, with the wake-up in the queue, and restarted: that one still holds.
    report(&mut app, "ENG-61", HookState::Done, Some(Reason::Stopped), "sid-61");
    pass(&mut app);
    runs(&mut app, "ENG-61", Opening::Resumed);
    app.tickets[i].launch = Some("launch-3".into());
    app.untell(Instant::now() + Duration::from_secs(24 * 3600));
    pass(&mut app);
    hook(&mut app, "ENG-61", HookState::Working, "sid-61");
    pass(&mut app);
    assert_eq!(to_it(), 1);
}

/// An agent renamed just after it read a message has read it, and keeps the one it hasn't.
#[test]
fn a_message_read_before_a_rename_is_not_lost() {
    let (mut app, _) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    conversation(&mut app, "acme-boss", "sid-boss");
    runs(&mut app, "acme-boss", Opening::Resumed);
    send("0001", "acme-lead", "acme-boss", "hello");
    pass(&mut app);
    send("0002", "acme-lead", "acme-boss", "and this");
    pass(&mut app);
    let first = waiting("acme-boss")[0].id;
    read("acme-boss", first);
    let i = index(&app, "acme-boss");
    app.rename_agent(i, "chief").unwrap();
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(ok && text.contains("has read message"), "{text}");
    assert_eq!((waiting("acme-boss").len(), waiting("acme-chief").len()), (0, 1));
    assert_ne!(waiting("acme-chief")[0].id, first);
}

/// One put to sleep with a message unread isn't started for it at once, which would soon use up
/// the times it's told; it's told as soon as the user starts it.
#[test]
fn a_session_asleep_is_not_started_at_once_for_what_it_left_unread() {
    use crate::status_file::HookState;
    let (mut app, queued) = app();
    let told = || queued.lock().unwrap().len();
    let i = index(&app, "ENG-61");
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", HookState::Done, "sid-61");
    send("0001", "acme-lead", "ENG-61", "hello");
    pass(&mut app);
    app.tickets[i].session = None;
    app.tickets[i].asleep = true;
    app.messages.told_long_ago();
    pass(&mut app);
    pass(&mut app);
    assert_eq!((told(), app.tickets[i].start), (1, false));
    runs(&mut app, "ENG-61", Opening::Resumed);
    (app.tickets[i].asleep, app.tickets[i].launch) = (false, Some("launch-2".into()));
    pass(&mut app);
    pass(&mut app);
    assert_eq!(told(), 2);
}

/// No sandboxed session sends one or is sent one.
#[test]
fn a_sandboxed_session_has_no_messages() {
    for (sandboxed, said) in
        [("ENG-52", "a sandboxed session can't message others"), ("ENG-61", "sandbox")]
    {
        let (mut app, queued) = app();
        let i = index(&app, sandboxed);
        app.tickets[i].t.sandboxed = true;
        send("0001", "ENG-52", "ENG-61", "hello");
        pass(&mut app);
        let (ok, text) = answer("0001");
        assert!(!ok && text.contains(said), "{text}");
        assert_eq!((waiting("ENG-61").len(), queued.lock().unwrap().len()), (0, 0));
    }
}

/// A message whose text is gone without having been read is lost, not read, and its sender hears.
#[test]
fn a_lost_message_is_not_a_read_one() {
    let (mut app, _) = app();
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    let id = waiting("ENG-61")[0].id;
    let project = std::fs::read_dir(store::state_dir().join("messages")).unwrap();
    let folder = project.flatten().find(|e| e.path().is_dir()).unwrap().path();
    std::fs::remove_file(folder.join("ENG-61").join(format!("{id}.txt"))).unwrap();
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(!ok && text.contains("was lost"), "{text}");
    assert!(toast(&app).unwrap().contains("was lost"));
    assert!(read("acme-boss", waiting("acme-boss")[0].id).contains("never read it"));
    assert_eq!(waiting("ENG-61"), []);
}

/// Read once, a message is told of no more, whatever becomes of its session; closing a ticket
/// with one unread tells the sender that waits.
#[test]
fn a_read_message_is_never_told_again() {
    let (mut app, queued) = app();
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    send("0001", "ENG-70", "ENG-61", "hello");
    pass(&mut app);
    read("ENG-61", waiting("ENG-61")[0].id);
    // Before taskman has looked: `/new`, and a start of its own.
    let i = index(&app, "ENG-61");
    app.tickets[i].t.session_id = Some("sid-new".into());
    app.tickets[i].launch = Some("launch-2".into());
    for _ in 0..3 {
        pass(&mut app);
    }
    assert_eq!(queued.lock().unwrap().len(), 1);
    assert!(answer("0001").1.contains("has read"));
    send("0002", "ENG-70", "ENG-61", "and this");
    pass(&mut app);
    let t = app.tickets[i].t.clone();
    app.drop_messages(&t);
    assert!(toast(&app).unwrap().contains("closed with messages it hadn't read"));
    pass(&mut app);
    let (ok, said) = answer("0002");
    assert!(!ok && said.ends_with("is gone: its session was closed"), "{said}");
}

/// An agent on Codex hears when a ticket closes without a reply, whether it had read the message
/// or not, unless it had a note about it before.
#[test]
fn an_agent_hears_of_a_ticket_closed_without_a_reply() {
    for (is_read, noted) in [(false, false), (true, false), (false, true)] {
        let (mut app, _) = app();
        app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
        conversation(&mut app, "ENG-61", "sid-61");
        runs(&mut app, "ENG-61", Opening::Resumed);
        send("0001", "acme-boss", "ENG-61", "hello");
        pass(&mut app);
        let id = waiting("ENG-61")[0].id;
        if is_read {
            read("ENG-61", id);
            pass(&mut app);
        }
        if noted {
            hook(&mut app, "ENG-61", crate::status_file::HookState::Needs, "sid-61");
            pass(&mut app);
        }
        let i = index(&app, "ENG-61");
        let tv = app.tickets.remove(i);
        app.drop_messages(&tv.t);
        let [note] = &waiting("acme-boss")[..] else { panic!("one note") };
        let text = read("acme-boss", note.id);
        let closed = format!("ENG-61 was closed without a reply to message {id}.");
        assert_eq!(text == closed, !noted, "{text}");
        message::remove_all(REPO.as_ref(), "acme-boss");
    }
}

/// A message told of in a long turn isn't called unread as that turn ends: only a session that
/// has rested since without reading it is.
#[test]
fn a_long_turn_is_not_a_message_left_unread() {
    use crate::status_file::HookState;
    let (mut app, _) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", HookState::Working, "sid-61");
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    app.messages.told_long_ago();
    pass(&mut app);
    hook(&mut app, "ENG-61", HookState::Done, "sid-61");
    pass(&mut app);
    assert_eq!(waiting("acme-boss"), []);
    app.messages.told_long_ago();
    pass(&mut app);
    let [note] = &waiting("acme-boss")[..] else { panic!("one note") };
    let text = read("acme-boss", note.id);
    assert!(text.ends_with("and hasn't read it."), "{text}");
}

/// Two sessions that answer each other without end stop at the limit, and are told what to do.
#[test]
fn two_sessions_answering_each_other_are_stopped() {
    let (mut app, _) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    let pair = ["acme-boss", "ENG-61"];
    for (key, sid) in pair.iter().zip(["sid-boss", "sid-61"]) {
        conversation(&mut app, key, sid);
        runs(&mut app, key, Opening::Resumed);
    }
    let mut refused = Vec::new();
    for n in 0..30 {
        let (from, to) = (pair[n % 2], pair[(n + 1) % 2]);
        let id = format!("{n:04}");
        send(&id, from, to, "thanks!");
        pass(&mut app);
        match waiting(to).first() {
            Some(m) => drop(read(to, m.id)),
            None => refused.push(answer(&id).1),
        }
        pass(&mut app);
    }
    assert_eq!(refused.len(), 10, "ten each way of thirty");
    for text in refused {
        assert!(text.contains("10 messages") && text.contains("tell the user"), "{text}");
    }
}

/// The sender's log has a message once taskman has it, and once however often it's told: not one
/// taskman refused, nor one from a shell, which has no log. The other session's log waits until
/// it's read (`mcp`).
#[test]
fn a_sent_message_is_in_its_senders_log() {
    let (mut app, queued) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    conversation(&mut app, "ENG-61", "sid-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    send("0001", "acme-boss", "ENG-61", "Is the API stable?\nIt broke once.");
    pass(&mut app);
    send("0002", "ENG-52", "ENG-61", "Rebase, please.");
    pass(&mut app);
    send("0003", "acme-boss", "ENG-404", "Anyone?");
    pass(&mut app);
    request(
        "0004",
        &serde_json::json!({
            "repo": REPO, "from": null, "reply_by": util::now() + 30,
            "items": [{ "kind": "send", "to": "ENG-61", "text": "Hello.", "from": null }],
        }),
    );
    pass(&mut app);
    // Told again, by a new start of the session.
    let told = queued.lock().unwrap().len();
    app.tickets.iter_mut().for_each(|tv| tv.launch = Some("launch-2".into()));
    pass(&mut app);
    pass(&mut app);
    assert!(queued.lock().unwrap().len() > told);
    assert_eq!(waiting("ENG-61").len(), 3);
    assert_eq!(rows("acme-boss"), sent("Is the API stable?"));
    assert_eq!(rows("ENG-52"), sent("Rebase, please."));
    assert_eq!(rows("ENG-61"), []);
}

/// Two that take minutes over each answer never meet the limit for ten minutes, and stop at the
/// day's. What the user sends from a shell doesn't count.
#[test]
fn two_sessions_answering_each_other_slowly_are_stopped_too() {
    let (mut app, _) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    let pair = ["acme-boss", "ENG-61"];
    for (key, sid) in pair.iter().zip(["sid-boss", "sid-61"]) {
        conversation(&mut app, key, sid);
        runs(&mut app, key, Opening::Resumed);
    }
    let start = Instant::now();
    let mut say = |from: Option<&str>, to: &str, minute: u64| {
        let req = serde_json::from_value(serde_json::json!({
            "repo": REPO, "from": null, "reply_by": 0,
            "items": [{ "kind": "send", "to": to, "text": "hi", "from": from }],
        }));
        let sent = app.take_message(&req.unwrap(), start + Duration::from_secs(60 * minute));
        if let Ok(id) = sent {
            read(to, id);
            pass(&mut app);
        }
        sent
    };
    for n in 0..60 {
        let [a, b] = pair;
        let (from, to) = if n % 2 == 0 { (a, b) } else { (b, a) };
        assert!(say(Some(from), to, 2 * n).is_ok(), "message {n}");
    }
    let why = say(Some("acme-boss"), "ENG-61", 120).unwrap_err();
    assert!(why.contains("30 messages from here in 24 hours"), "{why}");
    assert!(why.contains("can go in 22 hours") && why.contains("tell the user"), "{why}");
    for n in 0..40 {
        assert!(say(None, "ENG-61", 120 + 2 * n).is_ok(), "the user's, {n}");
    }
    let why = say(Some("acme-boss"), "ENG-61", 24 * 60 - 1).unwrap_err();
    assert!(why.contains("can go in 1 minute."), "{why}");
    // A day after the first, one more can go.
    assert!(say(Some("acme-boss"), "ENG-61", 24 * 60).is_ok());
    assert!(say(Some("acme-boss"), "ENG-61", 24 * 60 + 1).is_err());
}

/// What a session can't be sent, with why; none of it is stored.
#[test]
fn refuses_what_it_cant_deliver() {
    let (mut app, _) = app();
    let i = index(&app, "ENG-61");
    let mut n = 0;
    let mut refused = |app: &mut App, from: &str, to: &str, text: &str, why: &str| {
        n += 1;
        let id = format!("{n:04}");
        send(&id, from, to, text);
        pass(app);
        let (ok, said) = answer(&id);
        assert!(!ok && said.contains(why), "{said}");
        assert_eq!(waiting(to), []);
    };
    refused(&mut app, "acme-lead", "ENG-52", "hi", "message it as ENG-52 with SendMessage");
    refused(&mut app, "acme-lead", "ENG-99", "hi", "isn't open");
    refused(&mut app, "acme-lead", "notes-writer", "hi", "isn't open");
    refused(&mut app, "ENG-61", "ENG-61", "hi", "this session itself");
    refused(&mut app, "ENG-99", "ENG-61", "hi", "no longer in taskman");
    refused(&mut app, "acme-lead", "ENG-61", " ", "empty");
    refused(&mut app, "acme-lead", "ENG-61", &"a".repeat(20_000), "over 16 KB");
    app.tickets[i].away = Some(crate::app::ticket::Away::Outside);
    refused(&mut app, "acme-lead", "ENG-61", "hi", "another terminal");
    app.tickets[i].away = None;
    app.tickets[i].status.state = AgentState::Exited;
    refused(&mut app, "acme-lead", "ENG-61", "hi", "ended");
    app.tickets[i].status.state = AgentState::NotStarted;

    // Five unread are the most.
    for k in 0..6 {
        send(&format!("1{k:03}"), "acme-lead", "ENG-61", "hi");
    }
    pass(&mut app);
    assert!(answer("1005").1.contains("hasn't read"));
    assert_eq!(waiting("ENG-61").len(), 5);
    // And they go with the ticket.
    let t = app.tickets[i].t.clone();
    app.remove_files(&t);
    assert_eq!(waiting("ENG-61"), []);
}

/// An agent on Codex hears once of a ticket that finished without a reply, needs the user or
/// ended; not of one that replied, and a note never leads to another.
#[test]
fn an_agent_hears_once_of_a_message_with_no_reply() {
    use crate::status_file::HookState;
    for (state, replies, said) in [
        (HookState::Done, false, Some("finished the turn")),
        (HookState::Needs, false, Some("needs the user")),
        (HookState::Ended, false, Some("session ended")),
        (HookState::Done, true, None),
    ] {
        let (mut app, queued) = app();
        app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
        for (key, sid) in [("acme-boss", "sid-boss"), ("ENG-61", "sid-61")] {
            conversation(&mut app, key, sid);
            runs(&mut app, key, Opening::Resumed);
        }
        send("0001", "acme-boss", "ENG-61", "how is it going?");
        pass(&mut app);
        hook(&mut app, "ENG-61", HookState::Working, "sid-61");
        read("ENG-61", waiting("ENG-61")[0].id);
        pass(&mut app);
        assert_eq!(waiting("acme-boss"), [], "{state:?}: its turn goes on");
        if replies {
            send("0002", "ENG-61", "acme-boss", "it's merged");
            pass(&mut app);
            read("acme-boss", waiting("acme-boss")[0].id);
        }
        if state == HookState::Ended {
            let i = index(&app, "ENG-61");
            app.tickets[i].session.as_mut().unwrap().exit(0);
        }
        hook(&mut app, "ENG-61", state, "sid-61");
        for _ in 0..3 {
            pass(&mut app);
        }
        let notes = waiting("acme-boss");
        assert_eq!(notes.len(), usize::from(said.is_some()), "{state:?}");
        let (Some(said), Some(note)) = (said, notes.first()) else { continue };
        let text = read("acme-boss", note.id);
        assert!(text.starts_with("ENG-61") && text.contains(said), "{text}");
        assert!(note.note.is_some() && note.wakes == 1);
        // Read, with the agent then finishing, needing the user or whatever else: silence.
        for state in [HookState::Done, HookState::Needs] {
            hook(&mut app, "acme-boss", state, "sid-boss");
            hook(&mut app, "ENG-61", state, "sid-61");
            pass(&mut app);
        }
        assert_eq!((waiting("acme-boss"), waiting("ENG-61")), (vec![], vec![]), "{state:?}");
        assert_eq!(queued.lock().unwrap().len(), 2, "{state:?}: the message and the note");
    }
}

// ---- To a Claude session: rung through its hook ----------------------------------------------

/// What a fake ring told: which status file's session, and of which message.
type Rung = Arc<Mutex<Vec<(std::path::PathBuf, u64)>>>;

/// `app`, with ENG-61 in Claude Code and `boss`, an agent in Codex, to message it.
fn claude_app() -> (App, Rung) {
    let (mut app, _) = app();
    app.tickets.push(TicketView::new(agent("boss", Cli::Codex, None)));
    let i = index(&app, "ENG-61");
    app.tickets[i].t.cli = Cli::Claude;
    let rung = Rung::default();
    let noted = rung.clone();
    app.messages.ring = Arc::new(move |status, id| {
        noted.lock().unwrap().push((status.into(), id));
        Ok(())
    });
    (app, rung)
}

fn told(rung: &Rung) -> usize {
    rung.lock().unwrap().len()
}

/// Rung once its first hook has reported, never before, and never restarted or started with a
/// prompt: whatever its pane holds stays.
#[test]
fn a_claude_session_is_rung_once_its_hooks_report() {
    use crate::status_file::HookState;
    let (mut app, rung) = claude_app();
    let i = index(&app, "ENG-61");
    runs(&mut app, "ENG-61", Opening::Empty);
    app.tickets[i].watch = crate::app::sleep::Watch::new(Instant::now(), true);
    assert!(app.tickets[i].session.as_ref().unwrap().write(b"half a prompt"));
    send("0001", "acme-boss", "ENG-61", "the API is merged");
    pass(&mut app);
    assert_eq!((told(&rung), replied("0001")), (0, false), "its start may be under way");
    hook(&mut app, "ENG-61", HookState::Idle, "sid-61");
    pass(&mut app);
    pass(&mut app);
    let id = waiting("ENG-61")[0].id;
    let status = store::status_file(REPO.as_ref(), "ENG-61");
    assert_eq!(*rung.lock().unwrap(), [(status, id)]);
    assert!(app.tickets[i].session.is_some() && !app.tickets[i].start);
    assert!(!replied("0001"));
    read("ENG-61", id);
    pass(&mut app);
    assert_eq!(answer("0001"), (true, format!("ENG-61 has read message {id}")));
}

/// Down, it's started as it would be otherwise, and rung once it's up.
#[test]
fn a_claude_session_that_is_down_starts_and_is_then_rung() {
    let (mut app, rung) = claude_app();
    let i = index(&app, "ENG-61");
    app.tickets[i].asleep = true;
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    assert_eq!((app.tickets[i].start, told(&rung)), (true, 0));
    assert!(!command(&app, "ENG-61").iter().any(|a| a.contains("taskman: message")));
    (app.tickets[i].start, app.tickets[i].asleep) = (false, false);
    runs(&mut app, "ENG-61", Opening::Empty);
    hook(&mut app, "ENG-61", crate::status_file::HookState::Idle, "sid-61");
    pass(&mut app);
    assert_eq!(told(&rung), 1);
}

/// In a turn, the line joins it, so its sender waits for the read; at a prompt it's told that the
/// user comes first.
#[test]
fn a_busy_claude_session_reads_in_its_turn() {
    use crate::status_file::HookState;
    for (state, said) in [(HookState::Working, false), (HookState::Needs, true)] {
        let (mut app, rung) = claude_app();
        runs(&mut app, "ENG-61", Opening::Resumed);
        hook(&mut app, "ENG-61", state, "sid-61");
        send("0001", "acme-boss", "ENG-61", "hello");
        pass(&mut app);
        pass(&mut app);
        assert_eq!((told(&rung), replied("0001")), (1, said), "{state:?}");
        if said {
            assert!(answer("0001").1.contains("it waits for the user"), "{}", answer("0001").1);
        }
    }
}

/// After Esc nothing is rung until the user's next prompt: not at its reminder that it waits, nor
/// as the session starts again. The sender hears.
#[test]
fn a_stopped_claude_session_is_left_until_the_users_next_prompt() {
    let (mut app, rung) = claude_app();
    let i = index(&app, "ENG-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    event(&mut app, "ENG-61", "working", "UserPromptSubmit", "fix it");
    event(&mut app, "ENG-61", "done", "Interrupt", "");
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    let (ok, text) = answer("0001");
    assert!(ok && text.contains("the user stopped its last turn"), "{text}");
    others_turn(&mut app, &rung);
    event(&mut app, "ENG-61", "needs", "Notification", "Claude is waiting for your input");
    pass(&mut app);
    assert_eq!((told(&rung), app.tickets[i].status.state), (0, AgentState::Done));
    runs(&mut app, "ENG-61", Opening::Resumed);
    let _ = std::fs::remove_file(store::status_file(REPO.as_ref(), "ENG-61"));
    app.tickets[i].launch = Some("launch-2".into());
    event(&mut app, "ENG-61", "idle", "SessionStart", "");
    others_turn(&mut app, &rung);
    event(&mut app, "ENG-61", "working", "UserPromptSubmit", "go on");
    pass(&mut app);
    assert_eq!(told(&rung), 1);
}

/// `event` in ENG-61's session, as its hook records it over what's there.
fn event(app: &mut App, key: &str, state: &str, event: &str, text: &str) {
    let path = store::status_file(REPO.as_ref(), key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let i = index(app, key);
    let v = serde_json::json!({
        "hook_event_name": event, "session_id": "sid-61", "prompt": text, "message": text,
        "tool_name": "Read",
    });
    let prev = crate::status_file::read(&path).unwrap_or_default();
    let (cli, launch) = (app.tickets[i].t.cli, app.tickets[i].launch.clone());
    let next =
        crate::hook::next_record(state, &v, &prev, Some(cli), None, launch.as_deref()).unwrap();
    crate::status_file::write(&path, &next).unwrap();
    app.tickets[i].status.mtime = None;
    app.poll_status();
}

/// A whole turn in ENG-61 that another session's message starts, and one a task's end does: no
/// message is told of in either, nor after.
fn others_turn(app: &mut App, rung: &Rung) {
    for prompt in [
        "<cross-session-message from=\"uds:/a.sock\" from-name=\"lead\">hi",
        "<task-notification>\nx",
    ] {
        for (state, name) in [
            ("working", "UserPromptSubmit"),
            ("working", "PreToolUse"),
            ("working", "PostToolUse"),
            ("done", "Stop"),
        ] {
            event(app, "ENG-61", state, name, prompt);
            pass(app);
            assert_eq!(told(rung), 0, "{name} of {prompt}");
        }
    }
}

/// A background subagent runs a command the user approved, and the turn is over. A message starts
/// a new one, which shows as working: its sender isn't told it finished with no reply while it
/// runs. Compacting in it asks for nothing again.
#[test]
fn a_turn_beside_an_approved_command_shows_as_working() {
    let (mut app, _rung) = claude_app();
    runs(&mut app, "ENG-61", Opening::Resumed);
    let i = index(&app, "ENG-61");
    let ran = |app: &mut App, state: &str, v: serde_json::Value| {
        ran_hook(app, "ENG-61", state, &v);
        app.poll_status();
        app.tickets[i].status.state
    };
    let asks = serde_json::json!({ "hook_event_name": "PermissionRequest", "agent_id": "a1",
        "tool_name": "Bash", "tool_input": { "command": "make test" } });
    assert_eq!(ran(&mut app, "needs", asks), AgentState::Needs);
    app.tickets[i].status.key(Cli::Claude, &key(KeyCode::Enter), || 0);
    let stop =
        serde_json::json!({ "hook_event_name": "Stop", "background_tasks": [{ "id": "a1" }] });
    assert_eq!(ran(&mut app, "done", stop.clone()), AgentState::Done);

    send("0001", "acme-boss", "ENG-61", "how is it going?");
    pass(&mut app);
    let begins = serde_json::json!({ "hook_event_name": "UserPromptSubmit",
        "prompt": "<task-notification>\nx" });
    assert_eq!(ran(&mut app, "working", begins), AgentState::Working);
    read("ENG-61", waiting("ENG-61")[0].id);
    pass(&mut app);
    pass(&mut app);
    assert_eq!(waiting("acme-boss"), [], "told while the turn runs");
    app.bell = false;
    let compacts = serde_json::json!({ "hook_event_name": "SessionStart", "source": "compact" });
    assert_eq!((ran(&mut app, "idle", compacts), app.bell), (AgentState::Working, false));
    assert_eq!(ran(&mut app, "done", stop), AgentState::Done);
    pass(&mut app);
    assert_eq!(waiting("acme-boss").len(), 1, "the turn ended with no reply");
}

/// Runs the hook for event `v` in `key`'s session, as its CLI does.
fn ran_hook(app: &App, key: &str, state: &str, v: &serde_json::Value) {
    let path = store::status_file(REPO.as_ref(), key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let tv = &app.tickets[index(app, key)];
    // The poll tells records apart by the file's time.
    std::thread::sleep(Duration::from_millis(5));
    crate::hook::record_event(&path, state, v, Some(tv.t.cli), None, tv.launch.as_deref(), None);
}

/// The hook runs and answers, and nothing wakes the session: the user hears that the message
/// isn't read, and at last that it's theirs to have it read. It's kept all the while.
#[test]
fn a_claude_session_told_and_never_woken_reaches_the_user() {
    let (mut app, rung) = claude_app();
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", crate::status_file::HookState::Done, "sid-61");
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    let mut said = Vec::new();
    for minutes in [5, 30, 120, 360, 600] {
        app.toast = None;
        app.untell(Instant::now() + Duration::from_secs(minutes * 60));
        said.extend(toast(&app).map(str::to_string));
        pass(&mut app);
    }
    assert_eq!(told(&rung), message::MOST_WAKES as usize);
    assert!(said[0].contains("hasn't read it: look there"), "{said:?}");
    assert!(said.last().unwrap().contains("ask it there to read message"), "{said:?}");
    assert_eq!(waiting("ENG-61").len(), 1);
}

/// The user has heard that a message waits for their prompt, as they stopped the turn. Once they
/// have prompted and it still can't be told, they hear that too, and why.
#[test]
fn a_message_that_cant_be_told_after_a_stop_is_said_again() {
    let (mut app, rung) = claude_app();
    let i = index(&app, "ENG-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    event(&mut app, "ENG-61", "working", "UserPromptSubmit", "fix it");
    event(&mut app, "ENG-61", "done", "Interrupt", "");
    // From the user's own shell, so no session hears back, which would be a toast too.
    message::store(REPO.as_ref(), "ENG-61", None, None, "hello", util::now(), 0).unwrap();
    app.load_messages();
    pass(&mut app);
    let stopped = Instant::now() + Duration::from_secs(20 * 60);
    app.untell(stopped);
    assert!(toast(&app).unwrap().contains("you stopped its turn"), "{:?}", toast(&app));
    app.tickets[i].t.sandboxed = true;
    event(&mut app, "ENG-61", "working", "UserPromptSubmit", "go on");
    app.toast = None;
    app.untell(stopped + Duration::from_secs(60));
    assert_eq!(toast(&app), None, "said before it had a while to be told");
    app.untell(stopped + Duration::from_secs(6 * 60));
    assert!(toast(&app).unwrap().contains("it runs sandboxed"), "{:?}", toast(&app));
    assert_eq!(told(&rung), 0);
}

/// Switched to the sandbox with a message unread, it's neither started nor told, and the user
/// hears why.
#[test]
fn a_ticket_sandboxed_since_is_left_alone() {
    for up in [false, true] {
        let (mut app, rung) = claude_app();
        let i = index(&app, "ENG-61");
        app.tickets[i].away = Some(crate::app::ticket::Away::Outside);
        let (repo, by) = (REPO.as_ref(), Some(("acme-boss", "boss")));
        message::store(repo, "ENG-61", by, None, "hello", util::now(), 0).unwrap();
        app.load_messages();
        (app.tickets[i].away, app.tickets[i].t.sandboxed) = (None, true);
        if up {
            runs(&mut app, "ENG-61", Opening::Resumed);
            hook(&mut app, "ENG-61", crate::status_file::HookState::Done, "sid-61");
        }
        pass(&mut app);
        assert_eq!((app.tickets[i].start, told(&rung)), (false, 0), "up: {up}");
        app.untell(Instant::now() + Duration::from_secs(6 * 60));
        assert!(toast(&app).unwrap().contains("it runs sandboxed"), "{:?}", toast(&app));
    }
}

/// A Claude Code without the hook for it: Esc, and then its "Interrupted" line, say the same.
#[test]
fn esc_holds_messages_where_no_hook_says_so() {
    use crate::status_file::HookState;
    let (mut app, rung) = claude_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-61");
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", HookState::Working, "sid-61");
    let esc = crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    app.tickets[i].status.key(Cli::Claude, &esc, || 0);
    send("0001", "acme-boss", "ENG-61", "hello");
    pass(&mut app);
    assert_eq!((told(&rung), replied("0001")), (0, false), "it may have stopped the turn");
    app.tickets[i].session.as_ref().unwrap().output(b"Interrupted by user\r\n");
    app.poll_status();
    pass(&mut app);
    assert!(app.tickets[i].status.stopped);
    assert_eq!(told(&rung), 0);
    assert!(answer("0001").1.contains("the user stopped its last turn"), "{}", answer("0001").1);
    // Only taskman knows of it, and it holds all the same.
    others_turn(&mut app, &rung);
    event(&mut app, "ENG-61", "working", "UserPromptSubmit", "go on");
    pass(&mut app);
    assert_eq!(told(&rung), 1);
}

/// One that can't be told, by its version or with its hooks off, is refused with why at once, or,
/// where that shows only once it has started, then. Nothing is kept.
#[test]
fn a_claude_session_that_cant_be_told_is_refused() {
    let old = Cli::Claude.cant_be_told(Some("2.1.60"), "/state/ENG-61.json".as_ref());
    let mut n = 0;
    for (deaf, why) in [(old, "2.1.83 or newer"), (None, "disableAllHooks")] {
        for starts in [false, true] {
            n += 1;
            let id = &format!("{n:04}");
            let (mut app, rung) = claude_app();
            let i = index(&app, "ENG-61");
            if starts {
                send(id, "acme-boss", "ENG-61", "hello");
                pass(&mut app);
                assert!(app.tickets[i].start && !replied(id));
                app.tickets[i].start = false;
            }
            runs(&mut app, "ENG-61", Opening::Empty);
            app.tickets[i].deaf = deaf.clone();
            app.tickets[i].watch.started = ago(60.0).unwrap();
            if !starts {
                send(id, "acme-boss", "ENG-61", "hello");
            }
            pass(&mut app);
            let (ok, said) = answer(id);
            assert!(!ok && said.contains("ENG-61 wasn't messaged") && said.contains(why), "{said}");
            assert_eq!((waiting("ENG-61"), told(&rung)), (vec![], 0));
        }
    }
}

/// Hooks turned off while it runs: the rings go unanswered, and the sender hears.
#[test]
fn a_ring_that_is_not_answered_reaches_the_sender() {
    let (mut app, _) = claude_app();
    app.messages.ring = Arc::new(|_, _| Err("Claude Code didn't run taskman's hook".into()));
    runs(&mut app, "ENG-61", Opening::Resumed);
    hook(&mut app, "ENG-61", crate::status_file::HookState::Done, "sid-61");
    send("0001", "acme-boss", "ENG-61", "hello");
    for _ in 0..4 {
        pass(&mut app);
        app.messages.retry_now();
    }
    let (ok, said) = answer("0001");
    assert!(!ok && said.contains("didn't run taskman's hook"), "{said}");
    assert_eq!(waiting("ENG-61"), []);
}
