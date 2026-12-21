//! Waiting on a slow action the service runs, such as a start or a stop: an operation, read
//! again with `wait_seconds` and its `ETag` until it ends, each step said as it starts and ends.
//! The operation's id is taken from the answer's body and checked; the `Location` header is never
//! followed.

use super::api::{self, Operation, Secret};
use super::auth::{Called, Session};
use super::client::Request;
use super::login::Pause;
use super::{Failure, exit};
use crate::{untrusted, util};
use std::time::{Duration, Instant};

/// How long a command waits on an operation before it stops waiting; the action goes on.
pub const LIMIT: Duration = Duration::from_secs(120);

/// The same for a create, which sets up a new box and so takes longer than a start: past the time
/// the service itself gives one, and its clean-up of one that failed, so its end is seen.
pub const CREATE_LIMIT: Duration = Duration::from_secs(13 * 60);

/// The same for a start that brings back a parked box, from when the service began it.
pub const RESTORE_LIMIT: Duration = Duration::from_secs(16 * 60);

/// How long a wait goes with nothing to say before it says it's still waiting.
const STILL: Duration = Duration::from_secs(60);

/// The longest the service holds a read for a change (`wait_seconds`).
const HOLD: u64 = 20;

/// The least time between two reads, should the service answer at once with nothing new.
const LEAST: Duration = Duration::from_secs(1);

/// Waits on `op`, the `what` as the service first answered it ("stop", "start"), saying each
/// step: the operation once it has ended, or `Unfinished` when `deadline` passed first, on the
/// clock. A read never runs past it, a renewal of the login in it included, and one the network
/// or a busy service kept from an answer is tried again while there's time; any other failure
/// says the action carries on at the service.
pub fn wait(
    session: &Session,
    op: Operation,
    what: &str,
    deadline: Instant,
    pause: Pause,
) -> Result<Result<Operation, Unfinished>, Failure> {
    let w = Waiting::for_end(what, STILL);
    wait_saying(session, op, &w, deadline, pause, &mut |line| eprintln!("{line}"))
}

/// `wait`, for someone to confirm `op`, the `what` ("delete"), or for it to end without: the
/// operation as it stands then. What has become of its steps by then is left for `wait` to say. A
/// failure says `meanwhile` of the request, which outlasts the wait.
pub fn confirm(
    session: &Session,
    op: Operation,
    what: &str,
    meanwhile: &str,
    deadline: Instant,
    pause: Pause,
) -> Result<Result<Operation, Unfinished>, Failure> {
    let w = Waiting {
        action: format!("the {what}"),
        meanwhile: meanwhile.into(),
        confirm: true,
        every: STILL,
    };
    wait_saying(session, op, &w, deadline, pause, &mut |line| eprintln!("{line}"))
}

/// What a wait is for, and how it speaks of it.
struct Waiting {
    /// "the stop".
    action: String,
    /// What a failure to read says of the action, which goes on without the wait.
    meanwhile: String,
    /// Whether it's over once the action is confirmed, rather than ended.
    confirm: bool,
    /// How long it goes with nothing new before it says it's still waiting.
    every: Duration,
}

impl Waiting {
    /// For the `what` ("stop", "start") to end.
    fn for_end(what: &str, every: Duration) -> Self {
        Self {
            action: format!("the {what}"),
            meanwhile: format!(
                "the {what} carries on at the service: `taskman remote status` says how it went"
            ),
            confirm: false,
            every,
        }
    }

    fn over(&self, op: &Operation) -> bool {
        op.ended() || self.confirm && op.status != "unconfirmed"
    }

    /// What it waits for, as in "still waiting for the stop".
    fn awaited(&self) -> &str {
        if self.confirm { "you to confirm" } else { &self.action }
    }
}

/// `wait`, for what `w` says, its lines said with `say`.
fn wait_saying(
    session: &Session,
    op: Operation,
    w: &Waiting,
    deadline: Instant,
    pause: Pause,
    say: &mut dyn FnMut(&str),
) -> Result<Result<Operation, Unfinished>, Failure> {
    check(&op)?;
    let mut steps = Steps::default();
    steps.say(&op, say);
    let (mut op, mut etag) = (op, None::<String>);
    // A token the service refused, renewed before the next read rather than sent again.
    let mut refused = None;
    // Why the last read got no answer to act on, if it didn't.
    let mut why = None;
    let began = Instant::now();
    let mut said = began;
    while !w.over(&op) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Err(Unfinished::of(&op, why, session)));
        }
        if said.elapsed() >= w.every {
            say(&still(began.elapsed(), w.awaited(), why.as_deref()));
            said = Instant::now();
        }
        let asked = Instant::now();
        match read_again(session, &op, etag.as_deref(), deadline, left, &mut refused) {
            Read::Same => why = None,
            Read::Changed(read, tag) => {
                why = None;
                etag = tag;
                op = *read;
                if !(w.confirm && w.over(&op)) && steps.say(&op, say) {
                    said = Instant::now();
                }
            }
            Read::Again(after, failed) => {
                why = Some(failed);
                let left = deadline.saturating_duration_since(Instant::now());
                // As long as the service asked, in slices, so a long one isn't a silent one.
                let mut rest = after.max(LEAST).min(left);
                while !rest.is_zero() {
                    let slice = rest.min(w.every.saturating_sub(said.elapsed()));
                    pause(slice);
                    rest = rest.saturating_sub(slice);
                    if said.elapsed() >= w.every {
                        say(&still(began.elapsed(), w.awaited(), why.as_deref()));
                        said = Instant::now();
                    }
                }
                continue;
            }
            // The read that ran out has no failure to say, and an earlier one's would be stale.
            Read::Late => {
                return Ok(Err(Unfinished::of(&op, None, session)));
            }
            // Nothing says it carries on: a service put back to an earlier state has no record of
            // it, and the box as it was then.
            Read::Lost => {
                return Err(session.may_have_ended(Failure::from(format!(
                    "the service has no record of {} any more, so how {} went isn't known: \
                     `taskman remote status` shows your box as it is",
                    w.action, w.action
                ))));
            }
            Read::Failed(f) => return Err(session.may_have_ended(carries_on(&f, &w.meanwhile))),
        }
        // At most one read a second, whatever the service answers.
        if !w.over(&op) && asked.elapsed() < LEAST {
            let left = deadline.saturating_duration_since(Instant::now());
            pause(LEAST.saturating_sub(asked.elapsed()).min(left));
        }
    }
    Ok(Ok(op))
}

/// A wait that ended at its deadline, the action still under way.
#[derive(Debug)]
pub struct Unfinished {
    /// Why the last read got no answer to act on, when it didn't: the network, or a busy service.
    why: Option<String>,
    /// Whether a renewal in it may have reached the service, with none saved since: then the
    /// login may have ended (`auth::MAY_HAVE_ENDED`).
    taken: bool,
    /// Whether one of its steps had failed, so what's left of it is the service's clean-up.
    pub failing: bool,
}

impl Unfinished {
    fn of(op: &Operation, why: Option<String>, session: &Session) -> Self {
        let failing = op.steps.iter().any(|s| s.status == "failed");
        Self { why, taken: session.renewal_taken(), failing }
    }

    /// `line`, then on lines of their own why the last read failed, if it did, and what to do
    /// should the login have ended.
    pub fn said(&self, line: &str) -> String {
        let mut said = line.to_string();
        if let Some(why) = &self.why {
            said.push_str(&format!("\nthe last read failed: {why}"));
        }
        if self.taken {
            said.push_str(&format!("\n{}", super::auth::MAY_HAVE_ENDED));
        }
        said
    }
}

/// What a read of an operation came to.
enum Read {
    /// No change (304).
    Same,
    /// The operation, and its ETag.
    Changed(Box<Operation>, Option<String>),
    /// No answer to act on, from the network or a busy service: try again after this long. Why.
    Again(Duration, String),
    /// The time ran out first.
    Late,
    /// The service doesn't know it.
    Lost,
    Failed(Failure),
}

/// Reads `op` again, held up to `HOLD` seconds for a change, and sent once, never past `deadline`
/// (`left` from now): `wait` tries again itself, so its deadline holds. A token refused is kept
/// in `refused` from one read to the next.
fn read_again(
    session: &Session,
    op: &Operation,
    etag: Option<&str>,
    deadline: Instant,
    left: Duration,
    refused: &mut Option<Secret>,
) -> Read {
    let hold = HOLD.min(left.as_secs()).max(1);
    let path = format!("/v1/operations/{}?wait_seconds={hold}", op.id);
    let headers: Vec<(&str, &str)> = etag.map(|e| ("If-None-Match", e)).into_iter().collect();
    let limit = Duration::from_secs(hold) + super::client::TIMEOUT;
    let request =
        Request { headers: &headers, limit, by: Some(deadline), ..Request::once("GET", &path) };
    let answer = match session.call_keeping(&request, refused) {
        Ok(a) => a,
        Err(Called::Network(f) | Called::Unsent(f)) => return Read::Again(LEAST, f.message),
        Err(Called::Busy(f, after)) => return Read::Again(after, f.message),
        Err(Called::Late(_)) => return Read::Late,
        Err(Called::Other(f)) => return Read::Failed(f),
    };
    // Read with a new token: one refused before stays behind, and a 401 to this one renews again.
    if answer.status != 401 {
        *refused = None;
    }
    match answer.status {
        304 => Read::Same,
        // The service's words without when to try again: taskman does that itself, and says so.
        s if super::client::retryable(s) => Read::Again(
            Duration::from_secs(answer.retry_after.unwrap_or(1)),
            api::Problem::read(s, &answer.body).message(),
        ),
        404 => Read::Lost,
        _ => match answer.read::<Operation>() {
            Ok(read) if read.id != op.id => {
                Read::Failed("the service answered about another action".into())
            }
            Ok(read) => Read::Changed(Box::new(read), answer.etag.clone()),
            Err(f) => Read::Failed(f),
        },
    }
}

/// `f`, then how the action stands all the same, `meanwhile`; its exit code kept.
fn carries_on(f: &Failure, meanwhile: &str) -> Failure {
    Failure::new(f.code, format!("{}; {meanwhile}", f.message.trim_end_matches('.')))
}

/// The line that shows a wait of `waited` so far for `what` hasn't hung, with `why` the last
/// read failed, if it did.
fn still(waited: Duration, what: &str, why: Option<&str>) -> String {
    let why = why.map(|w| format!("; the last read failed: {w}")).unwrap_or_default();
    format!("  still waiting for {what}, {} min so far{why}", waited.as_secs() / 60)
}

/// What a command says as it starts waiting on the `what` ("stop", "start"), after `line`.
pub fn waiting(line: &str, what: &str) -> String {
    format!("{line} (ctrl+c stops waiting; the {what} carries on)")
}

/// Operation `id` as it stands now, read by `by`: for one the client learned of from a box rather
/// than from starting it.
pub fn read(session: &Session, id: &str, by: Instant) -> Result<Operation, Failure> {
    if !api::usable_id(id) {
        return Err("the service sent an action's id taskman won't use; try again".into());
    }
    let path = format!("/v1/operations/{id}");
    let answer = session.call(&Request { by: Some(by), ..Request::repeatable("GET", &path) })?;
    if !answer.ok() {
        return Err(answer.problem().into());
    }
    let op: Operation = answer.read()?;
    if op.id != id {
        return Err("the service answered about another action; try again".into());
    }
    Ok(op)
}

/// Refuses an operation whose id can't go in a path.
fn check(op: &Operation) -> Result<(), Failure> {
    if api::usable_id(&op.id) {
        Ok(())
    } else {
        Err("the service sent an action's id taskman won't use; try again".into())
    }
}

/// What has been said of an operation's steps: each one once as it starts, once as it ends.
#[derive(Default)]
struct Steps {
    /// Each step's key (its name, and which of the steps by that name it is) and the last status
    /// said.
    said: Vec<(String, String)>,
}

impl Steps {
    /// Says what changed in `op`'s steps, with `say`; whether anything did.
    fn say(&mut self, op: &Operation, say: &mut dyn FnMut(&str)) -> bool {
        let lines = self.lines(op);
        for line in &lines {
            say(line);
        }
        !lines.is_empty()
    }

    /// The lines for what changed in `op`'s steps since the last call.
    fn lines(&mut self, op: &Operation) -> Vec<String> {
        let mut lines = Vec::new();
        for (i, step) in op.steps.iter().enumerate() {
            // By name, so a step that turns up in the middle doesn't make the later ones said
            // again.
            let nth = op.steps[..i].iter().filter(|s| s.name == step.name).count();
            let key = format!("{nth} {}", step.name);
            let last = self.said.iter().find(|(k, _)| *k == key).map(|(_, s)| s.as_str());
            // Said once as it starts, then once for each status after that. Never for one that was
            // ended before it started, with the action it's part of.
            let unstarted =
                step.started_at.is_none() && matches!(step.status.as_str(), "failed" | "cancelled");
            let new = match last {
                None => step.status != "queued" && !unstarted,
                Some(last) => last != step.status && step.status != "running",
            };
            if !new {
                continue;
            }
            let summary = untrusted::line(if step.summary.trim().is_empty() {
                &step.name
            } else {
                &step.summary
            });
            let took = match (step.started_at.as_deref(), step.ended_at.as_deref()) {
                (Some(a), Some(b)) => util::parse_ts(a)
                    .zip(util::parse_ts(b))
                    .map(|(a, b)| format!(" [{} s]", (b - a).max(0)))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            lines.push(match step.status.as_str() {
                "done" => format!("✔ {summary}{took}"),
                "failed" => format!("✘ {summary}{took}"),
                "cancelled" => format!("- {summary} (cancelled)"),
                "running" | "queued" => format!("  {summary}…"),
                other => format!("  {summary} ({})", untrusted::line(other)),
            });
            self.said.retain(|(k, _)| *k != key);
            self.said.push((key, step.status.clone()));
        }
        lines
    }
}

/// What happened to a create or a start the service couldn't carry on with because the box's
/// deadline passed meanwhile, and what to do: None for another action, whose own detail says.
fn deadline_passed(what: &str) -> Option<String> {
    let ended = match what {
        "create" => {
            "creating your box was interrupted, and its deadline passed before that could go on, \
             so it wasn't created"
        }
        "start" => {
            "starting your box was interrupted, and its deadline passed before that could go on, \
             so the box is stopped"
        }
        _ => return None,
    };
    Some(format!(
        "{ended}: run `taskman remote up` to try again; if that fails too, ask the service's support"
    ))
}

/// The failure for an operation that ended other than done: its error's detail, through
/// `untrusted`, with the exit code a script acts on.
pub fn failure(op: &Operation, what: &str) -> Failure {
    match (op.status.as_str(), &op.error) {
        ("cancelled", _) => Failure::from(format!("the {what} was cancelled")),
        (_, Some(e)) => {
            if e.code == "deadline_passed"
                // A parked box that couldn't be brought back is parked, not stopped.
                && op.restores_copy_id.is_none()
                && let Some(said) = deadline_passed(what)
            {
                return Failure::from(said);
            }
            let code = if e.code == "no_capacity" { exit::NO_CAPACITY } else { exit::FAILED };
            let detail = untrusted::line(&e.detail);
            let detail = if detail.trim().is_empty() {
                format!("the {what} failed ({})", untrusted::line(&e.code))
            } else {
                detail
            };
            Failure::new(code, detail)
        }
        ("failed", None) => {
            Failure::from(format!("the {what} failed, and the service didn't say why"))
        }
        // A status this taskman doesn't know: said as it is, success or not.
        (status, None) => Failure::from(format!(
            "the {what} ended as \"{}\": `taskman remote status` shows your box's state",
            untrusted::line(status)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::remote::client::Client;
    use crate::replay::{self, Answer};
    use crate::store;
    use serde_json::json;

    fn op(steps: &serde_json::Value, status: &str) -> Operation {
        serde_json::from_value(serde_json::json!({
            "id": "op_a1", "kind": "start", "box_id": "box_a1", "status": status,
            "created_at": "2026-12-06T09:30:00Z", "ended_at": null, "steps": steps, "error": null
        }))
        .unwrap()
    }

    fn step(
        summary: &str,
        status: &str,
        start: Option<&str>,
        end: Option<&str>,
    ) -> serde_json::Value {
        serde_json::json!({"name": "step_a", "summary": summary, "status": status,
            "started_at": start, "ended_at": end})
    }

    #[test]
    fn a_step_ended_before_it_started_isnt_listed() {
        let (began, ended) = (Some("2026-12-06T09:30:01Z"), Some("2026-12-06T09:30:07Z"));
        for (status, said) in
            [("cancelled", "- Waiting for you (cancelled)"), ("failed", "✘ Waiting for you [6 s]")]
        {
            let steps = json!([
                step("Waiting for you", status, began, ended),
                step("Doing step A", status, None, None)
            ]);
            assert_eq!(Steps::default().lines(&op(&steps, status)), [said]);
        }
        // One that was said as it started is said as it ends, whatever its times say.
        let mut s = Steps::default();
        s.lines(&op(&json!([step("Doing step A", "running", None, None)]), "running"));
        let over = op(&json!([step("Doing step A", "cancelled", None, None)]), "cancelled");
        assert_eq!(s.lines(&over), ["- Doing step A (cancelled)"]);
    }

    #[test]
    fn says_each_step_as_it_starts_and_ends() {
        let mut s = Steps::default();
        let queued = op(&serde_json::json!([step("Doing step A", "queued", None, None)]), "queued");
        assert!(s.lines(&queued).is_empty());
        let running = op(
            &serde_json::json!([step(
                "Doing step A",
                "running",
                Some("2026-12-06T09:30:01Z"),
                None
            )]),
            "running",
        );
        assert_eq!(s.lines(&running), ["  Doing step A…"]);
        assert!(s.lines(&running).is_empty(), "said once");
        let done = op(
            &serde_json::json!([step(
                "Doing step A",
                "done",
                Some("2026-12-06T09:30:01Z"),
                Some("2026-12-06T09:30:07Z")
            )]),
            "done",
        );
        assert_eq!(s.lines(&done), ["✔ Doing step A [6 s]"]);
        assert!(s.lines(&done).is_empty());
        // A step seen first when it has ended, a cancelled one, and a summary that isn't text.
        let mut s = Steps::default();
        let began = Some("2026-12-06T09:30:01Z");
        let ops = op(
            &serde_json::json!([
                step("\u{1b}[2JWiping", "failed", began, None),
                step("Doing step A", "cancelled", began, None),
                step(" ", "done", None, None),
            ]),
            "failed",
        );
        assert_eq!(s.lines(&ops), ["✘ [2JWiping", "- Doing step A (cancelled)", "✔ step_a"]);
    }

    #[test]
    fn a_failure_says_the_services_detail_with_its_exit_code() {
        let mut o = op(&serde_json::json!([]), "failed");
        o.error = serde_json::from_value(serde_json::json!({
            "code": "no_capacity", "detail": "No room\u{7}.", "offered_type": null
        }))
        .unwrap();
        let f = failure(&o, "start");
        assert_eq!((f.code, f.message.as_str()), (exit::NO_CAPACITY, "No room ."));
        o.error.as_mut().unwrap().code = "internal_error".into();
        o.error.as_mut().unwrap().detail = String::new();
        let f = failure(&o, "start");
        assert_eq!(
            (f.code, f.message.as_str()),
            (exit::FAILED, "the start failed (internal_error)")
        );
        // A code this taskman doesn't know: the service's words, or failing those the code.
        o.error.as_mut().unwrap().code = "later_code".into();
        assert_eq!(failure(&o, "create").message, "the create failed (later_code)");
        o.error.as_mut().unwrap().detail = "Something new.".into();
        assert_eq!(failure(&o, "create").message, "Something new.");
        // A deadline that passed: what's left, and what to do; another action's is the service's.
        o.error.as_mut().unwrap().code = "deadline_passed".into();
        for (what, left) in [("create", "it wasn't created"), ("start", "the box is stopped")] {
            let f = failure(&o, what);
            assert_eq!(f.code, exit::FAILED);
            assert!(f.message.contains(left), "{}", f.message);
            assert!(f.message.contains(": run `taskman remote up` to try again"), "{}", f.message);
        }
        assert_eq!(failure(&o, "stop").message, "Something new.");
        o.error = None;
        o.status = "cancelled".into();
        assert_eq!(failure(&o, "stop").message, "the stop was cancelled");
        // A status this taskman doesn't know, as text: neither a failure nor a success.
        o.status = "superseded\u{1b}".into();
        assert_eq!(
            failure(&o, "stop").message,
            "the stop ended as \"superseded\": `taskman remote status` shows your box's state"
        );
    }

    /// Waits on a create the service answers about with `answers`, saying it's still waiting after
    /// `every`: what it said, and the pauses it asked for, slept through if `sleeps`.
    fn waited(answers: Vec<Answer>, every: Duration, sleeps: bool) -> (Vec<String>, Vec<Duration>) {
        let dir = store::scratch::dir().join("operation-wait");
        let tokens = json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        let login = Login::new(&dir, Kept::File).at(crate::remote::client::TEST_SERVICE);
        login.save(&serde_json::from_value(tokens).unwrap()).unwrap();
        let server = replay::serve_answers(answers);
        let client = Client::without_waits(&server.url);
        let session = Session::new(&client, login);
        let mut first = op(&json!([]), "running");
        first.id = "op_a1".into();
        let (mut said, mut pauses) = (Vec::new(), Vec::new());
        let by = Instant::now() + CREATE_LIMIT;
        let pause = &mut |d| {
            pauses.push(d);
            if sleeps {
                std::thread::sleep(d);
            }
        };
        let say = &mut |l: &str| said.push(l.to_string());
        let w = Waiting::for_end("create", every);
        let ended = wait_saying(&session, first, &w, by, pause, say).unwrap();
        assert_eq!(ended.unwrap().status, "done");
        (said, pauses)
    }

    fn read_as(status: &str) -> Answer {
        let body = json!({"id": "op_a1", "kind": "create", "box_id": "box_a1", "status": status,
            "created_at": "2026-12-06T09:30:00Z", "ended_at": null, "steps": [], "error": null});
        Answer::new(200, body.to_string())
    }

    #[test]
    fn a_wait_with_nothing_new_says_so_now_and_then() {
        let held = Duration::from_millis(60);
        let answers = vec![read_as("running").after(held), read_as("done")];
        let (said, _) = waited(answers, Duration::from_millis(50), false);
        assert!(said.contains(&"  still waiting for the create, 0 min so far".into()), "{said:?}");
    }

    #[test]
    fn a_long_pause_the_service_asks_for_is_kept_in_slices() {
        let busy = Answer::new(503, r#"{"code": "unavailable", "detail": "Busy."}"#)
            .header("Retry-After", "150");
        let (_, pauses) = waited(vec![busy, read_as("done")], STILL, false);
        assert_eq!(pauses.iter().sum::<Duration>(), Duration::from_secs(150), "{pauses:?}");
        assert!(pauses.len() >= 3 && pauses.iter().all(|p| *p <= STILL), "{pauses:?}");
        // And says it's still waiting between them.
        let busy = Answer::new(503, r#"{"code": "unavailable", "detail": "Busy."}"#);
        let (said, _) = waited(vec![busy, read_as("done")], Duration::from_millis(200), true);
        assert!(said.iter().any(|l| l.contains("the last read failed: ")), "{said:?}");
    }

    #[test]
    fn a_long_wait_says_it_hasnt_hung() {
        let s = Duration::from_secs;
        assert_eq!(
            still(s(61), "the create", None),
            "  still waiting for the create, 1 min so far"
        );
        assert_eq!(
            still(s(245), "the create", Some("can't reach it")),
            "  still waiting for the create, 4 min so far; the last read failed: can't reach it"
        );
    }

    fn named(name: &str, summary: &str, status: &str) -> serde_json::Value {
        serde_json::json!({"name": name, "summary": summary, "status": status,
            "started_at": null, "ended_at": null})
    }

    #[test]
    fn steps_go_by_name_and_an_unknown_status_shows_as_text() {
        let mut s = Steps::default();
        let one = op(&serde_json::json!([named("step_a", "Doing step A", "running")]), "running");
        assert_eq!(s.lines(&one), ["  Doing step A…"]);
        // A step that turns up before it: the later one isn't said again.
        let two = op(
            &serde_json::json!([
                named("step_b", "Doing step B", "skipped"),
                named("step_a", "Doing step A", "running")
            ]),
            "running",
        );
        assert_eq!(s.lines(&two), ["  Doing step B (skipped)"]);
        assert!(s.lines(&two).is_empty());
    }
}
