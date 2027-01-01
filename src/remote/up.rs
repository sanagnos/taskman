//! `taskman remote up`: creates the box the first time, once its price is agreed to, starts it when
//! it's stopped, brings it back when it's parked, waits for it and attaches. A box that's stopping
//! is waited on, then started; one starting already is joined. One being parked, or parked while
//! `up` waited, is left alone: a park is undone only by an `up` run after it. When the service has
//! no room for the box's type, a faster type it offers can be taken for this one start, at the
//! prompt or with `--type`.

use super::api::{Account, BoxType, BoxWithTimer, Operation, Problem, RemoteBox};
use super::attach::{self, the_box};
use super::auth::Session;
use super::client::{self, Body, Client, Request};
use super::login::Pause;
use super::status::{self, Terms, session};
use super::{Failure, exit, operation};
use crate::{untrusted, util};
use std::path::Path;
use std::time::{Duration, Instant};

/// What `up` was asked for.
pub struct Up {
    /// A box type's id for this one start.
    pub type_id: Option<String>,
    /// Attach once the box runs.
    pub attach: bool,
    /// Create the first box without asking.
    pub create: bool,
}

/// Asked whether to start or create the box on the faster type the service offers, in
/// `offer_question`'s words: yes or no, no when there's nobody to ask.
pub type Offer<'a> = &'a mut dyn FnMut(&BoxType, &str) -> bool;

/// Asked whether to create the box, in `agree`'s words: yes or no, none when there's
/// nobody to ask.
pub type Confirm<'a> = &'a mut dyn FnMut(&str) -> Option<bool>;

/// How many times `up` goes round (a create agreed to, a box that turned up or went meanwhile, a
/// stop to wait out, a faster type taken) before it gives up.
const ROUNDS: usize = 7;

/// How long to wait before reading the box again, when there's no operation to wait on: a box
/// stopping, or a create of this `up`'s own still being made.
const AGAIN: Duration = Duration::from_secs(2);

/// The least `up` waits on a parked box coming back, however long ago the clocks say it began.
const LEAST_RESTORE: Duration = Duration::from_secs(60);

/// How long `up` waits: on a create, on a parked box coming back, and on anything else.
#[derive(Clone, Copy)]
pub struct Limits {
    pub create: Duration,
    pub restore: Duration,
    pub start: Duration,
}

pub const LIMITS: Limits = Limits {
    create: operation::CREATE_LIMIT,
    restore: operation::RESTORE_LIMIT,
    start: operation::LIMIT,
};

pub fn up(
    client: &Client,
    dir: &Path,
    up: Up,
    limits: Limits,
    pause: Pause,
    offer: Offer,
    confirm: Confirm,
) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    // A box started that can't be attached to costs money for nothing.
    if up.attach {
        attach::can_attach(dir)?;
    }
    // Each start gets the whole limit, every call in it counted: one on a faster type, or after a
    // stop, is a new one.
    let mut began = Instant::now();
    let mut type_id = up.type_id;
    // Every type asked for, so none is offered twice.
    let mut asked: Vec<String> = type_id.iter().cloned().collect();
    // A create's key, kept until the service has answered it, so a create sent again is the same.
    let mut key = None;
    let mut no_room_last = None;
    let mut seen = false;
    let mut read = None;
    let mut agreed = None;
    let mut terms = None;
    for n in 0..ROUNDS {
        let mut start = Start {
            type_id: type_id.as_deref(),
            key: &mut key,
            seen: &mut seen,
            first: n == 0,
            read: &mut read,
            create: up.create,
            agreed: &mut agreed,
            terms: &mut terms,
            by: began + limits.start,
            create_by: began + limits.create,
            restore: limits.restore,
            pause: &mut *pause,
            confirm: &mut *confirm,
        };
        match round(&session, &mut start)? {
            Round::Running { fresh } => return then(client, dir, up.attach, fresh),
            Round::Again => {}
            Round::Anew => began = Instant::now(),
            Round::NoRoom(op) => {
                // Nor the type a create was agreed to for.
                asked.extend(agreed.iter().flatten().cloned());
                let t = no_room(&op, &asked)?;
                let creating = op.kind == "create";
                // A create it joined takes its box away as it fails, and this `up` creates none
                // in its place (`Start::seen`): a yes would come to nothing.
                let joined_create = seen && creating;
                // A yes is a command of its own, about the box as the failed start left it: read
                // before the question, or not asked.
                let left = if creating {
                    None
                } else {
                    let by = Some(Instant::now() + client::BRIEF);
                    the_box(&session, by).ok().flatten().map(|b| Seen::of(&b))
                };
                let unread = !creating && left.is_none();
                let terms = known(&session, &mut terms, Instant::now() + client::BRIEF);
                let question = offer_question(&t, creating, &terms);
                if joined_create || unread || !offer(&t, &question) {
                    let id = untrusted::line(&t.id);
                    let rate = terms.at_rate(&t);
                    let create = if up.create { " --create" } else { "" };
                    let how = if creating {
                        format!(
                            "`taskman remote up --type {id}{create}` creates it on the faster \
                             type {}",
                            status::priced(&t, &terms)
                        )
                    } else {
                        format!(
                            "`taskman remote up --type {id}` starts it on the faster type{rate}"
                        )
                    };
                    let failed = operation::failure(&op, what(&op)).message;
                    return Err(Failure::new(exit::NO_CAPACITY, format!("{failed} ({how})")));
                }
                read = left;
                asked.push(t.id.clone());
                type_id = Some(t.id);
                began = Instant::now();
                no_room_last = Some(op);
            }
        }
    }
    if let Some(op) = no_room_last {
        return Err(operation::failure(&op, what(&op)));
    }
    Err("your box kept changing while taskman waited for it: `taskman remote status` says where \
         it is"
        .into())
}

/// What a round came to.
enum Round {
    /// The box runs; `fresh` when this round started it, so its ssh may not be up yet.
    Running { fresh: bool },
    /// Look at the box again: it turned up, went, or stopped.
    Again,
    /// A stop was waited out, a create cancelled, or one agreed to: look again, with the whole time
    /// for what the box needs then.
    Anew,
    /// The start failed for want of room.
    NoRoom(Box<Operation>),
}

/// A start, as a round goes about it.
struct Start<'a> {
    /// A box type's id for this one start.
    type_id: Option<&'a str>,
    /// The key of a create the service hasn't answered yet.
    key: &'a mut Option<String>,
    /// Whether the account had a box at an earlier look, or a create that ended as cancelled. A box
    /// that's gone since was deleted, and a new one costs money, so this `up` creates none.
    seen: &'a mut bool,
    /// The first look of this `up`. A box parked since is left alone.
    first: bool,
    /// The box as this command first read it, sent with every try to start it, so the service
    /// refuses one that would undo a stop or a park asked for since.
    read: &'a mut Option<Seen>,
    /// Create without asking.
    create: bool,
    /// The type of the box the user agreed to create, none when the service names none: that very
    /// type is sent, and a create sent again isn't asked about again.
    agreed: &'a mut Option<Option<String>>,
    /// How the account pays, once read (`known`).
    terms: &'a mut Option<Terms>,
    /// When the start's time to wait runs out, every call in it counted.
    by: Instant,
    /// The same once what's waited on turns out to be a create, this `up`'s own or one it joins.
    create_by: Instant,
    /// How long a parked box may take to come back, from when the service began it.
    restore: Duration,
    pause: Pause<'a>,
    confirm: Confirm<'a>,
}

#[derive(PartialEq)]
struct Seen {
    state: String,
    changed_at: Option<String>,
    /// A stop queued behind the operation under way, which a start may cancel.
    queued: Option<String>,
}

impl Seen {
    fn of(b: &RemoteBox) -> Self {
        Self {
            state: b.state.clone(),
            changed_at: b.state_changed_at.clone(),
            queued: b.queued_operation_id.clone(),
        }
    }
}

impl Start<'_> {
    /// Waits `AGAIN` before the next round, or what's left of the time.
    fn again(&mut self) -> Round {
        (self.pause)(AGAIN.min(client::time_left(Some(self.by))));
        Round::Again
    }
}

/// One look at the box and what it needs: created, started, or waited on.
fn round(session: &Session, s: &mut Start) -> Result<Round, Failure> {
    let Some(b) = the_box(session, Some(s.by))? else {
        if *s.seen {
            return Err("your box is gone: it was deleted, or its create was cancelled. \
                        `taskman remote up` again creates a new one"
                .into());
        }
        // The box may have turned up while a question stood.
        if s.agreed.is_none() && agree(session, s)? {
            return Ok(Round::Anew);
        }
        return create(session, s);
    };
    *s.seen = true;
    let now = Seen::of(&b);
    if b.state == "parked" {
        if s.first {
            let account = status::account(session, s.by);
            *s.terms = account.as_ref().ok().map(Terms::of);
            eprintln!("{}", brings_back(&b, account.as_ref()));
        // Unless its start found no room, and a faster type was taken.
        } else if s.read.as_ref() != Some(&now) {
            return Err(Failure::new(
                exit::BOX_STOPPED,
                "your box was parked while taskman waited, so it was left as it is: `taskman \
                 remote up` again brings it back",
            ));
        }
    }
    s.read.get_or_insert(now);
    match b.state.as_str() {
        "stopping" => match b.operation_id.as_deref() {
            Some(id) => wait_out_stop(session, id, s),
            None => Ok(s.again()),
        },
        // Not even asked for: the park may end before the start gets there, which would undo it.
        "parking" => Err(being_parked()),
        "deleting" => Err("your box is being deleted, so it can't be started: `taskman remote \
                           status` says when it's gone"
            .into()),
        _ => start(session, &b, s),
    }
}

/// The failure for a box that's being parked: waiting to start it would undo the park.
fn being_parked() -> Failure {
    Failure::new(
        exit::BOX_STOPPED,
        "your box is being parked, so it wasn't started: once that's done, `taskman remote up` \
         brings it back",
    )
}

/// The failure for a start refused as the box was stopped or parked since it was read: the
/// service's words, and why the start it names failed, if it names one.
fn changed(session: &Session, p: Problem, by: Instant) -> Failure {
    let by = by.min(Instant::now() + client::BRIEF);
    let last = p.operation_id.as_deref().and_then(|id| operation::read(session, id, by).ok());
    let why = last.and_then(|op| op.error).map(|e| untrusted::line(&e.detail));
    let mut f = Failure::from(p);
    if let Some(why) = why.filter(|w| !w.trim().is_empty()) {
        f.message = format!("{} The last start: {why}", f.message);
    }
    f
}

/// How the account pays, read unless `terms` has it: only for what's said of the price, so a
/// failure is `Terms::Unread`, and read again the next time.
fn known(session: &Session, terms: &mut Option<Terms>, by: Instant) -> Terms {
    if terms.is_none() {
        *terms = status::account(session, by).ok().as_ref().map(Terms::of);
    }
    terms.unwrap_or(Terms::Unread)
}

/// What `up` says before it brings back the parked box `b`: that its drives cost again, and how
/// much by the `account`'s types, as a parked box's own type leaves that out. On a
/// plan, or with one needed, nothing is said of a price the service doesn't give.
fn brings_back(b: &RemoteBox, account: Result<&Account, &Failure>) -> String {
    let terms = account.map_or(Terms::Unread, Terms::of);
    let own = b.box_type.as_ref().and_then(|own| {
        account
            .ok()?
            .box_types
            .iter()
            .flatten()
            .find(|t| t.id == own.id)
            .map(|t| t.storage_rate.as_ref())
    });
    let start = "This brings your parked box back from its copy.";
    let by_plan = matches!(terms, Terms::Plan { .. } | Terms::PlanNeeded);
    if by_plan && own.flatten().is_none() {
        // A plan's hours are said as the box starts.
        let needed = terms.said().filter(|_| terms == Terms::PlanNeeded);
        return needed.map_or(start.into(), |said| format!("{start} {said}"));
    }
    let drives = match own.map(|rate| rate.map(status::monthly)) {
        Some(None) => "The service gave no price for its drives".into(),
        Some(Some(Some(price))) => format!("Its drives are charged for again: {price}"),
        _ => "Its drives are charged for again, at a price taskman couldn't read".into(),
    };
    format!("{start} {drives}.")
}

/// Waits on the stop `id` under way, so the box can be asked to start once it has stopped: the
/// service refuses when someone asked for that stop since this `up` read the box.
fn wait_out_stop(session: &Session, id: &str, s: &mut Start) -> Result<Round, Failure> {
    let op = operation::read(session, id, s.by)?;
    if op.kind == "park" {
        return if op.ended() { Ok(s.again()) } else { Err(being_parked()) };
    }
    let line = "Your box is stopping; up goes on once it has stopped";
    eprintln!("{}:", operation::waiting(line, "stop"));
    if let Err(unfinished) = operation::wait(session, op, "stop", s.by, &mut *s.pause)? {
        return Err(still("stopping", &unfinished));
    }
    Ok(Round::Anew)
}

/// Settles which type the first box is of, and asks whether to create it, with its price: nothing
/// is made, here or at the service, without a yes. Whether it asked.
fn agree(session: &Session, s: &mut Start) -> Result<bool, Failure> {
    let account = status::account(session, s.by)?;
    let terms = *s.terms.insert(Terms::of(&account));
    let types = &account.box_types;
    let new = status::new_type(types, s.type_id);
    let unknown =
        if types.is_empty() { "the service didn't give" } else { "taskman couldn't read" };
    let mut said = match &new {
        Some(t) => format!("This creates your box: {}.", status::priced(t, &terms)),
        None if terms == Terms::Hourly => {
            format!("This creates your box; {unknown} its type or price: {}.", status::CHARGED)
        }
        None => format!("This creates your box; {unknown} its type."),
    };
    if let Some(plan) = terms.said() {
        said = format!("{said} {plan}");
    }
    let asks = !s.create;
    if asks {
        match (s.confirm)(&format!("{said} Create it? [y/N] ")) {
            Some(true) => {}
            Some(false) => return Err(Failure::new(exit::DECLINED, "nothing was created")),
            None => {
                return Err(Failure::new(
                    exit::BOX_STOPPED,
                    format!(
                        "you have no box yet, and nothing was created, as there was nobody to \
                         ask. {said} Add --create to create it without being asked"
                    ),
                ));
            }
        }
    } else {
        eprintln!("{said}");
    }
    *s.agreed = Some(new.map(|t| t.id));
    Ok(asks)
}

/// Creates the first box: under a key of this attempt's own, kept until the service answers it,
/// so a request sent again after a lost answer, or while the first is still being made, creates
/// no second one.
fn create(session: &Session, s: &mut Start) -> Result<Round, Failure> {
    if s.key.is_none() {
        let key = util::uuid_v4().map_err(|e| format!("couldn't make a request key: {e}"))?;
        *s.key = Some(key);
    }
    let key = s.key.clone().unwrap_or_default();
    // A faster type taken since goes before the one agreed to.
    let agreed = s.agreed.as_ref().and_then(|id| id.as_deref());
    let body = start_body(s.type_id.or(agreed), None);
    let headers = [("Idempotency-Key", key.as_str())];
    let answer = session.call(&Request {
        headers: &headers,
        body: Body::Json(&body),
        by: Some(s.by),
        ..Request::repeatable("POST", "/v1/boxes")
    })?;
    // This create's own first try, which the service is still making: the same again shortly.
    if answer.status == 409 && answer.problem().code == "idempotency_key_in_use" {
        return Ok(s.again());
    }
    *s.key = None;
    match answer.status {
        202 => {}
        // Made meanwhile, by another `up`: start that one.
        409 if answer.problem().code == "box_exists" => return Ok(Round::Again),
        _ => return Err(answer.problem().into()),
    }
    let line = "Creating your box, which can take a few minutes";
    eprintln!("{}:", operation::waiting(line, "create"));
    wait(session, answer.read()?, s)
}

/// Starts box `b`, or joins the start under way; for one running already, moves its deadline.
fn start(session: &Session, b: &RemoteBox, s: &mut Start) -> Result<Round, Failure> {
    let type_id = s.type_id;
    let body = start_body(type_id, s.read.as_ref());
    // A start of a box starting already joins that start, so sending it twice does no harm.
    let path = format!("/v1/boxes/{}/start", b.id);
    let answer = session.call(&Request {
        body: Body::Json(&body),
        by: Some(s.by),
        ..Request::repeatable("POST", &path)
    })?;
    match answer.status {
        200 => {
            let running: BoxWithTimer = answer.read()?;
            if type_id.is_some() {
                eprintln!("Your box is running already, on its own type: --type is for a start.");
            }
            if running.timer_failed {
                eprintln!("{}", deadline_kept(&running.remote_box));
            }
            return Ok(Round::Running { fresh: false });
        }
        202 => {}
        // Gone since the list: look again.
        404 => return Ok(Round::Again),
        409 if answer.problem().code == "box_busy" => {
            // Stopping since the list: wait on that stop, as the service names it.
            let p = answer.problem();
            return match p.operation_id.as_deref().filter(|id| super::api::usable_id(id)) {
                Some(id) => wait_out_stop(session, id, s),
                None => Ok(s.again()),
            };
        }
        409 if answer.problem().code == "state_changed" => {
            return Err(changed(session, answer.problem(), s.by));
        }
        _ => return Err(answer.problem().into()),
    }
    let op: Operation = answer.read()?;
    // Not a stop queued behind the start, say, whose end would pass for the box running.
    if !matches!(op.kind.as_str(), "create" | "start") {
        return Ok(s.again());
    }
    if op.restores_copy_id.is_some() {
        let began = op.created_at.as_deref().and_then(util::parse_ts);
        // By the service's own clock when it says the time, as this PC's may be wrong.
        let age = began.map_or(0, |t| answer.date.unwrap_or_else(util::now).saturating_sub(t));
        let age = Duration::from_secs(u64::try_from(age).unwrap_or(0));
        let left = s.restore.saturating_sub(age).max(LEAST_RESTORE.min(s.restore));
        s.by = Instant::now() + left;
    }
    let restoring = op.restores_copy_id.is_some();
    let joined = !matches!(b.state.as_str(), "stopped" | "parked");
    let creating = op.kind == "create";
    if joined && type_id.is_some() {
        eprintln!(
            "Your box is {} already, so --type changes nothing this time.",
            if creating { "being created" } else { "starting" }
        );
    }
    let line = match (creating, joined) {
        (true, _) => "Your box is being created, which can take a few minutes",
        (false, true) if restoring => {
            "Your box is being brought back from its copy, which can take some minutes"
        }
        (false, false) if restoring => {
            "Bringing your box back from its copy, which can take some minutes"
        }
        (false, true) => "Your box is starting",
        (false, false) => "Starting your box",
    };
    eprintln!("{}:", operation::waiting(line, what(&op)));
    let own = b.box_type.as_ref().filter(|t| type_id.is_none_or(|id| id == t.id));
    if let Some(said) = runs_on(own, &known(session, s.terms, s.by)) {
        eprintln!("{said}");
    }
    // A stop asked for since the box was read stays queued behind the start this one joined.
    let by = s.by.min(Instant::now() + client::BRIEF);
    let now = the_box(session, Some(by)).ok().flatten();
    if now.is_some_and(|now| now.id == b.id && now.queued_operation_id.is_some()) {
        eprintln!("Your box was asked to stop meanwhile, so it stops again once it's up.");
    }
    wait(session, op, s)
}

/// What a box that starts runs on: the plan, whatever its type, or else the rate of `own`, its own
/// type, none when it starts on another.
fn runs_on(own: Option<&BoxType>, terms: &Terms) -> Option<String> {
    terms.said().or_else(|| {
        let rate = terms.at_rate(own?);
        rate.strip_prefix(", ").map(|rate| format!("Your box runs {rate}."))
    })
}

/// Waits on the create or start `op`: the box runs once it's done. How long goes by the
/// operation's own kind: a start's request may have joined a create under way.
fn wait(session: &Session, op: Operation, s: &mut Start) -> Result<Round, Failure> {
    let (what, creating) = (what(&op), op.kind == "create");
    let restoring = op.restores_copy_id.is_some();
    let (by, doing) = match (creating, restoring) {
        (true, _) => (s.create_by, "being created"),
        (_, true) => (s.by, "being brought back from its copy"),
        _ => (s.by, "starting"),
    };
    let op = match operation::wait(session, op, what, by, &mut *s.pause)? {
        Ok(op) => op,
        Err(unfinished) if creating && unfinished.failing => {
            return Err(Failure::new(
                exit::TIMED_OUT,
                unfinished.said(
                    "creating your box failed, and the service is still removing what it made: \
                     once `taskman remote status` shows no box, `taskman remote up` creates one \
                     again",
                ),
            ));
        }
        Err(unfinished) if restoring && unfinished.failing => {
            return Err(Failure::new(
                exit::TIMED_OUT,
                unfinished.said(
                    "a step of bringing your box back failed, and the service is still busy with \
                     it: once `taskman remote status` shows the box parked, `taskman remote up` \
                     tries again",
                ),
            ));
        }
        Err(unfinished) => return Err(still(doing, &unfinished)),
    };
    match (op.status.as_str(), &op.error) {
        ("done", _) => Ok(Round::Running { fresh: true }),
        ("failed", Some(e)) if e.code == "no_capacity" => Ok(Round::NoRoom(Box::new(op))),
        // Cancelled by a stop: look again. A create may have used up a start's time by then, and
        // with no box left it isn't made again: that takes another yes.
        ("cancelled", _) if creating => {
            *s.seen = true;
            // Nor is a box it left stopped started: the service refuses that for one read as this.
            let creating = Seen { state: "creating".into(), changed_at: None, queued: None };
            s.read.get_or_insert(creating);
            Ok(Round::Anew)
        }
        ("cancelled", _) if !restoring => Ok(Round::Again),
        ("failed", Some(e)) if restoring && e.code == "restored" => {
            let said = untrusted::line(&e.detail);
            let said = said.trim().trim_end_matches('.');
            let said = if said.is_empty() { String::new() } else { format!("{said}; ") };
            Err(Failure::from(format!(
                "{said}whether your box came back isn't known: `taskman remote status` shows it"
            )))
        }
        _ => Err(operation::failure(&op, what)),
    }
}

/// What `op` was, in words: a create or a start.
fn what(op: &Operation) -> &'static str {
    if op.kind == "create" { "create" } else { "start" }
}

/// The faster type a start that failed for want of room offers, checked; else the failure to
/// end with. A type `asked` for already isn't offered again.
fn no_room(op: &Operation, asked: &[String]) -> Result<BoxType, Failure> {
    let offered = op.error.as_ref().and_then(|e| e.offered_type.clone());
    match offered {
        Some(t) if super::api::usable_id(&t.id) && !asked.contains(&t.id) => Ok(t),
        _ => Err(operation::failure(op, what(op))),
    }
}

/// The question for the faster type `t`, as `up` asks it. For a first box, `creating`, it has the
/// type's whole price, as the one agreed to was another's; a box there already has its drives.
fn offer_question(t: &BoxType, creating: bool, terms: &Terms) -> String {
    if creating {
        return format!(
            "The service has no room for your box's type now, but there may be for the faster type \
             {}. Create your box on it this once? [y/N] ",
            status::priced(t, terms)
        );
    }
    let rate = terms.at_rate(t);
    format!(
        "The service has no room for your box's type now. The faster type {}{rate} may have room: \
         start your box on it this once? [y/N] ",
        status::type_name(t)
    )
}

/// The body of a create, or of a start of a box as it was `read`: with no queued stop said as
/// none, since a start that leaves it out cancels any. A service from before these ignores them.
fn start_body(type_id: Option<&str>, read: Option<&Seen>) -> serde_json::Value {
    let mut body = match read {
        Some(read) => serde_json::json!({
            "expected_state": read.state,
            "expected_state_changed_at": read.changed_at,
            "expected_queued_operation_id": read.queued,
        }),
        None => serde_json::json!({}),
    };
    if let Some(id) = type_id {
        body["type_id"] = id.into();
    }
    body
}

fn deadline_kept(b: &RemoteBox) -> String {
    let at = b.deadline_at.as_deref().and_then(util::parse_ts);
    let at = at.map(|t| format!(", at {}", status::local_at(t))).unwrap_or_default();
    format!(
        "taskman remote: the box's deadline couldn't be moved, so it stops as it would have{at}"
    )
}

fn still(doing: &str, unfinished: &operation::Unfinished) -> Failure {
    Failure::new(
        exit::TIMED_OUT,
        unfinished.said(&format!(
            "your box is still {doing}, and carries on without taskman: run `taskman remote up` \
             again to wait for it"
        )),
    )
}

/// Attaches to the running box, once its ssh is up when it has just started; or says how.
fn then(client: &Client, dir: &Path, attach: bool, fresh: bool) -> Result<i32, Failure> {
    if attach {
        eprintln!("Your box is running. Attaching…");
        return attach::attach(client, dir, fresh.then_some(attach::SSH_WAIT));
    }
    eprintln!("Your box is running: `taskman remote attach` takes you into it.");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::api::Seconds;
    use crate::remote::auth::{Kept, Login};
    use crate::remote::ssh;
    use crate::replay::{self, Answer};
    use crate::store;
    use serde_json::json;

    fn logged_in(name: &str) -> std::path::PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        dir
    }

    fn boxes(state: &str) -> Answer {
        Answer::new(200, json!({"boxes": [{"id": "box_a1", "state": state}]}).to_string())
    }

    /// The box as `up` reads it once its start is under way.
    fn under_way() -> Answer {
        boxes("starting")
    }

    fn seen(state: &str, minute: u32) -> serde_json::Value {
        json!({"id": "box_a1", "state": state, "operation_id": "op_a1", "type": type_a(),
            "state_changed_at": format!("2026-12-06T09:{minute:02}:00Z")})
    }

    /// The list with the box in `state` since `minute` past nine, `op_a1` its operation if any.
    fn since(state: &str, minute: u32) -> Answer {
        Answer::new(200, json!({ "boxes": [seen(state, minute)] }).to_string())
    }

    /// What each start named of the box, and the type.
    fn sent(got: &[replay::Request]) -> Vec<serde_json::Value> {
        let starts = got.iter().filter(|r| r.line.starts_with(START));
        starts.map(|r| serde_json::from_str(&r.body).unwrap()).collect()
    }

    /// A start's body, for a box read in `state` since `minute` past nine.
    fn names(state: &str, minute: u32) -> serde_json::Value {
        json!({"expected_state": state, "expected_queued_operation_id": null,
            "expected_state_changed_at": format!("2026-12-06T09:{minute:02}:00Z")})
    }

    fn no_box() -> Answer {
        Answer::new(200, r#"{"boxes": []}"#)
    }

    fn op(status: u16, kind: &str, state: &str, error: &serde_json::Value) -> Answer {
        Answer::new(status, op_body(kind, state, error).to_string())
    }

    fn op_body(kind: &str, state: &str, error: &serde_json::Value) -> serde_json::Value {
        json!({"id": "op_a1", "kind": kind, "box_id": "box_a1", "status": state,
            "created_at": "2026-12-06T09:30:00Z", "ended_at": null,
            "steps": [{"name": "step_a", "summary": "Doing step A", "status": state,
                "started_at": null, "ended_at": null}],
            "error": error})
    }

    fn no_room(offered: &serde_json::Value) -> Answer {
        let error = json!({"code": "no_capacity", "detail": "No room just now.",
            "offered_type": offered});
        op(200, "start", "failed", &error)
    }

    fn faster(id: &str) -> serde_json::Value {
        json!({"id": id, "vcpus": 4, "memory_gib": 8, "rate": {"per_hour": "2", "currency": "XXX"}})
    }

    fn type_b() -> serde_json::Value {
        faster("type_b")
    }

    /// The box's certificate, its ssh on `port` of this machine.
    fn certificate(port: u16) -> Answer {
        let body = json!({
            "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
            "address": "127.0.0.1", "port": port, "ssh_user": "user_a",
            "host_keys": [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
            "deadline_at": "2026-12-06T21:40:00Z", "timer_failed": false
        });
        Answer::new(200, body.to_string())
    }

    const COPY: &str = "copy_a1";

    /// A start that brings the box back, begun at 09:30.
    fn restore(status: u16, state: &str, error: &serde_json::Value) -> Answer {
        let mut op = op_body("start", state, error);
        op["restores_copy_id"] = COPY.into();
        Answer::new(status, op.to_string())
    }

    fn requests(ran: &Ran) -> Vec<&str> {
        ran.got.iter().map(|r| r.line.trim_end_matches(" HTTP/1.1")).collect()
    }

    const LIST: &str = "GET /v1/boxes";
    const START: &str = "POST /v1/boxes/box_a1/start";
    const READ: &str = "GET /v1/operations/op_a1?wait_seconds=20";

    #[test]
    fn brings_a_parked_box_back() {
        let dir = logged_in("up-parked");
        let none = json!(null);
        let parked = || vec![since("parked", 1), account(&json!([type_a()]))];
        let mut answers = parked();
        answers.extend([restore(202, "running", &none), under_way(), restore(200, "done", &none)]);
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result, Ok(0));
        assert_eq!(requests(&ran), [LIST, "GET /v1/account", START, LIST, READ]);
        // With no price to be had, it's brought back all the same.
        let unread = || Answer::new(400, "{}");
        let mut answers = vec![since("parked", 1), unread()];
        answers.extend([restore(202, "running", &none), unread(), under_way()]);
        answers.push(restore(200, "done", &none));
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result, Ok(0));
        // No room: the faster type is taken, for the same copy.
        let full = json!({"code": "no_capacity", "detail": "No room.", "offered_type": type_b()});
        let mut answers = parked();
        answers.extend([
            restore(202, "running", &none),
            under_way(),
            restore(200, "failed", &full),
            since("parked", 2),
            since("parked", 2),
            restore(202, "running", &none),
            under_way(),
            restore(200, "done", &none),
        ]);
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
        assert_eq!((ran.result, ran.offered.len()), (Ok(0), 1));
        let mut faster = names("parked", 2);
        faster["type_id"] = "type_b".into();
        assert_eq!(sent(&ran.got), [names("parked", 1), faster]);
        // The ways it doesn't come back: never "stopped", nor started again by itself.
        for (state, error, says) in [
            (
                "failed",
                json!({"code": "restore_failed", "detail": "Parked again."}),
                "Parked again",
            ),
            ("failed", json!({"code": "deadline_passed", "detail": "Cut short."}), "Cut short"),
            ("failed", json!({"code": "restored", "detail": "Odd."}), "Odd; whether your box came"),
            ("cancelled", json!(null), "the start was cancelled"),
        ] {
            let mut answers = parked();
            answers.extend([
                restore(202, "running", &none),
                under_way(),
                restore(200, state, &error),
            ]);
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, exit::FAILED);
            assert!(e.message.contains(says) && !e.message.contains("stopped"), "{}", e.message);
        }
    }

    #[test]
    fn never_undoes_a_park_that_came_while_it_ran() {
        let dir = logged_in("up-parking");
        let none = json!(null);
        // Being parked: no start is sent, as the park could end before it got there.
        let ran = run(vec![boxes("parking")], &dir, only_start(None), operation::LIMIT, false);
        let e = ran.result.as_ref().unwrap_err();
        assert_eq!((e.code, requests(&ran)), (exit::BOX_STOPPED, vec![LIST]));
        // Since the list: the service's words, and no second try.
        let detail = "Your box is being parked.";
        let body = |code: &str| {
            json!({"code": code, "detail": detail, "operation_id": "op_a1"}).to_string()
        };
        let answers = vec![boxes("stopped"), Answer::new(409, body("box_parking"))];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result, Err(Failure::new(exit::BOX_STOPPED, detail)));
        // Busy with a park, which isn't waited out as a stop is.
        let answers = vec![
            boxes("stopped"),
            Answer::new(409, body("box_busy")),
            op(200, "park", "running", &none),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!((ran.result.unwrap_err().code, ran.got.len()), (exit::BOX_STOPPED, 3));
        // Parked while a stop was waited out, while that park was read, and while a question
        // stood, even for a box that was parked before and has been back since.
        let mut stopping = json!({"boxes": [{"id": "box_a1", "state": "stopping"}]});
        stopping["boxes"][0]["operation_id"] = "op_a1".into();
        let full = json!({"code": "no_capacity", "detail": "No room.", "offered_type": type_b()});
        for mut answers in [
            vec![
                Answer::new(200, stopping.to_string()),
                op(200, "stop", "running", &none),
                op(200, "stop", "done", &none),
            ],
            vec![
                boxes("stopped"),
                Answer::new(409, body("box_busy")),
                op(200, "park", "done", &none),
            ],
            vec![
                boxes("stopped"),
                op(202, "start", "running", &none),
                hourly(),
                under_way(),
                no_room(&type_b()),
                boxes("stopped"),
            ],
            vec![
                since("parked", 1),
                account(&json!([])),
                restore(202, "running", &none),
                under_way(),
                restore(200, "failed", &full),
                since("parked", 2),
            ],
        ] {
            answers.push(since("parked", 9));
            let calls = answers.len();
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
            let e = ran.result.unwrap_err();
            assert_eq!((e.code, ran.got.len()), (exit::BOX_STOPPED, calls), "{}", e.message);
            assert!(e.message.contains("was parked while taskman waited"), "{}", e.message);
        }
        // Made and parked elsewhere while the question about a first box stood.
        let answers = vec![no_box(), account(&json!([type_a()])), since("parked", 9)];
        let (r, got, questions) = asked(&dir, answers, None, Some(true));
        assert_eq!((r.unwrap_err().code, got.len()), (exit::BOX_STOPPED, 3));
        assert_eq!(questions.len(), 1);
    }

    #[test]
    fn waits_for_what_is_left_of_the_time_a_parked_box_takes() {
        let dir = logged_in("up-restore-time");
        let none = json!(null);
        // One begun at 09:30, joined at `at` by the service's clock.
        let waited = |at: &str, restore_limit: u64, answers: Vec<Answer>| {
            let first = restore(202, "running", &none).header("Date", at);
            let mut all = vec![since("starting", 1), first, hourly(), under_way()];
            all.extend(answers);
            let server = replay::serve_answers(all);
            let limits = Limits {
                start: Duration::from_secs(4),
                restore: Duration::from_secs(restore_limit),
                ..LIMITS
            };
            let began = Instant::now();
            let client = Client::without_waits(&server.url);
            let (offer, ask) = (&mut |_: &BoxType, _: &str| false, &mut never);
            let r = up(&client, &dir, only_start(None), limits, &mut |_| {}, offer, ask);
            (r, began.elapsed(), server.requests())
        };
        let hang = || Answer::new(replay::HANG, "");
        // Past a start's own limit, and no further than its own.
        let (r, took, _) = waited("Sun, 06 Dec 2026 09:30:00 GMT", 8, vec![hang()]);
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("still being brought back from its copy"), "{}", e.message);
        assert!(took >= Duration::from_secs(6) && took < Duration::from_secs(20), "{took:?}");
        // Begun long ago, or not yet by a clock that's wrong: it still waits a while.
        for at in ["Mon, 07 Dec 2026 09:30:00 GMT", "Sat, 05 Dec 2026 09:30:00 GMT"] {
            let done = vec![restore(200, "done", &none)];
            assert_eq!(waited(at, 960, done).0, Ok(0), "{at}");
        }
        // With a step failed, what's left is the service's clean-up.
        let mut op = op_body("start", "running", &none);
        op["restores_copy_id"] = COPY.into();
        op["steps"][0]["status"] = "failed".into();
        let failing = Answer::new(200, op.to_string());
        let (r, ..) = waited("Sun, 06 Dec 2026 09:30:00 GMT", 8, vec![failing, hang()]);
        let e = r.unwrap_err();
        assert!(e.message.contains("a step of bringing your box back failed"), "{}", e.message);
    }

    #[test]
    fn says_what_a_parked_box_costs_once_its_back() {
        let b: RemoteBox = serde_json::from_value(
            json!({"id": "box_a1", "state": "parked", "type": {"id": "type_a"}}),
        )
        .unwrap();
        let said = |types: serde_json::Value| {
            let types: crate::remote::api::Account =
                serde_json::from_value(json!({ "box_types": types })).unwrap();
            brings_back(&b, Ok(&types))
        };
        let start = "This brings your parked box back from its copy. ";
        let mut own = type_a();
        // Another type's price isn't its own.
        let mut other = type_b();
        other["storage_rate"] = json!({"per_month": "9", "currency": "XXX"});
        assert_eq!(
            said(json!([other, own])),
            format!("{start}The service gave no price for its drives.")
        );
        own["storage_rate"] = json!({"per_month": "1.5", "currency": "XXX"});
        assert_eq!(
            said(json!([other, own])),
            format!("{start}Its drives are charged for again: 1.5 XXX a month.")
        );
        let unread = "Its drives are charged for again, at a price taskman couldn't read.";
        own["storage_rate"] = json!("odd");
        assert_eq!(said(json!([other, own])), format!("{start}{unread}"));
        assert_eq!(said(json!([other])), format!("{start}{unread}"));
        let failed = Failure::from("Oops.");
        assert_eq!(brings_back(&b, Err(&failed)), format!("{start}{unread}"));
    }

    /// What `up` did: its result, the requests, and the types it offered (each answered `yes`).
    struct Ran {
        result: Result<i32, Failure>,
        got: Vec<replay::Request>,
        offered: Vec<String>,
    }

    /// A question before a create, where there should be none.
    fn never(question: &str) -> Option<bool> {
        panic!("asked: {question}")
    }

    fn run(answers: Vec<Answer>, dir: &Path, up_: Up, limit: Duration, yes: bool) -> Ran {
        let server = replay::serve_answers(answers);
        let mut offered = Vec::new();
        let offer = &mut |t: &BoxType, _: &str| {
            offered.push(t.id.clone());
            yes
        };
        let limits = Limits { start: limit, ..LIMITS };
        let result = up(
            &Client::without_waits(&server.url),
            dir,
            up_,
            limits,
            &mut |_| {},
            offer,
            &mut never,
        );
        Ran { result, got: server.requests(), offered }
    }

    fn only_start(type_id: Option<&str>) -> Up {
        Up { type_id: type_id.map(String::from), attach: false, create: true }
    }

    #[test]
    fn creates_the_first_box_under_a_key_of_its_own_then_attaches() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("up-create");
        // The new box's ssh, waited for before attaching.
        let sshd = ssh::sshd("SSH-2.0-OpenSSH_9.6\r\n");
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            op(202, "create", "running", &json!(null)),
            op(200, "create", "done", &json!(null)),
            boxes("running"),
            certificate(sshd),
        ];
        let up_ = Up { type_id: None, attach: true, create: true };
        let ran = run(answers, &dir, up_, operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.got[2].line, "POST /v1/boxes HTTP/1.1");
        let key = ran.got[2].header("idempotency-key").unwrap();
        assert_eq!(key.len(), 36, "{key}");
        assert_eq!(ran.got[2].body, r#"{"type_id":"type_a"}"#);
        assert_eq!(ran.got[5].line, "POST /v1/boxes/box_a1/ssh-certificate HTTP/1.1");
        let log = std::fs::read_to_string(bin.join("ssh.log")).unwrap();
        assert!(log.ends_with("taskman-box\nbash -lc 'taskman attach'\n"), "{log}");
        // Each attempt its own key.
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            op(202, "create", "running", &json!(null)),
            op(200, "create", "done", &json!(null)),
        ];
        let again = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_ne!(again.got[2].header("idempotency-key").unwrap(), key);
    }

    /// The account of a service without plans.
    fn hourly() -> Answer {
        account(&json!([type_a()]))
    }

    /// The account, offering box types `types`.
    fn account(types: &serde_json::Value) -> Answer {
        Answer::new(200, json!({"box_types": types}).to_string())
    }

    fn type_a() -> serde_json::Value {
        json!({"id": "type_a", "vcpus": 2, "memory_gib": 4,
            "rate": {"per_hour": "1", "currency": "XXX"}})
    }

    /// `up` without --create, each question answered with `reply`: its result, the requests and
    /// the questions.
    fn asked(
        dir: &Path,
        answers: Vec<Answer>,
        type_id: Option<&str>,
        reply: Option<bool>,
    ) -> (Result<i32, Failure>, Vec<replay::Request>, Vec<String>) {
        let server = replay::serve_answers(answers);
        let mut questions = Vec::new();
        let confirm = &mut |q: &str| {
            questions.push(q.to_string());
            reply
        };
        let client = Client::without_waits(&server.url);
        let up_ = Up { create: false, ..only_start(type_id) };
        let result = up(&client, dir, up_, LIMITS, &mut |_| {}, &mut |_, _| false, confirm);
        (result, server.requests(), questions)
    }

    #[test]
    fn asks_with_the_price_before_it_creates() {
        let dir = logged_in("up-ask");
        // A yes: the list is read again, then the create, asked about once though it's sent twice.
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            no_box(),
            Answer::new(409, r#"{"code": "idempotency_key_in_use", "detail": "Still running."}"#),
            no_box(),
            op(202, "create", "running", &json!(null)),
            op(200, "create", "done", &json!(null)),
        ];
        let (result, got, questions) = asked(&dir, answers, None, Some(true));
        assert_eq!(result.unwrap(), 0);
        assert_eq!(
            questions,
            ["This creates your box: type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs. \
             Create it? [y/N] "]
        );
        let lines: Vec<&str> = got.iter().map(|r| &*r.line).collect();
        assert_eq!(lines[1], "GET /v1/account HTTP/1.1");
        assert_eq!((lines[3], lines[5]), ("POST /v1/boxes HTTP/1.1", "POST /v1/boxes HTTP/1.1"));
        // The type shown is the one sent, each time.
        for post in [3, 5] {
            assert_eq!(got[post].body, r#"{"type_id":"type_a"}"#);
        }
        // A no, and nobody to ask: nothing is sent but the two reads.
        let ask = || vec![no_box(), account(&json!([type_a()]))];
        let (result, got, _) = asked(&dir, ask(), None, Some(false));
        let e = result.unwrap_err();
        assert_eq!((e.code, &*e.message, got.len()), (exit::DECLINED, "nothing was created", 2));
        let (result, got, _) = asked(&dir, ask(), None, None);
        let e = result.unwrap_err();
        assert_eq!((e.code, got.len()), (exit::BOX_STOPPED, 2));
        assert!(
            e.message.ends_with(
                "at 1 XXX an hour while it runs. Add --create to create it \
                 without being asked"
            ),
            "{}",
            e.message
        );
        // The account can't be read: no price, so no question and no box.
        let answers = vec![no_box(), Answer::new(400, r#"{"code": "odd", "detail": "No."}"#)];
        let (result, got, questions) = asked(&dir, answers, None, Some(true));
        assert!(result.is_err() && got.len() == 2 && questions.is_empty());
    }

    #[test]
    fn on_a_plan_the_question_has_its_hours() {
        let dir = logged_in("up-ask-plan");
        let plan = |included: serde_json::Value, left: serde_json::Value| json!({"plan": {"included_seconds": included}, "hours": {"left_seconds": left}});
        let on = plan(json!(360_000), json!(316_800));
        let mut failed = on.clone();
        failed["payment_needed"] = true.into();
        let needed = json!({"plan": null, "payment_needed": true});
        let mut free = type_a();
        free["rate"]["per_hour"] = "0".into();
        let mut none = free.clone();
        none.as_object_mut().unwrap().remove("rate");
        let a = "box: type_a (2 vCPU, 4 GiB). ";
        let hours = "Your plan: 100 hours a month, 88 left. ";
        let first =
            "You need a plan first: without one, the service refuses, and says what to do. ";
        for (account, types, type_id, says) in [
            (&on, json!([free]), None, format!("{a}{hours}")),
            (&failed, json!([free]), None, format!("{a}{hours}")),
            (&on, json!([none]), None, format!("{a}{hours}")),
            (&on, json!([free]), Some("type_c"), format!("box: type_c. {hours}")),
            (&on, json!([]), None, format!("box; the service didn't give its type. {hours}")),
            (&on, json!([7]), None, format!("box; taskman couldn't read its type. {hours}")),
            (
                &plan(json!(null), json!(null)),
                json!([free]),
                None,
                format!("{a}Your plan: no limit on its hours. "),
            ),
            (
                &json!({"plan": "odd"}),
                json!([free]),
                None,
                format!("{a}Your plan: its hours couldn't be read. "),
            ),
            (&needed, json!([free]), None, format!("{a}{first}")),
            (&needed, json!([none]), None, format!("{a}{first}")),
            (&needed, json!([]), None, format!("box; the service didn't give its type. {first}")),
        ] {
            let mut account = account.clone();
            account["box_types"] = types;
            let answers = vec![no_box(), Answer::new(200, account.to_string())];
            let (result, _, questions) = asked(&dir, answers, type_id, Some(false));
            assert_eq!(result.unwrap_err().code, exit::DECLINED);
            assert_eq!(questions, [format!("This creates your {says}Create it? [y/N] ")]);
        }
    }

    #[test]
    fn brings_a_parked_box_back_on_a_plan() {
        let b: RemoteBox = serde_json::from_value(
            json!({"id": "box_a1", "state": "parked", "type": {"id": "type_a"}}),
        )
        .unwrap();
        let said = |mut account: serde_json::Value, types: serde_json::Value| {
            account["box_types"] = types;
            brings_back(&b, Ok(&serde_json::from_value(account).unwrap()))
        };
        let start = "This brings your parked box back from its copy.";
        let on = json!({"plan": {"included_seconds": 3600}});
        for types in [json!([type_a()]), json!([]), json!("odd")] {
            assert_eq!(said(on.clone(), types), start);
        }
        let needed = json!({"plan": null, "payment_needed": true});
        let says = said(needed, json!([type_a()]));
        assert!(says.starts_with(&format!("{start} You need a plan first")), "{says}");
    }

    #[test]
    fn only_a_create_is_asked_about() {
        let dir = logged_in("up-ask-start");
        for state in ["stopped", "creating"] {
            let kind = if state == "creating" { "create" } else { "start" };
            let answers = vec![
                boxes(state),
                op(202, kind, "running", &json!(null)),
                hourly(),
                under_way(),
                op(200, kind, "done", &json!(null)),
            ];
            let (result, _, questions) = asked(&dir, answers, None, None);
            assert_eq!((result.unwrap(), questions.len()), (0, 0), "{state}");
        }
        // One that turned up while the question stood is started.
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ];
        let (result, got, questions) = asked(&dir, answers, None, Some(true));
        assert_eq!((result.unwrap(), questions.len()), (0, 1));
        assert_eq!(got[3].line, "POST /v1/boxes/box_a1/start HTTP/1.1");
    }

    #[test]
    fn the_question_names_the_type_that_would_be_created() {
        let dir = logged_in("up-ask-types");
        let mut free = type_a();
        free.as_object_mut().unwrap().remove("rate");
        let mut stored = type_a();
        stored["storage_rate"] = json!({"per_month": "3", "currency": "XXX"});
        let stored_a = "box: type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs, plus 3 XXX a \
                        month for its drives, running or stopped. ";
        let both = json!([type_a(), type_b()]);
        let a = "box: type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs. ";
        let b = "box: type_b (4 vCPU, 8 GiB), at 2 XXX an hour while it runs. ";
        let free_a = "box: type_a (2 vCPU, 4 GiB), for which the service gave no price; its \
                      running time is charged. ";
        let none = "box; the service didn't give its type or price: its running time is \
                    charged. ";
        let unread = "box; taskman couldn't read its type or price: its running time is \
                    charged. ";
        for (types, type_id, says, sent) in [
            // Without --type, the first.
            (&both, None, a, Some("type_a")),
            (&both, Some("type_b"), b, Some("type_b")),
            (
                &both,
                Some("type_c"),
                "box: type_c, for which the service gave no price; its running time is \
                    charged. ",
                Some("type_c"),
            ),
            (&json!([free]), None, free_a, Some("type_a")),
            (&json!([stored]), None, stored_a, Some("type_a")),
            (&json!(null), None, none, None),
            (&json!([]), None, none, None),
            // A first one that can't be read, or whose id can't be sent: never the next instead,
            // which --type can still name.
            (&json!([7, type_b()]), None, unread, None),
            (&json!([{"id": "a\u{1b}[2J\nb"}, type_b()]), None, unread, None),
            (&json!([7, type_b()]), Some("type_b"), b, Some("type_b")),
        ] {
            let answers = vec![
                no_box(),
                account(types),
                no_box(),
                op(202, "create", "running", &json!(null)),
                op(200, "create", "done", &json!(null)),
            ];
            let (result, got, questions) = asked(&dir, answers, type_id, Some(true));
            assert_eq!(result.unwrap(), 0);
            assert_eq!(questions, [format!("This creates your {says}Create it? [y/N] ")]);
            let body = sent.map_or("{}".into(), |id| format!(r#"{{"type_id":"{id}"}}"#));
            assert_eq!(got[3].body, body, "{says}");
        }
        // One made meanwhile is started on its own type, not the one the create would have had.
        let answers = vec![
            no_box(),
            account(&both),
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ];
        let (_, got, _) = asked(&dir, answers, None, Some(true));
        assert!(!got[3].body.contains("type_id"));
    }

    #[test]
    fn starts_a_box_made_meanwhile_or_stopped() {
        let dir = logged_in("up-start");
        let exists = r#"{"code": "box_exists", "detail": "There's a box already."}"#;
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            Answer::new(409, exists),
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.got[4].line, "POST /v1/boxes/box_a1/start HTTP/1.1");
        assert!(!ran.got[4].body.contains("type_id"));
        assert_eq!(ran.got.len(), 7);
        // Running already: the start moves its deadline, and that's all.
        let running = json!({"id": "box_a1", "state": "running", "timer_failed": true});
        let answers = vec![boxes("running"), Answer::new(200, running.to_string())];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!((ran.result.unwrap(), ran.got.len()), (0, 2));
    }

    #[test]
    fn waits_out_a_stop_then_starts() {
        let dir = logged_in("up-stopping");
        let stopping = json!({"boxes": [{"id": "box_a1", "state": "stopping",
            "operation_id": "op_a1"}]});
        let answers = vec![
            Answer::new(200, stopping.to_string()),
            op(200, "stop", "running", &json!(null)),
            op(200, "stop", "done", &json!(null)),
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            hourly(),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.got[1].line, "GET /v1/operations/op_a1 HTTP/1.1");
        assert_eq!(ran.got[4].line, "POST /v1/boxes/box_a1/start HTTP/1.1");
    }

    #[test]
    fn offers_the_faster_type_for_this_start_only() {
        let dir = logged_in("up-no-room");
        let failed_start = || {
            vec![
                since("stopped", 1),
                op(202, "start", "running", &json!(null)),
                hourly(),
                under_way(),
                no_room(&type_b()),
                since("stopped", 2),
            ]
        };
        // Taken: started again on it.
        let mut answers = failed_start();
        // Read before the question: a stop since then is for the service to refuse.
        answers.extend([
            since("stopped", 9),
            op(202, "start", "running", &json!(null)),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ]);
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.offered, ["type_b"]);
        let mut faster = names("stopped", 2);
        faster["type_id"] = "type_b".into();
        assert_eq!(sent(&ran.got), [names("stopped", 1), faster]);
        // Not taken: the way to take it later.
        let ran = run(failed_start(), &dir, only_start(None), operation::LIMIT, false);
        let e = ran.result.unwrap_err();
        assert_eq!(e.code, exit::NO_CAPACITY);
        let hint =
            "(`taskman remote up --type type_b` starts it on the faster type, at 2 XXX an hour)";
        assert!(e.message.ends_with(hint), "{}", e.message);
        // Nor asked about when the box can't be read, or is gone, after the failure.
        for unread in [Answer::new(400, "{}"), no_box()] {
            let mut answers = failed_start();
            *answers.last_mut().unwrap() = unread;
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
            let e = ran.result.unwrap_err();
            assert_eq!((e.code, ran.offered.len()), (exit::NO_CAPACITY, 0));
            assert!(e.message.ends_with(hint), "{}", e.message);
        }
        // Asked for already, or none offered: no question.
        for (type_id, offered) in [(Some("type_b"), type_b()), (None, json!(null))] {
            let answers = vec![
                boxes("stopped"),
                op(202, "start", "running", &json!(null)),
                hourly(),
                under_way(),
                no_room(&offered),
            ];
            let ran = run(answers, &dir, only_start(type_id), operation::LIMIT, true);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, exit::NO_CAPACITY, "{}", e.message);
            assert!(e.message.contains("No room just now."), "{}", e.message);
            assert!(!e.message.contains("--type"), "{}", e.message);
            assert!(ran.offered.is_empty());
        }
        // An offered id that can't go in a request isn't offered.
        let mut odd = type_b();
        odd["id"] = "../x".into();
        let answers = vec![
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            hourly(),
            under_way(),
            no_room(&odd),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
        assert_eq!(ran.result.unwrap_err().code, exit::NO_CAPACITY);
        assert!(ran.offered.is_empty());
    }

    #[test]
    fn never_offers_a_type_twice() {
        let dir = logged_in("up-no-room-twice");
        // Each start offers the other type: both asked once, then the service's own reason.
        let mut answers = Vec::new();
        for offered in ["type_b", "type_c", "type_b"] {
            answers.extend([
                boxes("stopped"),
                op(202, "start", "running", &json!(null)),
                under_way(),
                no_room(&faster(offered)),
                boxes("stopped"),
            ]);
        }
        // How the account pays, read at the first start only.
        answers.insert(2, hourly());
        // The last is no question, so the box isn't read for one.
        answers.pop();
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
        assert_eq!(ran.offered, ["type_b", "type_c"]);
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (exit::NO_CAPACITY, "No room just now."));
    }

    #[test]
    fn waits_on_what_the_service_says_is_under_way() {
        let dir = logged_in("up-busy");
        // Its own create's first try, still being made: the list then shows the box.
        let in_use = r#"{"code": "idempotency_key_in_use", "detail": "Still running."}"#;
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            Answer::new(409, in_use),
            boxes("creating"),
            op(202, "create", "running", &json!(null)),
            under_way(),
            op(200, "create", "done", &json!(null)),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.got[4].line, "POST /v1/boxes/box_a1/start HTTP/1.1");
        // No box listed yet: the create goes again under the same key. Once cancelled, with no box
        // left, it isn't followed by another.
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            Answer::new(409, in_use),
            no_box(),
            op(202, "create", "running", &json!(null)),
            op(200, "create", "cancelled", &json!(null)),
            no_box(),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, ran.got.len()), (exit::FAILED, 7));
        assert!(e.message.contains("its create was cancelled. `taskman remote up` again"), "{e:?}");
        let key = |i: usize| ran.got[i].header("idempotency-key").unwrap().to_string();
        assert_eq!(key(2), key(4));
        // Stopping since the list: the stop the service names is waited on, then the start.
        let busy = r#"{"code": "box_busy", "detail": "Stopping.", "operation_id": "op_a1"}"#;
        let answers = vec![
            boxes("running"),
            Answer::new(409, busy),
            op(200, "stop", "running", &json!(null)),
            op(200, "stop", "done", &json!(null)),
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            hourly(),
            under_way(),
            op(200, "start", "done", &json!(null)),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.got[2].line, "GET /v1/operations/op_a1 HTTP/1.1");
        assert_eq!(ran.got[5].line, "POST /v1/boxes/box_a1/start HTTP/1.1");
    }

    #[test]
    fn every_try_names_the_box_as_first_read() {
        let dir = logged_in("up-expected");
        let null = json!(null);
        let problem = |code: &str, detail: &str, op: Option<&str>| {
            let body = json!({"code": code, "detail": detail, "operation_id": op});
            Answer::new(409, body.to_string())
        };
        let start = || op(202, "start", "running", &null);
        let done = || vec![start(), hourly(), under_way(), op(200, "start", "done", &null)];
        let mut queued = seen("starting", 1);
        queued["queued_operation_id"] = "op_b2".into();
        let queued = || Answer::new(200, json!({ "boxes": [queued.clone()] }).to_string());
        let stop = || op(200, "stop", "done", &null);
        for (mut answers, first, tries) in [
            // Sent again after a lost answer, and a busy one.
            (
                vec![since("stopped", 1), Answer::new(replay::DROP, ""), Answer::new(503, "{}")],
                names("stopped", 1),
                3,
            ),
            // After the box was read again.
            (
                vec![since("running", 1), Answer::new(404, "{}"), since("starting", 2)],
                names("running", 1),
                2,
            ),
            // After a stop, there at the first look or begun since.
            (vec![since("stopping", 1), stop(), since("stopped", 2)], names("stopping", 1), 1),
            (
                vec![
                    since("running", 1),
                    problem("box_busy", "Stopping.", Some("op_a1")),
                    stop(),
                    since("stopped", 2),
                ],
                names("running", 1),
                2,
            ),
            // After a stop cancelled the start, or the operation named was that stop.
            (
                vec![
                    since("stopped", 1),
                    start(),
                    hourly(),
                    under_way(),
                    op(200, "start", "cancelled", &null),
                    since("stopped", 3),
                ],
                names("stopped", 1),
                2,
            ),
            (
                vec![since("starting", 1), op(202, "stop", "running", &null), since("stopped", 3)],
                names("starting", 1),
                2,
            ),
        ] {
            // How the account pays is read once.
            let read = answers.len() == 6;
            answers.extend(done());
            if read {
                answers.remove(7);
            }
            let calls = answers.len();
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
            assert_eq!((&ran.result, ran.got.len()), (&Ok(0), calls), "{first}");
            assert_eq!(sent(&ran.got), vec![first; tries]);
        }
        // A stop queued at the first look is named, and one queued since is only said.
        let ran = run(
            vec![queued(), start(), hourly(), queued(), op(200, "start", "done", &null)],
            &dir,
            only_start(None),
            operation::LIMIT,
            false,
        );
        assert_eq!(ran.result, Ok(0));
        assert_eq!(sent(&ran.got)[0]["expected_queued_operation_id"], "op_b2");
        // Its own create, cancelled by a stop: no time, so the service refuses to start the box.
        let ran = run(
            vec![
                no_box(),
                account(&json!([type_a()])),
                op(202, "create", "running", &null),
                op(200, "create", "cancelled", &null),
                since("stopped", 3),
                problem("state_changed", "Stopped since.", None),
            ],
            &dir,
            only_start(None),
            operation::LIMIT,
            false,
        );
        assert_eq!(ran.result, Err(Failure::new(exit::BOX_STOPPED, "Stopped since.")));
        assert_eq!(sent(&ran.got)[0]["expected_state"], "creating");
        // Refused: the service's words, no second try, and why the start it names failed.
        let lost = || problem("state_changed", "Parked.", Some("op_a1"));
        for (last, says) in [
            (no_room(&type_b()), "Parked. The last start: No room just now."),
            (Answer::new(400, "{}"), "Parked."),
        ] {
            let answers = vec![since("stopped", 1), lost(), last];
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, true);
            assert_eq!(ran.result, Err(Failure::new(exit::BOX_STOPPED, says)));
            assert!(ran.offered.is_empty());
        }
    }

    #[test]
    fn a_create_it_joined_with_no_room_names_the_command_and_asks_nothing() {
        let dir = logged_in("up-joined-no-room");
        let full = json!({"code": "no_capacity", "detail": "No room just now.",
            "offered_type": type_b()});
        let server = replay::serve_answers(vec![
            boxes("creating"),
            op(202, "create", "running", &json!(null)),
            hourly(),
            under_way(),
            op(200, "create", "failed", &full),
        ]);
        let client = Client::without_waits(&server.url);
        let offer = &mut |_: &BoxType, _: &str| panic!("asked");
        let e = up(&client, &dir, only_start(None), LIMITS, &mut |_| {}, offer, &mut never)
            .unwrap_err();
        assert_eq!(e.code, exit::NO_CAPACITY);
        assert!(
            e.message.contains(
                "(`taskman remote up --type type_b --create` creates it on the faster type type_b \
                 (4 vCPU, 8 GiB), at 2 XXX an hour while it runs)"
            ),
            "{}",
            e.message
        );
        assert_eq!(server.requests().len(), 5);
    }

    #[test]
    fn says_what_a_box_that_starts_runs_on() {
        let t: BoxType = serde_json::from_value(type_b()).unwrap();
        let mut unrated = t.clone();
        unrated.rate = None;
        let plan = Terms::Plan { included: Seconds::Of(360_000), left: Seconds::Of(316_800) };
        let hours = "Your plan: 100 hours a month, 88 left.";
        let first = "You need a plan first: without one, the service refuses, and says what to do.";
        let unread = "Your box runs at a price taskman couldn't read.";
        for (terms, rated, other) in [
            (Terms::Hourly, "Your box runs at 2 XXX an hour.", None),
            (Terms::Unread, unread, None),
            (plan, hours, Some(hours)),
            (Terms::PlanNeeded, first, Some(first)),
        ] {
            assert_eq!(runs_on(Some(&t), &terms).as_deref(), Some(rated));
            // With no rate, and on a type other than its own.
            assert_eq!(runs_on(Some(&unrated), &terms).as_deref(), other);
            assert_eq!(runs_on(None, &terms).as_deref(), other);
        }
    }

    #[test]
    fn asks_with_the_type_and_its_rate() {
        let t: BoxType = serde_json::from_value(type_b()).unwrap();
        let q = offer_question(&t, true, &Terms::Hourly);
        assert!(
            q.contains("type_b (4 vCPU, 8 GiB), at 2 XXX an hour while it runs. Create"),
            "{q}"
        );
        assert!(q.ends_with("[y/N] "), "{q}");
        let q = offer_question(&t, false, &Terms::Hourly);
        assert!(q.contains("type_b (4 vCPU, 8 GiB), at 2 XXX an hour"), "{q}");
        assert!(q.ends_with("[y/N] "), "{q}");
        // On a plan, with one needed, and with the account unread.
        let on = Terms::Plan { included: Seconds::Of(360_000), left: Seconds::Of(316_800) };
        for (creating, terms, says) in [
            (true, on, "type_b (4 vCPU, 8 GiB). Create your"),
            (false, on, "type_b (4 vCPU, 8 GiB) may have room"),
            (true, Terms::PlanNeeded, "type_b (4 vCPU, 8 GiB). Create your"),
            (false, Terms::Unread, "8 GiB), at a price taskman couldn't read may have room"),
        ] {
            let q = offer_question(&t, creating, &terms);
            assert!(q.contains(says) && !q.contains("an hour"), "{q}");
        }
        // A rate with no currency has no gap for one.
        let mut t = t;
        t.rate.as_mut().unwrap().currency = String::new();
        assert_eq!(status::rate(&t).unwrap(), "2 an hour");
    }

    #[test]
    fn says_what_stands_in_the_way() {
        let dir = logged_in("up-refused");
        let payment = r#"{"code": "payment_needed", "detail": "A payment is needed."}"#;
        let ran = run(
            vec![no_box(), account(&json!([type_a()])), Answer::new(403, payment)],
            &dir,
            only_start(None),
            operation::LIMIT,
            false,
        );
        assert_eq!(ran.result.unwrap_err().code, exit::CAP_REACHED);
        let cap = r#"{"code": "cap_reached", "detail": "This month's cap is reached."}"#;
        let ran = run(
            vec![boxes("stopped"), Answer::new(403, cap)],
            &dir,
            only_start(None),
            operation::LIMIT,
            false,
        );
        assert_eq!(ran.result.unwrap_err().code, exit::CAP_REACHED);
        let ran = run(vec![boxes("deleting")], &dir, only_start(None), operation::LIMIT, false);
        assert!(ran.result.unwrap_err().message.contains("being deleted"));
        // Deleted between the list and the start: a new one is for the user to ask for.
        let gone = r#"{"code": "not_found", "detail": "No such box."}"#;
        let answers = vec![boxes("stopped"), Answer::new(404, gone), no_box()];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        let e = ran.result.unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.contains("`taskman remote up` again creates a new one"), "{}", e.message);
        assert_eq!(ran.got.len(), 3);
        // A start that failed otherwise says the service's reason.
        let error = json!({"code": "host_keys_missing", "detail": "No host keys showed.",
            "offered_type": null});
        let answers = vec![
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            hourly(),
            under_way(),
            op(200, "start", "failed", &error),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (exit::FAILED, "No host keys showed."));
    }

    #[test]
    fn stops_waiting_but_the_start_goes_on() {
        let dir = logged_in("up-slow");
        let answers = vec![
            boxes("stopped"),
            op(202, "start", "running", &json!(null)),
            hourly(),
            under_way(),
            Answer::new(replay::HANG, ""),
        ];
        let ran = run(answers, &dir, only_start(None), Duration::from_secs(4), false);
        let e = ran.result.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("run `taskman remote up` again"), "{}", e.message);
    }

    #[test]
    fn a_create_is_waited_on_past_a_starts_limit_joined_or_its_own() {
        let dir = logged_in("up-slow-create");
        let create = |status, state| op(status, "create", state, &json!(null));
        // The start's time runs out during the read, which the create's doesn't.
        let slow = || create(200, "done").after(Duration::from_secs(4));
        for (answers, calls) in [
            (vec![no_box(), account(&json!([type_a()])), create(202, "running"), slow()], 4),
            (vec![boxes("creating"), create(202, "running"), hourly(), under_way(), slow()], 5),
        ] {
            let ran = run(answers, &dir, only_start(None), Duration::from_secs(3), false);
            assert_eq!(ran.result.unwrap(), 0);
            assert_eq!(ran.got.len(), calls);
        }
        // One cancelled after that: what the box needs then has the whole time.
        let cancelled = create(200, "cancelled").after(Duration::from_secs(4));
        let answers = vec![
            boxes("creating"),
            create(202, "running"),
            hourly(),
            under_way(),
            cancelled,
            boxes("stopped"),
            op(202, "start", "done", &json!(null)),
            boxes("running"),
        ];
        let ran = run(answers, &dir, only_start(None), Duration::from_secs(3), false);
        assert_eq!(ran.result.unwrap(), 0);
    }

    #[test]
    fn a_create_on_the_faster_type_has_a_creates_whole_time() {
        let dir = logged_in("up-create-faster");
        let create = |status, state, error| op(status, "create", state, &error);
        let full = json!({"code": "no_capacity", "detail": "No room just now.",
            "offered_type": type_b()});
        // Together past a create's time here, each within it.
        let held = Duration::from_secs(3);
        let server = replay::serve_answers(vec![
            no_box(),
            account(&json!([type_a()])),
            create(202, "running", json!(null)),
            create(200, "failed", full).after(held),
            no_box(),
            create(202, "running", json!(null)),
            create(200, "done", json!(null)).after(held),
        ]);
        let limits = Limits { create: Duration::from_secs(5), ..LIMITS };
        let client = Client::without_waits(&server.url);
        let r =
            up(&client, &dir, only_start(None), limits, &mut |_| {}, &mut |_, _| true, &mut never);
        assert_eq!(r.unwrap(), 0);
        let got = server.requests();
        assert_eq!(got[5].body, r#"{"type_id":"type_b"}"#);
        // Another create, so under a key of its own.
        assert_ne!(got[2].header("idempotency-key"), got[5].header("idempotency-key"));
    }

    #[test]
    fn stops_waiting_on_a_create_without_calling_it_failed() {
        let dir = logged_in("up-create-late");
        let running = op(202, "create", "running", &json!(null));
        let server = replay::serve_answers(vec![
            boxes("creating"),
            running,
            hourly(),
            under_way(),
            Answer::new(replay::HANG, ""),
        ]);
        let limits = Limits { create: Duration::from_secs(1), ..LIMITS };
        let client = Client::without_waits(&server.url);
        let up_ = only_start(None);
        let e =
            up(&client, &dir, up_, limits, &mut |_| {}, &mut |_, _| false, &mut never).unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("your box is still being created, and"), "{}", e.message);
        assert!(!e.message.contains("fail"), "{}", e.message);
        // With a step failed, what's under way is the service's clean-up.
        let mut failing = op_body("create", "running", &json!(null));
        failing["steps"][0]["status"] = json!("failed");
        let answers = vec![
            boxes("creating"),
            Answer::new(202, failing.to_string()),
            hourly(),
            under_way(),
            Answer::new(replay::HANG, ""),
        ];
        let client = Client::without_waits(&replay::serve_answers(answers).url);
        let up_ = only_start(None);
        let e =
            up(&client, &dir, up_, limits, &mut |_| {}, &mut |_, _| false, &mut never).unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.starts_with("creating your box failed, and"), "{}", e.message);
    }

    #[test]
    fn a_create_renews_once_a_login_that_wouldnt_last_its_wait() {
        // Enough for a start's wait, not for a create's: renewed as the wait begins, no more.
        let dir = logged_in("up-create-renews");
        Login::new(&dir, Kept::File).runs_out_in(300);
        let renewed = json!({"access_token": "secret_b", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_s"});
        let create = |status, state| op(status, "create", state, &json!(null));
        let answers = vec![
            no_box(),
            account(&json!([type_a()])),
            create(202, "running"),
            Answer::new(200, renewed.to_string()),
            create(200, "running"),
            create(200, "done"),
        ];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!(ran.result.unwrap(), 0);
        let lines: Vec<&str> = ran.got.iter().map(|g| g.line.as_str()).collect();
        assert_eq!(lines[3], "POST /v1/auth/token HTTP/1.1");
        assert_eq!(lines.len(), 6);
        assert_eq!(ran.got[5].header("authorization"), Some("Bearer secret_b"));
    }

    #[test]
    fn a_login_service_thats_failing_doesnt_hold_up_a_create() {
        // The token lasts past a start's wait but not a create's, and can't be renewed just now:
        // the reads go with it, and the renewal isn't asked for again before each.
        let dir = logged_in("up-create-cant-renew");
        Login::new(&dir, Kept::File).runs_out_in(300);
        let create = |status, state| op(status, "create", state, &json!(null));
        for busy in [
            vec![Answer::new(429, "{}").header("Retry-After", "60")],
            vec![Answer::new(500, "{}"), Answer::new(500, "{}")],
        ] {
            let tries = busy.len();
            let mut answers = vec![no_box(), account(&json!([type_a()])), create(202, "running")];
            answers.extend(busy);
            answers.extend([create(200, "running"), create(200, "done")]);
            let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
            assert_eq!(ran.result.unwrap(), 0);
            let renewals = ran.got.iter().filter(|g| g.line.starts_with("POST /v1/auth/token "));
            assert_eq!(renewals.count(), tries);
            let last = ran.got.last().unwrap();
            assert_eq!(last.header("authorization"), Some("Bearer secret_a"));
        }
    }

    #[test]
    fn a_slow_call_before_the_wait_counts_against_the_limit() {
        let dir = logged_in("up-slow-post");
        // The start's POST never answers: up stops waiting at the limit, not a request later.
        for answers in [
            vec![boxes("stopped"), Answer::new(replay::HANG, "")],
            vec![Answer::new(replay::HANG, "")],
        ] {
            let started = Instant::now();
            let ran = run(answers, &dir, only_start(None), Duration::from_secs(2), false);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, exit::TIMED_OUT, "{}", e.message);
            assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        }
    }

    #[test]
    fn starts_nothing_it_couldnt_attach_to() {
        let dir = logged_in("up-no-key");
        std::fs::remove_file(dir.join("id_ed25519")).unwrap();
        let up_ = Up { type_id: None, attach: true, create: true };
        let ran = run(vec![boxes("stopped")], &dir, up_, operation::LIMIT, false);
        assert!(ran.result.unwrap_err().message.contains("ssh key is gone"));
        assert!(ran.got.is_empty());
        // A folder ssh would read otherwise than written in its config. (No ssh at all is
        // `ssh::installed`'s, tested there: the tests running meanwhile share one stub.)
        let dir = logged_in("up-$HOME-path");
        let up_ = Up { type_id: None, attach: true, create: true };
        let ran = run(vec![boxes("stopped")], &dir, up_, operation::LIMIT, false);
        let e = ran.result.unwrap_err();
        assert!(e.message.contains("can't be written in an ssh config"), "{}", e.message);
        assert!(ran.got.is_empty());
        // Without attaching, it doesn't matter.
        let running = json!({"id": "box_a1", "state": "running", "timer_failed": false});
        let answers = vec![boxes("running"), Answer::new(200, running.to_string())];
        let ran = run(answers, &dir, only_start(None), operation::LIMIT, false);
        assert_eq!((ran.result.unwrap(), ran.got.len()), (0, 2));
    }
}
