//! `taskman remote status`, and `taskman remote` alone. Both read the box, the account, this
//! month's usage and the logins, and `status` how far a park is; `status` prints them, and the bare
//! command says where that leaves you and what to run next. The times are this PC's, and every word
//! the service chose is printed on one line (`untrusted::line`), or in `--json` cleaned as
//! `untrusted::json` does.

use super::Failure;
use super::api::{
    Account, BoxList, BoxType, Device, DeviceList, Operation, ParkedCopy, Plan, RemoteBox, Seconds,
    StorageRate, Usage, usable_id,
};
use super::auth::{self, Login, Session};
use super::client::{self, Client, Request};
use super::operation;
use crate::spend::{self, Date};
use crate::{cli, untrusted, util};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::path::Path;
use std::time::Instant;

/// What the service says of this account: each part as read, or why it couldn't be.
pub struct Standing {
    /// The account's box; there's one at most.
    pub remote_box: Option<RemoteBox>,
    pub account: Result<Account, Failure>,
    pub usage: Result<Usage, Failure>,
    pub devices: Result<Vec<Device>, Failure>,
    /// The park under way, for a box being parked, when it was asked for (`parking`).
    pub parking: Option<Result<Operation, Failure>>,
    /// The parts read, as the service sent them, for `--json`: `{account, boxes, devices, usage}`.
    raw: Value,
}

/// The local date, hour and minute at a time (`spend::local_time`); tests pass UTC's.
pub type Clock = fn(i64) -> Option<(Date, u32, u32)>;

/// How recent a login is new.
const NEW_LOGIN_SECONDS: i64 = 7 * 86_400;

/// At this share of the cap, or of a plan's hours, in percent, status warns.
const WARNING: u128 = 80;

/// The width of status's labels.
const LABEL: usize = 11;

/// How the box's running time is paid for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Terms {
    /// By the hour, up to a cap: a service without plans.
    Hourly,
    /// By a plan, with its hours and what's left of them.
    Plan { included: Seconds, left: Seconds },
    /// By a plan there isn't yet.
    PlanNeeded,
    /// Not known, as the account couldn't be read.
    Unread,
}

impl Terms {
    pub(super) fn of(a: &Account) -> Self {
        match a.plan {
            Plan::Of(included) => Self::Plan { included, left: a.hours_left },
            Plan::None if a.payment_needed => Self::PlanNeeded,
            Plan::None | Plan::Unsaid => Self::Hourly,
        }
    }

    /// What to say of a plan beside a box type, as a sentence; none without plans.
    pub(super) fn said(&self) -> Option<String> {
        match self {
            Self::Plan { included, left } => {
                Some(format!("Your plan: {}.", hours(*included, *left)))
            }
            Self::PlanNeeded => Some(
                "You need a plan first: without one, the service refuses, and says what to do."
                    .into(),
            ),
            Self::Hourly | Self::Unread => None,
        }
    }

    /// The rate of `t` to follow its name, as ", at 1 XXX an hour"; empty when there's none to
    /// show.
    pub(super) fn at_rate(&self, t: &BoxType) -> String {
        match (self, rate(t)) {
            (Self::Hourly, Some(rate)) => format!(", at {rate}"),
            (Self::Unread, Some(_)) => ", at a price taskman couldn't read".into(),
            _ => String::new(),
        }
    }

    /// Whether the plan's hours are used up. A plan with none to use, as a parked box's can be,
    /// isn't: what it waits on is for the service to say.
    fn used_up(&self) -> bool {
        matches!(self, Self::Plan { included, left: Seconds::Of(0) }
            if !matches!(included, Seconds::Of(0) | Seconds::NoLimit))
    }

    /// A warning at `WARNING` percent of the plan's hours, and once they're used up.
    fn warning(&self) -> Option<String> {
        if self.used_up() {
            return Some(
                "Your plan's hours for this month are used: the box can't start until they renew."
                    .into(),
            );
        }
        let Self::Plan { included: Seconds::Of(included), left: Seconds::Of(left) } = *self else {
            return None;
        };
        let used = u128::from(included.saturating_sub(left)) * 100;
        let percent = used.checked_div(included.into())?;
        (percent >= WARNING).then(|| {
            format!(
                "{percent}% of your plan's hours for this month are used: once they all are, the \
                 box stops and can't start until they renew."
            )
        })
    }
}

/// A plan's hours as "100 hours a month, 88 left".
fn hours(included: Seconds, left: Seconds) -> String {
    let all = |secs: u64| match (secs / 3600, secs % 3600) {
        (1, 0) => "1 hour a month".into(),
        (h, 0) => format!("{h} hours a month"),
        (0, _) => format!("{} a month", duration(secs)),
        (h, rest) => format!("{h} h {} min a month", rest / 60),
    };
    // Rounded down, so it never claims an hour that isn't there.
    let rest = |secs: u64, unit: &str| match secs {
        0 => "none left".into(),
        1..3600 => format!("{} left", duration(secs)),
        _ => format!("{}{unit} left", secs / 3600),
    };
    match (included, left) {
        (Seconds::NoLimit, _) | (_, Seconds::NoLimit) => "no limit on its hours".into(),
        (Seconds::Of(0), _) => "no hours to run a box".into(),
        (Seconds::Of(n), Seconds::Of(left)) => format!("{}, {}", all(n), rest(left, "")),
        (Seconds::Of(n), Seconds::Unread) => {
            format!("{}; what's left of them couldn't be read", all(n))
        }
        (Seconds::Unread, Seconds::Of(left)) => format!("{} this month", rest(left, " h")),
        (Seconds::Unread, Seconds::Unread) => "its hours couldn't be read".into(),
    }
}

/// What a part that couldn't be read shows; why is on stderr.
const UNREAD: &str = "couldn't be read";

pub(super) fn session<'a>(client: &'a Client, dir: &Path) -> Result<Session<'a>, Failure> {
    let login = Login::to(dir, client.service())?.ok_or_else(auth::not_logged_in)?;
    Ok(Session::new(client, login))
}

/// Reads the box, the account, the month's usage and the logins. The box goes first, and a
/// failure there is the whole command's: it's how a login that has ended, or a service that
/// can't be reached, shows, and the rest needs the box to mean anything. After it, each part
/// that fails is kept as its failure, and the others still show.
pub fn fetch(session: &Session) -> Result<Standing, Failure> {
    let mut raw = Map::new();
    let (boxes, mut list): (Value, BoxList) = get(session, "/v1/boxes")?;
    raw.insert("boxes".into(), boxes.get("boxes").cloned().unwrap_or(Value::Null));
    let account = keep(&mut raw, "account", get(session, "/v1/account"), |v| v);
    let usage = keep(&mut raw, "usage", get(session, "/v1/usage"), |v| v);
    let devices = keep(&mut raw, "devices", get::<DeviceList>(session, "/v1/devices"), |v| {
        v.get("devices").cloned().unwrap_or(Value::Null)
    });
    let remote_box = (!list.boxes.is_empty()).then(|| list.boxes.remove(0));
    Ok(Standing {
        remote_box,
        account,
        usage,
        devices: devices.map(|d| d.devices),
        parking: None,
        raw: Value::Object(raw),
    })
}

/// The park `s`'s box is in, read for how far it is; none for a box that isn't being parked, or
/// whose operation the service didn't name.
fn parking(session: &Session, s: &Standing) -> Option<Result<Operation, Failure>> {
    let b = s.remote_box.as_ref().filter(|b| b.state == "parking")?;
    let by = Instant::now() + client::BRIEF;
    Some(operation::read(session, b.operation_id.as_deref()?, by))
}

/// `read`, its answer put in `raw` as `key` (the part `pick` takes) if it was read.
fn keep<T>(
    raw: &mut Map<String, Value>,
    key: &str,
    read: Result<(Value, T), Failure>,
    pick: fn(Value) -> Value,
) -> Result<T, Failure> {
    read.map(|(v, t)| {
        raw.insert(key.into(), pick(v));
        t
    })
}

/// `path`'s answer, as it came and as `T`.
fn get<T: DeserializeOwned>(session: &Session, path: &str) -> Result<(Value, T), Failure> {
    let by = Some(Instant::now() + client::BRIEF);
    let answer = session.call(&Request { by, ..Request::repeatable("GET", path) })?;
    let read = answer.read()?;
    Ok((serde_json::from_str(&answer.body).unwrap_or(Value::Null), read))
}

/// `taskman remote status`: the standing on stdout, as lines or (`json`) as the service sent it,
/// cleaned. A part that couldn't be read is said on stderr, and its failure is the exit code.
pub fn status(client: &Client, dir: &Path, json: bool) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    let mut standing = fetch(&session)?;
    if json {
        cli::out!("{}", untrusted::json(standing.raw.clone()));
    } else {
        standing.parking = parking(&session, &standing);
        for line in report(&standing, util::now(), spend::local_time) {
            cli::out!("{line}");
        }
    }
    Ok(unread(&standing))
}

/// `taskman remote` alone: where you stand and what to run next.
pub fn summary(client: &Client, dir: &Path) -> Result<i32, Failure> {
    let standing = fetch(&session(client, dir)?)?;
    for line in next(&standing, util::now(), spend::local_time) {
        cli::out!("{line}");
    }
    Ok(unread(&standing))
}

/// That `what` couldn't be read, and why, cleaned a line at a time: what to do should the login
/// have ended comes on a line of its own.
fn couldnt_read(what: &str, failure: &Failure) -> String {
    let said: Vec<String> = failure.message.lines().map(untrusted::line).collect();
    format!("taskman remote: couldn't read {what}: {}", said.join("\n"))
}

/// Says on stderr which parts couldn't be read, and why; the first one's exit code, or 0.
fn unread(s: &Standing) -> i32 {
    let mut code = 0;
    for (what, failure) in failures(s) {
        eprintln!("{}", couldnt_read(what, failure));
        if code == 0 {
            code = failure.code;
        }
    }
    code
}

fn failures(s: &Standing) -> Vec<(&'static str, &Failure)> {
    [
        ("the account", s.account.as_ref().err()),
        ("this month's usage", s.usage.as_ref().err()),
        ("the logins", s.devices.as_ref().err()),
        ("how far the park is", s.parking.as_ref().and_then(|p| p.as_ref().err())),
    ]
    .into_iter()
    .filter_map(|(what, f)| Some((what, f?)))
    .collect()
}

/// What status prints, a line each.
pub fn report(s: &Standing, now: i64, clock: Clock) -> Vec<String> {
    let terms = s.account.as_ref().map_or(Terms::Unread, Terms::of);
    let mut lines = Vec::new();
    let mut line = |label: &str, text: String| lines.push(format!("{label:<LABEL$} {text}"));
    match &s.account {
        Ok(a) => {
            if let Some(gh) = &a.github {
                line("Account", format!("@{}", untrusted::line(&gh.login)));
            }
        }
        Err(_) => line("Account", UNREAD.into()),
    }
    match &s.remote_box {
        None => {
            let new = s.account.as_ref().ok().and_then(|a| new_type(&a.box_types, None));
            let new = new.map(|t| format!(": {}", priced(&t, &terms))).unwrap_or_default();
            line("Box", format!("none yet; `taskman remote up` creates it{new}"));
        }
        Some(b) => {
            let rated =
                b.box_type.as_ref().filter(|t| rate(t).is_some() || t.storage_rate.is_some());
            line(
                "Box",
                match rated {
                    Some(t) => format!("{}, {}", untrusted::line(&b.id), priced(t, &terms)),
                    None => box_name(b),
                },
            );
            let since = b.state_changed_at.as_deref().and_then(util::parse_ts);
            let mut state = state_word(&b.state);
            if let Some(t) = since {
                let took = duration(u64::try_from(now - t).unwrap_or(0));
                state = format!("{state} since {} ({took})", at(t, now, clock));
            }
            line("State", state);
            if let Some(p) = &s.parking {
                line("Parking", p.as_ref().map_or(UNREAD.into(), how_far));
            }
            if b.state == "parked" {
                let copy = b.parked_copy.as_ref();
                line("Copy", copy.map_or(UNREAD.into(), |c| copied(c, &terms, now, clock)));
            }
            if let Some(stop) = &b.last_stop
                && (matches!(b.state.as_str(), "stopped" | "stopping")
                    || b.state == "parked" && stop.reason == "start_failed")
            {
                let when = stop.at.as_deref().and_then(util::parse_ts);
                let when = when.map(|t| format!("{}: ", at(t, now, clock))).unwrap_or_default();
                line("Last stop", format!("{when}{}", reason(&stop.reason, &terms)));
            }
            if runs(&b.state) {
                if let Some(t) = b.deadline_at.as_deref().and_then(util::parse_ts) {
                    let rule = b.deadline_rule.as_ref().map(|r| untrusted::line(&r.summary));
                    let rule = rule.filter(|r| !r.is_empty()).map(|r| format!(" ({r})"));
                    line("Deadline", format!("{}{}", at(t, now, clock), rule.unwrap_or_default()));
                }
                if let Some(rule) = &b.idle_rule {
                    line("Idle stop", untrusted::line(&rule.summary));
                }
            }
        }
    }
    if let Terms::Plan { included, left } = terms {
        line("Plan", hours(included, left));
    } else if terms != Terms::PlanNeeded {
        line("This month", s.usage.as_ref().map_or(UNREAD.into(), month));
    }
    if terms == Terms::PlanNeeded {
        line("Plan", "needed before the next start: `taskman remote up` says what to do".into());
    } else if s.account.as_ref().is_ok_and(|a| a.payment_needed) {
        line("Payment", "needed before the next start: `taskman remote up` says what to do".into());
    }
    line("Logins", s.devices.as_ref().map_or(UNREAD.into(), |d| logins(d, now, clock)));
    if let Some(warning) = limit_warning(s, &terms) {
        lines.push(format!("\n{warning}"));
    }
    lines
}

/// The warning for what limits the month's use: a plan's hours, or the cap.
fn limit_warning(s: &Standing, terms: &Terms) -> Option<String> {
    match terms {
        Terms::Plan { .. } | Terms::PlanNeeded => terms.warning(),
        Terms::Hourly | Terms::Unread => s.usage.as_ref().ok().and_then(cap_warning),
    }
}

/// The command a state leads to: `up` (which the cap, or a plan's used hours, stop), or another.
enum Step {
    Up(&'static str),
    Other(&'static str),
}

/// Where the account stands, and the command to run next.
pub fn next(s: &Standing, now: i64, clock: Clock) -> Vec<String> {
    let terms = s.account.as_ref().map_or(Terms::Unread, Terms::of);
    let on_plan = matches!(terms, Terms::Plan { .. });
    let by_plan = on_plan || terms == Terms::PlanNeeded;
    let pay = s.account.as_ref().is_ok_and(|a| a.payment_needed);
    // What `up` says to do, for a start that's refused until it's done.
    let what_to_do = if terms == Terms::PlanNeeded {
        "`taskman remote up`: you need a plan first, and it says what to do"
    } else {
        "`taskman remote up`, which says what to do about the payment"
    };
    let (stand, step) = match &s.remote_box {
        None if terms == Terms::PlanNeeded || on_plan && pay => {
            ("You have no box yet.".to_string(), Step::Up(what_to_do))
        }
        None if on_plan => (
            "You have no box yet.".to_string(),
            Step::Up("`taskman remote up` asks, then creates it and attaches"),
        ),
        None if pay => (
            "You have no box yet.".to_string(),
            Step::Up(
                "`taskman remote up`, which shows the price, then says what to do about the payment",
            ),
        ),
        None => (
            "You have no box yet.".to_string(),
            Step::Up("`taskman remote up` shows the price, then creates it and attaches"),
        ),
        Some(b) => match b.state.as_str() {
            "running" => {
                let until = b.deadline_at.as_deref().and_then(util::parse_ts);
                let until = until.map(|t| format!(" until {}", at(t, now, clock)));
                (
                    format!("Your box is running{}.", until.unwrap_or_default()),
                    Step::Other("`taskman remote attach`"),
                )
            }
            "stopped" => {
                let why = b.last_stop.as_ref().map(|s| format!(": {}", reason(&s.reason, &terms)));
                let stand = format!("Your box is stopped{}.", why.unwrap_or_default());
                if pay {
                    (stand, Step::Up(what_to_do))
                } else {
                    (stand, Step::Up("`taskman remote up` starts it and attaches"))
                }
            }
            "creating" | "starting" | "replacing" => (
                format!("Your box is {}.", state_word(&b.state)),
                Step::Up("`taskman remote up` waits for it and attaches"),
            ),
            "stopping" => (
                "Your box is stopping.".to_string(),
                Step::Up("`taskman remote up` starts it again once it has stopped"),
            ),
            "parked" => (
                "Your box is parked.".to_string(),
                Step::Up(if pay {
                    what_to_do
                } else {
                    "`taskman remote up` brings it back from its copy and attaches"
                }),
            ),
            "parking" => (
                "Your box is being parked.".to_string(),
                Step::Other("`taskman remote status` says how far it is"),
            ),
            "deleting" => {
                ("Your box is being deleted.".to_string(), Step::Other("`taskman remote status`"))
            }
            _ => (
                format!("Your box is {}.", state_word(&b.state)),
                Step::Other("`taskman remote status`"),
            ),
        },
    };
    let usage = s.usage.as_ref().ok();
    let next = match step {
        // A payment that failed goes first: its plan's hours may not renew without it.
        Step::Up(_) if terms.used_up() && !pay => "wait for your plan's hours to renew",
        // At the cap, `up` would be refused: what helps is the cap. It's raised on the
        // service, as no command here does it.
        Step::Up(_) if !by_plan && usage.is_some_and(cap_reached) => {
            if usage.is_some_and(|u| u.cap_cents == 0) {
                "raise this month's cap on the service"
            } else {
                "raise this month's cap on the service, or wait for the month to end"
            }
        }
        Step::Up(next) | Step::Other(next) => next,
    };
    let mut lines = vec![stand];
    if let Some(warning) = limit_warning(s, &terms) {
        lines.push(warning);
    }
    lines.push(format!("Next: {next}."));
    lines
}

/// Whether a box in `state` is up, or on its way up, and so has a deadline.
fn runs(state: &str) -> bool {
    matches!(state, "creating" | "starting" | "running" | "replacing")
}

/// How far the park `op` is, by its steps, in the service's words.
fn how_far(op: &Operation) -> String {
    if op.ended() {
        return "ended just now: `taskman remote status` again shows how".into();
    }
    match op.steps.iter().position(|s| s.status == "running") {
        Some(i) => {
            let summary = untrusted::line(&op.steps[i].summary);
            format!("{summary} (step {} of {})", i + 1, op.steps.len())
        }
        None => "between two steps".into(),
    }
}

/// A parked box's copy: when it was made, its size and its price, each said to be unknown when the
/// service didn't say; on a plan, or with one needed, nothing is said of a price it doesn't give.
fn copied(c: &ParkedCopy, terms: &Terms, now: i64, clock: Clock) -> String {
    let made = c.created_at.as_deref().and_then(util::parse_ts).map(|t| at(t, now, clock));
    let made = made.filter(|t| !t.is_empty()).map(|t| format!("made {t}"));
    let price = match &c.storage_rate {
        Some(rate) => {
            format!(", {}", monthly(rate).as_deref().unwrap_or("at a price taskman couldn't read"))
        }
        None if matches!(terms, Terms::Plan { .. } | Terms::PlanNeeded) => String::new(),
        None => ", with no price given".into(),
    };
    format!(
        "{}, {}{price}",
        made.unwrap_or_else(|| "made at a time not given".into()),
        c.size_bytes.map_or("of a size not given".into(), gib)
    )
}

/// `bytes` as "12.5 GiB".
fn gib(bytes: u64) -> String {
    let tenths = u128::from(bytes) * 10 / (1 << 30);
    if tenths == 0 {
        "under 0.1 GiB".into()
    } else {
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    }
}

/// A month's price as "3.5 XXX a month"; none when taskman couldn't read it.
pub(super) fn monthly(rate: &StorageRate) -> Option<String> {
    let StorageRate::Month { amount, currency } = rate else { return None };
    Some(format!("{} {} a month", untrusted::line(amount), untrusted::line(currency)))
}

fn box_name(b: &RemoteBox) -> String {
    let id = untrusted::line(&b.id);
    let Some(t) = &b.box_type else { return id };
    format!("{id}, {}", type_name(t))
}

/// A box type as "type_a (2 vCPU, 4 GiB)".
pub(super) fn type_name(t: &BoxType) -> String {
    let mut sizes = Vec::new();
    if let Some(v) = t.vcpus {
        sizes.push(format!("{v} vCPU"));
    }
    if let Some(m) = t.memory_gib {
        sizes.push(format!("{m} GiB"));
    }
    let sizes = if sizes.is_empty() { String::new() } else { format!(" ({})", sizes.join(", ")) };
    format!("{}{sizes}", untrusted::line(&t.id))
}

/// A box type's rate as "0.10 XXX an hour", as the service wrote the amount; none when it didn't
/// say.
pub(super) fn rate(t: &BoxType) -> Option<String> {
    let r = t.rate.as_ref()?;
    let (amount, currency) = (untrusted::line(&r.per_hour), untrusted::line(&r.currency));
    let money = format!("{} {}", amount.trim(), currency.trim());
    (!amount.trim().is_empty()).then(|| format!("{} an hour", money.trim_end()))
}

/// The type a create makes a box of, from the `types` the service offers: the one named
/// `type_id`, else the first. None when it offers none, or the first can't be read or asked for:
/// never the next one, which could cost more.
pub(super) fn new_type(types: &[Option<BoxType>], type_id: Option<&str>) -> Option<BoxType> {
    let Some(id) = type_id else {
        return types.first()?.clone().filter(|t| usable_id(&t.id));
    };
    let named = types.iter().flatten().find(|t| t.id == id).cloned();
    named.or(Some(BoxType {
        id: id.to_string(),
        vcpus: None,
        memory_gib: None,
        rate: None,
        storage_rate: None,
    }))
}

/// What's said to be charged when the price isn't known.
pub(super) const CHARGED: &str = "its running time is charged";

/// A box type with its price: the hour's while it runs, and its drives' when the service sends
/// one, charged as well for as long as the box exists. With none, nothing is said of the drives, as
/// something else the service charges may cover them. The hour's is for an account that pays by
/// the hour (`Terms`).
pub(super) fn priced(t: &BoxType, terms: &Terms) -> String {
    let drives = match t.storage_rate.as_ref().map(monthly) {
        None => String::new(),
        Some(Some(price)) => format!(", plus {price} for its drives, running or stopped"),
        Some(None) => ", plus its drives, whose price taskman couldn't read".into(),
    };
    if *terms != Terms::Hourly {
        return format!("{}{}{drives}", type_name(t), terms.at_rate(t));
    }
    let price = match rate(t) {
        Some(rate) => format!("at {rate} while it runs{drives}"),
        None if drives.is_empty() => {
            format!("for which the service gave no price; {CHARGED}")
        }
        None => format!("for which the service gave no hourly price{drives}"),
    };
    format!("{}, {price}", type_name(t))
}

/// The account, read by `by` at the latest: the types its box can be (`new_type`), and how it pays
/// (`Terms`).
pub(super) fn account(session: &Session, by: Instant) -> Result<Account, Failure> {
    let by = Some(by.min(Instant::now() + client::BRIEF));
    session.call(&Request { by, ..Request::repeatable("GET", "/v1/account") })?.read()
}

/// A box's state in words; one this taskman doesn't know, as the service said it.
pub(super) fn state_word(state: &str) -> String {
    match state {
        "creating" => "being created".into(),
        "replacing" => "being replaced".into(),
        "parking" => "being parked".into(),
        "deleting" => "being deleted".into(),
        other => {
            let said = untrusted::line(other);
            if said.trim().is_empty() {
                "in a state this taskman doesn't know".into()
            } else {
                said
            }
        }
    }
}

/// Why a box stopped, in words; a reason this taskman doesn't know, as the service said it.
fn reason(reason: &str, terms: &Terms) -> String {
    match reason {
        "cap" if matches!(terms, Terms::Plan { .. }) => "your plan's hours were used".into(),
        // Which of the two it was isn't known.
        "cap" if matches!(terms, Terms::PlanNeeded | Terms::Unread) => {
            "this month's limit was reached".into()
        }
        "requested" => "stopped on request".into(),
        "deadline" => "its deadline came".into(),
        "cap" => "this month's cap was reached".into(),
        "data_out" => "this month's data limit was reached".into(),
        "payment" => "a payment is due".into(),
        "abuse" => "stopped by the service for misuse".into(),
        "maintenance" => "stopped for maintenance".into(),
        "box" => "the box stopped itself (idle, or shut down from inside)".into(),
        "start_failed" => "the start failed".into(),
        other => untrusted::line(other),
    }
}

/// The month's use and charge against the cap. What the charge is made of is the service's to say.
fn month(u: &Usage) -> String {
    let currency = untrusted::line(&u.currency);
    let money = |cents: u64| format!("{}.{:02} {currency}", cents / 100, cents % 100);
    let list = u
        .list_charge_cents
        .filter(|&l| l != u.charge_cents)
        .map(|l| format!(" ({} at list prices)", money(l)))
        .unwrap_or_default();
    let month =
        if u.month.is_empty() { String::new() } else { format!("{}: ", untrusted::line(&u.month)) };
    format!(
        "{month}ran {}; charged {} for use this month{list}, of a {} cap",
        duration(u.running_seconds),
        money(u.charge_cents),
        money(u.cap_cents)
    )
}

/// Whether the cap is reached; a cap of 0 always is.
fn cap_reached(u: &Usage) -> bool {
    u.charge_cents >= u.cap_cents
}

/// A warning at `WARNING` percent of the cap, and at the cap.
fn cap_warning(u: &Usage) -> Option<String> {
    if u.cap_cents == 0 {
        return Some("This month's cap is 0: the box can't start until the cap is raised.".into());
    }
    if cap_reached(u) {
        return Some(
            "This month's cap is reached: the box can't start until the cap is raised or the \
             month ends."
                .into(),
        );
    }
    let percent = u128::from(u.charge_cents) * 100 / u128::from(u.cap_cents);
    (percent >= WARNING).then(|| {
        format!(
            "{percent}% of this month's cap is used: at the cap, the box stops and can't start \
             until the cap is raised or the month ends."
        )
    })
}

/// The logins made in the last `NEW_LOGIN_SECONDS` other than this PC's, the newest few by name.
fn logins(devices: &[Device], now: i64, clock: Clock) -> String {
    let mut new: Vec<(&Device, i64)> = devices
        .iter()
        .filter(|d| !d.current)
        .filter_map(|d| Some((d, d.created_at.as_deref().and_then(util::parse_ts)?)))
        .filter(|(_, t)| now - t < NEW_LOGIN_SECONDS)
        .collect();
    if new.is_empty() {
        return "none new in the last 7 days".into();
    }
    new.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    let shown: Vec<String> = new
        .iter()
        .take(3)
        .map(|(d, t)| {
            // Cleaned first: a name made to print as nothing falls back like a missing one.
            let name = [d.name.as_deref().unwrap_or(""), &d.client, &d.id]
                .into_iter()
                .map(untrusted::line)
                .find(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "a login with no name".into());
            let place = d.place.as_deref().map(untrusted::line).filter(|p| !p.trim().is_empty());
            let place = place.map(|p| format!(" from {p}")).unwrap_or_default();
            format!("{name}{place}, {}", at(*t, now, clock))
        })
        .collect();
    let more = new.len().saturating_sub(shown.len());
    let more = if more > 0 { format!("; {more} more") } else { String::new() };
    format!("{} new in the last 7 days: {}{more}", new.len(), shown.join("; "))
}

const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// When and why `b` last stopped, to follow "your box stopped": " at 14:20: its deadline came";
/// each part only when the service said it.
pub(super) fn stopped_why(b: &RemoteBox) -> String {
    let stop = b.last_stop.as_ref();
    let when = stop.and_then(|s| s.at.as_deref()).or(b.state_changed_at.as_deref());
    let when = when.and_then(util::parse_ts).map(local_at).filter(|t| !t.is_empty());
    let why = stop.map(|s| reason(&s.reason, &Terms::Unread)).filter(|r| !r.trim().is_empty());
    format!(
        "{}{}",
        when.map(|t| format!(" at {t}")).unwrap_or_default(),
        why.map(|r| format!(": {r}")).unwrap_or_default()
    )
}

/// `at` for now, on this PC's clock.
pub(super) fn local_at(t: i64) -> String {
    at(t, util::now(), spend::local_time)
}

/// Time `t` as this PC's clock shows it: "14:20" today, "yesterday 14:20", "tomorrow 09:00",
/// "2 Dec 14:20", or "2 Dec 2025 14:20" in another year. Days go by the calendar, so a day of 23
/// or 25 hours, at a change of the clocks, counts as one.
fn at(t: i64, now: i64, clock: Clock) -> String {
    let Some((date, hour, minute)) = clock(t) else { return String::new() };
    let hm = format!("{hour:02}:{minute:02}");
    let today = clock(now).map(|(d, _, _)| d);
    let day = |(y, m, d): Date| util::days_from_civil(y.into(), m.into(), d.into());
    match today.map(|today| (day(date) - day(today), today.0)) {
        Some((0, _)) => hm,
        Some((-1, _)) => format!("yesterday {hm}"),
        Some((1, _)) => format!("tomorrow {hm}"),
        this_year => {
            let month = MONTHS.get(date.1.saturating_sub(1) as usize).unwrap_or(&"");
            let year = if this_year.is_some_and(|(_, y)| y == date.0) {
                String::new()
            } else {
                format!(" {}", date.0)
            };
            format!("{} {month}{year} {hm}", date.2)
        }
    }
}

/// `secs` in words: "45 s", "12 min", "5 h 12 min", "3 days 4 h".
fn duration(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs} s"),
        (0, 0, m) => format!("{m} min"),
        (0, h, 0) => format!("{h} h"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, 0, _) => format!("{d} day{}", if d == 1 { "" } else { "s" }),
        (d, h, _) => format!("{d} day{} {h} h", if d == 1 { "" } else { "s" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::client::Client;
    use crate::replay;

    /// UTC's date and time at `t`, so the tests don't depend on the machine's zone.
    fn utc(t: i64) -> Option<(Date, u32, u32)> {
        let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
        // Howard Hinnant's civil_from_days.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        let date =
            (i32::try_from(year).ok()?, u32::try_from(month).ok()?, u32::try_from(day).ok()?);
        Some((date, u32::try_from(secs / 3600).ok()?, u32::try_from(secs % 3600 / 60).ok()?))
    }

    /// 2026-12-06 15:00 UTC.
    fn now() -> i64 {
        util::parse_ts("2026-12-06T15:00:00Z").unwrap()
    }

    fn standing(remote_box: Value, usage: Value, devices: Value, account: Value) -> Standing {
        Standing {
            remote_box: serde_json::from_value(remote_box).unwrap(),
            account: Ok(serde_json::from_value(account).unwrap()),
            usage: Ok(serde_json::from_value(usage).unwrap()),
            devices: Ok(serde_json::from_value(devices).unwrap()),
            parking: None,
            raw: Value::Null,
        }
    }

    fn paid() -> Value {
        serde_json::json!({"payment_needed": false, "github": {"login": "octo"}})
    }

    fn usage(charge: u64, cap: u64) -> Value {
        serde_json::json!({"month": "2026-12", "running_seconds": 36_000, "currency": "XXX",
            "list_charge_cents": 987, "charge_cents": charge, "cap_cents": cap})
    }

    fn running() -> Value {
        serde_json::json!({"id": "box_a1", "state": "running",
            "state_changed_at": "2026-12-06T12:40:00Z", "deadline_at": "2026-12-07T03:20:00Z",
            "type": {"id": "type_a", "vcpus": 2, "memory_gib": 4},
            "deadline_rule": {"summary": "the deadline rule"},
            "idle_rule": {"summary": "the idle rule"}})
    }

    fn stopped() -> Value {
        serde_json::json!({"id": "box_a1", "state": "stopped",
            "state_changed_at": "2026-12-05T14:20:00Z",
            "last_stop": {"at": "2026-12-05T14:20:00Z", "reason": "box"}})
    }

    fn devices() -> Value {
        serde_json::json!([
            {"id": "dev_a1", "client": "taskman", "name": "this one", "current": true,
             "created_at": "2026-12-06T10:00:00Z"},
            {"id": "dev_a2", "client": "taskman", "name": "desk\npc", "place": "Place A",
             "created_at": "2026-12-02T09:30:00Z"},
            {"id": "dev_a3", "client": "taskman", "created_at": "2026-11-01T09:30:00Z"}
        ])
    }

    #[test]
    fn reports_a_running_box() {
        let s = standing(running(), usage(0, 2000), devices(), paid());
        assert_eq!(
            report(&s, now(), utc).join("\n"),
            "Account     @octo
Box         box_a1, type_a (2 vCPU, 4 GiB)
State       running since 12:40 (2 h 20 min)
Deadline    tomorrow 03:20 (the deadline rule)
Idle stop   the idle rule
This month  2026-12: ran 10 h; charged 0.00 XXX for use this month (9.87 XXX at list prices), of a 20.00 XXX cap
Logins      1 new in the last 7 days: desk pc from Place A, 2 Dec 09:30"
        );
        assert_eq!(
            next(&s, now(), utc),
            ["Your box is running until tomorrow 03:20.", "Next: `taskman remote attach`."]
        );
    }

    #[test]
    fn says_why_a_box_stopped_and_what_to_run() {
        let s = standing(stopped(), usage(1680, 2000), Value::Array(vec![]), paid());
        let lines = report(&s, now(), utc).join("\n");
        assert!(lines.contains("State       stopped since yesterday 14:20 (1 day)"), "{lines}");
        assert!(lines.contains("Last stop   yesterday 14:20: the box stopped itself"), "{lines}");
        assert!(!lines.contains("Deadline"), "{lines}");
        assert!(lines.contains("Logins      none new in the last 7 days"), "{lines}");
        let warning = "\n\n84% of this month's cap is used: at the cap, the box stops and can't \
                       start until the cap is raised or the month ends.";
        assert!(lines.ends_with(warning), "{lines}");
        assert_eq!(
            next(&s, now(), utc).last().unwrap(),
            "Next: `taskman remote up` starts it and attaches."
        );
    }

    #[test]
    fn a_parked_box_shows_its_copy_and_one_being_parked_how_far_it_is() {
        let mut b = stopped();
        b["state"] = "parked".into();
        b["parked_copy"] = serde_json::json!({"id": "copy_a1", "size_bytes": 13_421_772_800_u64,
            "created_at": "2026-12-05T14:21:00Z",
            "storage_rate": {"per_month": "1.5", "currency": "XXX"}});
        let show = |b: &Value| {
            let s = standing(b.clone(), usage(0, 2000), Value::Array(vec![]), paid());
            (report(&s, now(), utc).join("\n"), next(&s, now(), utc))
        };
        let (lines, next_up) = show(&b);
        assert!(lines.contains("State       parked since yesterday 14:20 (1 day)"), "{lines}");
        let copy = "Copy        made yesterday 14:21, 12.5 GiB, 1.5 XXX a month\n";
        assert!(lines.contains(copy), "{lines}");
        assert!(!lines.contains("Last stop"), "{lines}");
        assert_eq!(next_up[0], "Your box is parked.");
        assert!(next_up[1].contains("`taskman remote up` brings it back"), "{next_up:?}");
        // One that couldn't be brought back says so.
        b["last_stop"]["reason"] = "start_failed".into();
        assert!(show(&b).0.contains("Last stop   yesterday 14:20: the start failed"));
        // What the service leaves out is said to be unknown.
        b["parked_copy"] = serde_json::json!({});
        let unknown =
            "Copy        made at a time not given, of a size not given, with no price given";
        assert!(show(&b).0.contains(unknown));
        b["parked_copy"] = Value::Null;
        assert!(show(&b).0.contains("Copy        couldn't be read"));
        // Brought back, the copy stays for a while and isn't shown.
        let mut b = running();
        b["parked_copy"] = serde_json::json!({"size_bytes": 1});
        assert!(!show(&b).0.contains("Copy"));
        // Being parked: an earlier copy isn't this park's.
        b["state"] = "parking".into();
        let mut s = standing(b, usage(0, 2000), Value::Array(vec![]), paid());
        assert_eq!(
            next(&s, now(), utc),
            ["Your box is being parked.", "Next: `taskman remote status` says how far it is."]
        );
        let op = |status: &str, second: &str| {
            let step = |s: &str| serde_json::json!({"summary": "Doing step\nA", "status": s});
            serde_json::from_value(serde_json::json!({"id": "op_a1", "status": status,
                "steps": [step("done"), step(second), step("queued")]}))
            .unwrap()
        };
        for (parking, says) in [
            (Ok(op("running", "running")), "Parking     Doing step A (step 2 of 3)\n"),
            (Ok(op("running", "queued")), "Parking     between two steps\n"),
            (Ok(op("done", "done")), "Parking     ended just now"),
            (Err(Failure::from("Oops.")), "Parking     couldn't be read\n"),
        ] {
            s.parking = Some(parking);
            let lines = report(&s, now(), utc).join("\n");
            assert!(lines.contains("State       being parked since 12:40"), "{lines}");
            assert!(lines.contains(says) && !lines.contains("Copy"), "{lines}");
        }
        assert_eq!(unread(&s), super::super::exit::FAILED);
    }

    #[test]
    fn at_the_cap_the_next_step_is_the_cap_whatever_the_state() {
        let mut stopping = stopped();
        stopping["state"] = "stopping".into();
        let mut starting = stopped();
        starting["state"] = "starting".into();
        let unpaid = serde_json::json!({"payment_needed": true});
        for (b, account) in [
            (stopped(), paid()),
            (stopped(), unpaid.clone()),
            (stopping, paid()),
            (starting, paid()),
            (Value::Null, paid()),
            (Value::Null, unpaid),
        ] {
            let s = standing(b, usage(2000, 2000), Value::Array(vec![]), account);
            let next = next(&s, now(), utc);
            assert!(next[1].starts_with("This month's cap is reached"), "{next:?}");
            assert_eq!(
                next[2],
                "Next: raise this month's cap on the service, or wait for the month to end.",
            );
        }
        // A running box is still there to attach to.
        let s = standing(running(), usage(2000, 2000), Value::Array(vec![]), paid());
        assert_eq!(next(&s, now(), utc).last().unwrap(), "Next: `taskman remote attach`.");
        // A cap of 0 doesn't end with the month.
        let s = standing(stopped(), usage(5, 0), Value::Array(vec![]), paid());
        let next = next(&s, now(), utc);
        assert_eq!(next[1], "This month's cap is 0: the box can't start until the cap is raised.");
        assert_eq!(next[2], "Next: raise this month's cap on the service.");
    }

    #[test]
    fn shows_the_price_of_the_box_or_of_the_one_there_would_be() {
        let rate = |amount| serde_json::json!({"per_hour": amount, "currency": "XXX"});
        let type_a = serde_json::json!({"id": "type_a", "vcpus": 2, "memory_gib": 4,
            "rate": rate("1")});
        let account = |types: Value| serde_json::json!({ "box_types": types });
        let box_line = |b: Value, account: Value| {
            let s = standing(b, usage(0, 2000), Value::Array(vec![]), account);
            let lines = report(&s, now(), utc);
            lines.into_iter().find(|l| l.starts_with("Box ")).unwrap()
        };
        let new = "Box         none yet; `taskman remote up` creates it: ";
        let priced = "type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs";
        // The first is the one `up` creates.
        let both = account(serde_json::json!([type_a, {"id": "type_b", "rate": rate("2")}]));
        assert_eq!(box_line(Value::Null, both), format!("{new}{priced}"));
        let free = serde_json::json!([{"id": "type_a"}]);
        assert_eq!(
            box_line(Value::Null, account(free)),
            format!("{new}type_a, for which the service gave no price; {CHARGED}")
        );
        // What its drives cost, when the service says, or that taskman couldn't read it.
        const UNREAD: &str = ", plus its drives, whose price taskman couldn't read";
        let mut stored = type_a.clone();
        for (rate, says) in [
            (
                serde_json::json!({"per_month": "3.5", "currency": "XXX"}),
                ", plus 3.5 XXX a month for its drives, running or stopped",
            ),
            (serde_json::json!({"per_month": 3.5, "currency": "XXX"}), UNREAD),
            (serde_json::json!({"per_month": "3.", "currency": "XXX"}), UNREAD),
            (serde_json::json!({"per_month": "", "currency": "XXX"}), UNREAD),
            (serde_json::json!({"per_month": "3", "currency": "a\u{1b}[2J"}), UNREAD),
            (serde_json::json!({"per_month": "3"}), UNREAD),
            (serde_json::json!("3"), UNREAD),
            (Value::Null, ""),
        ] {
            stored["storage_rate"] = rate;
            let one = account(Value::Array(vec![stored.clone()]));
            let hourly = "type_a (2 vCPU, 4 GiB), at 1 XXX an hour while it runs";
            assert_eq!(box_line(Value::Null, one), format!("{new}{hourly}{says}"));
        }
        stored["storage_rate"] = serde_json::json!({"per_month": "3", "currency": "XXX"});
        stored["rate"] = Value::Null;
        assert_eq!(
            box_line(Value::Null, account(Value::Array(vec![stored]))),
            format!(
                "{new}type_a (2 vCPU, 4 GiB), for which the service gave no hourly price, plus 3 \
                 XXX a month for its drives, running or stopped"
            )
        );
        // The box's own type has its price, whatever the account offers.
        let mut stopped = stopped();
        stopped["type"] = type_a;
        assert_eq!(box_line(stopped, paid()), format!("Box         box_a1, {priced}"));
    }

    #[test]
    fn works_out_the_share_of_the_cap_for_any_amount() {
        let at = |charge, cap| {
            let u: Usage = serde_json::from_value(usage(charge, cap)).unwrap();
            cap_warning(&u)
        };
        assert_eq!(at(7999, 10_000), None);
        assert!(at(8000, 10_000).unwrap().starts_with("80% "));
        assert!(at(u64::MAX - 1, u64::MAX).unwrap().starts_with("99% "));
    }

    #[test]
    fn a_new_account_starts_with_up() {
        let new = serde_json::json!({"payment_needed": true, "github": {"login": "octo"}});
        let s = standing(Value::Null, usage(0, 2000), Value::Array(vec![]), new);
        let lines = report(&s, now(), utc).join("\n");
        assert!(
            lines.contains("Box         none yet; `taskman remote up` creates it\n"),
            "{lines}"
        );
        assert!(lines.contains("Payment     needed before the next start"), "{lines}");
        assert_eq!(
            next(&s, now(), utc),
            [
                "You have no box yet.",
                "Next: `taskman remote up`, which shows the price, then says what to do about the payment."
            ]
        );
    }

    /// An account on a plan of `included` seconds a month, `left` of them left.
    fn on_plan(included: u64, left: u64) -> Value {
        serde_json::json!({"github": {"login": "octo"}, "payment_needed": false,
            "plan": {"included_seconds": included}, "hours": {"left_seconds": left},
            "box_types": [free()]})
    }

    /// A type with a rate of 0.
    fn free() -> Value {
        serde_json::json!({"id": "type_a", "vcpus": 2, "memory_gib": 4,
            "rate": {"per_hour": "0", "currency": "XXX"}})
    }

    /// What `status` and the bare command say to an account that pays by a plan.
    fn shown(b: Value, usage: Value, account: Value) -> (String, Vec<String>) {
        let s = standing(b, usage, Value::Array(vec![]), account);
        let shown = (report(&s, now(), utc).join("\n"), next(&s, now(), utc));
        let all = format!("{}{:?}", shown.0, shown.1);
        assert!(!all.contains("an hour") && !all.contains(CHARGED), "{all}");
        shown
    }

    #[test]
    fn on_a_plan_shows_its_hours() {
        let mut b = running();
        b["type"] = free();
        // The plan's hours are the limit, whatever the cap.
        let full = || usage(2000, 2000);
        let account = on_plan(360_000, 316_800);
        let (lines, next) = shown(b, full(), account.clone());
        assert_eq!(
            lines,
            "Account     @octo
Box         box_a1, type_a (2 vCPU, 4 GiB)
State       running since 12:40 (2 h 20 min)
Deadline    tomorrow 03:20 (the deadline rule)
Idle stop   the idle rule
Plan        100 hours a month, 88 left
Logins      none new in the last 7 days"
        );
        assert_eq!(next[1], "Next: `taskman remote attach`.");
        let (lines, next) = shown(Value::Null, full(), account.clone());
        let none = "Box         none yet; `taskman remote up` creates it: type_a (2 vCPU, 4 GiB)\n";
        assert!(lines.contains(none), "{lines}");
        assert_eq!(next[1], "Next: `taskman remote up` asks, then creates it and attaches.");
        // Nothing is said of a price the service doesn't give for its copy.
        let mut b = stopped();
        b["state"] = "parked".into();
        b["parked_copy"] = serde_json::json!({"size_bytes": 1_073_741_824});
        let (lines, _) = shown(b, full(), account);
        assert!(lines.contains("Copy        made at a time not given, 1.0 GiB\n"), "{lines}");
    }

    #[test]
    fn warns_by_the_plans_hours() {
        let show = |left: u64| shown(stopped(), usage(0, 2000), on_plan(360_000, left));
        assert!(!show(72_001).0.contains('%'));
        let (lines, next) = show(72_000);
        let warning = "80% of your plan's hours for this month are used: once they all are, the \
                       box stops and can't start until they renew.";
        assert!(lines.ends_with(&format!("\n\n{warning}")), "{lines}");
        assert_eq!(next[1..], [warning, "Next: `taskman remote up` starts it and attaches."]);
        // None left: `up` would be refused.
        let mut b = stopped();
        b["last_stop"]["reason"] = "cap".into();
        let account = on_plan(360_000, 0);
        let (lines, next) = shown(b.clone(), usage(0, 2000), account.clone());
        assert!(lines.contains("Plan        100 hours a month, none left\n"), "{lines}");
        assert!(lines.contains("yesterday 14:20: your plan's hours were used\n"), "{lines}");
        let used = "Your plan's hours for this month are used: the box can't start until they \
                    renew.";
        assert!(lines.ends_with(used), "{lines}");
        assert_eq!(next[1..], [used, "Next: wait for your plan's hours to renew."]);
        // A failed payment goes first.
        let mut failed = account;
        failed["payment_needed"] = true.into();
        let (_, next) = shown(b, usage(0, 2000), failed);
        let pay = "Next: `taskman remote up`, which says what to do about the payment.";
        assert_eq!(next[2], pay);
    }

    #[test]
    fn a_failed_payment_on_a_plan_is_a_payment() {
        let mut account = on_plan(360_000, 360_000);
        account["payment_needed"] = true.into();
        for b in [stopped(), Value::Null] {
            let (lines, next) = shown(b, usage(0, 2000), account.clone());
            assert!(lines.contains("Plan        100 hours a month, 100 left\n"), "{lines}");
            let pay =
                "Payment     needed before the next start: `taskman remote up` says what to do";
            assert!(lines.contains(pay), "{lines}");
            let pay = "Next: `taskman remote up`, which says what to do about the payment.";
            assert_eq!(next.last().unwrap(), pay);
        }
    }

    #[test]
    fn with_no_plan_yet_says_one_is_needed() {
        let account = serde_json::json!({"plan": null, "payment_needed": true,
            "box_types": [free()]});
        let mut old = stopped();
        old["type"] = free();
        old["last_stop"]["reason"] = "cap".into();
        // At the cap too, what's needed is the plan.
        for (b, charge) in [(Value::Null, 0), (old.clone(), 0), (Value::Null, 2000), (old, 2000)] {
            let stopped = !b.is_null();
            let (lines, next) = shown(b, usage(charge, 2000), account.clone());
            assert!(!lines.contains("This month") && !lines.contains("cap"), "{lines}");
            let limit = "yesterday 14:20: this month's limit was reached\n";
            assert_eq!(lines.contains(limit), stopped, "{lines}");
            assert_eq!(next.len(), 2, "{next:?}");
            assert!(lines.contains("type_a (2 vCPU, 4 GiB)\n"), "{lines}");
            let plan =
                "Plan        needed before the next start: `taskman remote up` says what to do";
            assert!(lines.contains(plan) && !lines.contains("Payment"), "{lines}");
            let up = "Next: `taskman remote up`: you need a plan first, and it says what to do.";
            assert_eq!(next.last().unwrap(), up);
        }
    }

    #[test]
    fn a_service_without_plans_shows_its_price() {
        let mut b = stopped();
        b["type"] = free();
        b["type"]["rate"]["per_hour"] = "1".into();
        let box_line = |account: Result<Value, Failure>| {
            let mut s = standing(b.clone(), usage(0, 2000), Value::Array(vec![]), paid());
            s.account = account.map(|a| serde_json::from_value(a).unwrap());
            let lines = report(&s, now(), utc);
            assert!(lines.iter().any(|l| l.contains("of a 20.00 XXX cap")), "{lines:?}");
            lines.into_iter().find(|l| l.starts_with("Box ")).unwrap()
        };
        let name = "Box         box_a1, type_a (2 vCPU, 4 GiB)";
        for account in [
            serde_json::json!({"plan": null, "payment_needed": false}),
            // From before plans.
            serde_json::json!({"payment_needed": true}),
            serde_json::json!({}),
        ] {
            assert_eq!(box_line(Ok(account)), format!("{name}, at 1 XXX an hour while it runs"));
        }
        // Which one it is isn't known, so neither is whether that's the price.
        let unread = box_line(Err(Failure::from("Oops.")));
        assert_eq!(unread, format!("{name}, at a price taskman couldn't read"));
    }

    #[test]
    fn says_a_plans_hours_plainly() {
        use Seconds::{NoLimit, Of, Unread};
        for (included, left, says) in [
            (Of(360_000), Of(316_800), "100 hours a month, 88 left"),
            // Never an hour that isn't whole.
            (Of(360_000), Of(359_999), "100 hours a month, 99 left"),
            (Of(3600), Of(3599), "1 hour a month, 59 min left"),
            (Of(5400), Of(45), "1 h 30 min a month, 45 s left"),
            (Of(360_000), Of(0), "100 hours a month, none left"),
            (Of(0), Of(0), "no hours to run a box"),
            (NoLimit, NoLimit, "no limit on its hours"),
            (NoLimit, Of(0), "no limit on its hours"),
            (Of(3600), NoLimit, "no limit on its hours"),
            (Of(7200), Unread, "2 hours a month; what's left of them couldn't be read"),
            (Unread, Of(7200), "2 h left this month"),
            (Unread, Unread, "its hours couldn't be read"),
        ] {
            assert_eq!(hours(included, left), says);
            let warns = Terms::Plan { included, left }.warning().is_some();
            assert_eq!(
                warns,
                matches!((included, left), (Of(5400 | 360_000), Of(0 | 45))),
                "{says}"
            );
        }
        // More left than it includes, and the largest there can be.
        assert_eq!(Terms::Plan { included: Of(1), left: Of(u64::MAX) }.warning(), None);
        let all = Terms::Plan { included: Of(u64::MAX), left: Of(1) }.warning().unwrap();
        assert!(all.starts_with("99% "), "{all}");
    }

    #[test]
    fn prints_what_it_doesnt_know_as_the_service_said_it() {
        let mut b = stopped();
        b["state"] = "hibernating\n\u{1b}[2J".into();
        b["last_stop"]["reason"] = "solar_flare".into();
        let s = standing(b, usage(0, 2000), Value::Array(vec![]), paid());
        let lines = report(&s, now(), utc).join("\n");
        assert!(lines.contains("State       hibernating"), "{lines}");
        assert!(!lines.contains('\u{1b}'), "{lines}");
        assert!(!lines.contains("Last stop"), "{lines}");
        assert_eq!(next(&s, now(), utc).last().unwrap(), "Next: `taskman remote status`.");
        // A state that's empty, or nothing but what isn't shown.
        for state in ["", "\u{1b}\u{7}"] {
            let mut b = stopped();
            b["state"] = state.into();
            let s = standing(b, usage(0, 2000), Value::Array(vec![]), paid());
            assert_eq!(
                next(&s, now(), utc)[0],
                "Your box is in a state this taskman doesn't know."
            );
        }
    }

    #[test]
    fn shows_the_newest_logins_by_a_name_that_shows() {
        let login = |id: &str, client: &str, name: &str, at: &str| {
            let login = serde_json::json!({"id": id, "client": client, "name": name});
            let mut login = login.as_object().unwrap().clone();
            login.insert("created_at".into(), at.into());
            serde_json::Value::Object(login)
        };
        let devices = serde_json::json!([
            login("dev_a1", "taskman", "oldest", "2026-12-01T09:00:00Z"),
            login("dev_a2", "\u{1b}", "\u{1b}\u{7}", "2026-12-06T12:00:00Z"),
            login("dev_a3", "taskman", "third", "2026-12-03T09:00:00Z"),
            login("dev_a4", "taskman", "second", "2026-12-05T09:00:00Z"),
        ]);
        let s = standing(running(), usage(0, 2000), devices, paid());
        let lines = report(&s, now(), utc).join("\n");
        assert!(
            lines.contains(
                "Logins      4 new in the last 7 days: dev_a2, 12:00; second, yesterday 09:00; \
                 third, 3 Dec 09:00; 1 more"
            ),
            "{lines}"
        );
    }

    #[test]
    fn says_times_and_lengths_plainly() {
        let t = |s: &str| util::parse_ts(s).unwrap();
        assert_eq!(at(t("2026-12-06T09:05:00Z"), now(), utc), "09:05");
        assert_eq!(at(t("2026-12-05T23:59:00Z"), now(), utc), "yesterday 23:59");
        assert_eq!(at(t("2026-12-07T00:00:00Z"), now(), utc), "tomorrow 00:00");
        assert_eq!(at(t("2026-11-30T10:00:00Z"), now(), utc), "30 Nov 10:00");
        assert_eq!(at(t("2025-12-05T10:00:00Z"), now(), utc), "5 Dec 2025 10:00");
        assert_eq!(at(t("2027-01-02T10:00:00Z"), now(), utc), "2 Jan 2027 10:00");
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(720), "12 min");
        assert_eq!(duration(18_720), "5 h 12 min");
        assert_eq!(duration(7200), "2 h");
        assert_eq!(duration(86_400 + 60), "1 day");
        assert_eq!(duration(3 * 86_400 + 4 * 3600), "3 days 4 h");
    }

    /// A clock an hour ahead of UTC, then two from 2026-03-29 01:00 UTC: a day of 23 hours.
    fn summer(t: i64) -> Option<(Date, u32, u32)> {
        let change = util::parse_ts("2026-03-29T01:00:00Z").unwrap();
        utc(t + if t < change { 3600 } else { 7200 })
    }

    /// A clock four hours behind UTC, then five from 2026-11-01 06:00 UTC: a day of 25 hours.
    fn autumn_west(t: i64) -> Option<(Date, u32, u32)> {
        let change = util::parse_ts("2026-11-01T06:00:00Z").unwrap();
        utc(t - if t < change { 4 * 3600 } else { 5 * 3600 })
    }

    #[test]
    fn days_go_by_the_calendar_across_a_day_of_25_hours() {
        let t = |s: &str| util::parse_ts(s).unwrap();
        // 2 Nov 00:30 there.
        let now = t("2026-11-02T05:30:00Z");
        // 1 Nov 00:10 there, 25 h 20 min before.
        assert_eq!(at(t("2026-11-01T04:10:00Z"), now, autumn_west), "yesterday 00:10");
        // 31 Oct 23:50 there.
        assert_eq!(at(t("2026-11-01T03:50:00Z"), now, autumn_west), "31 Oct 23:50");
        // From 31 Oct 23:50 there, 2 Nov 23:59 is the day after tomorrow, and 1 Nov 23:59 is
        // tomorrow though more than 24 hours away.
        let now = t("2026-11-01T03:50:00Z");
        assert_eq!(at(t("2026-11-02T04:59:00Z"), now, autumn_west), "tomorrow 23:59");
        assert_eq!(at(t("2026-11-03T04:59:00Z"), now, autumn_west), "2 Nov 23:59");
    }

    #[test]
    fn days_go_by_the_calendar_across_a_change_of_the_clocks() {
        let t = |s: &str| util::parse_ts(s).unwrap();
        // 30 Mar 00:30 there.
        let now = t("2026-03-29T22:30:00Z");
        // 28 Mar 23:45 there, two days before.
        assert_eq!(at(t("2026-03-28T22:45:00Z"), now, summer), "28 Mar 23:45");
        // 29 Mar 10:00 there.
        assert_eq!(at(t("2026-03-29T08:00:00Z"), now, summer), "yesterday 10:00");
        // 29 Mar 00:30 there, the day before a 23-hour day ends.
        let now = t("2026-03-28T23:30:00Z");
        assert_eq!(at(t("2026-03-29T22:30:00Z"), now, summer), "tomorrow 00:30");
    }

    fn logged_in(dir: &Path) {
        let login = Login::new(dir, auth::Kept::File).at(crate::remote::client::TEST_SERVICE);
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        login.save(&serde_json::from_value(tokens).unwrap()).unwrap();
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let d = crate::store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_part_that_couldnt_be_read_keeps_its_lines_apart() {
        let f = Failure::from(format!("it broke\x1b[2J\n{}", auth::MAY_HAVE_ENDED));
        let said = couldnt_read("account", &f);
        assert_eq!(
            said,
            format!(
                "taskman remote: couldn't read account: it broke [2J\n{}",
                auth::MAY_HAVE_ENDED
            )
        );
    }

    #[test]
    fn a_renewal_the_service_may_have_taken_is_tried_again() {
        // Lost twice: only another renewal within the service's grace keeps the login.
        let dir = folder("status-renewal-lost");
        logged_in(&dir);
        Login::new(&dir, auth::Kept::File).runs_out_in(-600);
        let renewed = serde_json::json!({"access_token": "secret_b", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_s"});
        let server = replay::serve_answers(vec![
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(200, renewed.to_string()),
            replay::Answer::new(200, r#"{"boxes": []}"#),
        ]);
        let c = Client::without_waits(&server.url);
        let (_, list) = get::<BoxList>(&session(&c, &dir).unwrap(), "/v1/boxes").unwrap();
        assert!(list.boxes.is_empty());
        assert_eq!(server.requests().len(), 4);
    }

    #[test]
    fn reads_the_four_answers_and_keeps_them_for_json() {
        let dir = folder("status-fetch");
        logged_in(&dir);
        let boxes = format!(r#"{{"boxes": [{}]}}"#, running());
        let account = paid().to_string();
        let usage = usage(0, 2000).to_string();
        let devices = format!(r#"{{"devices": {}}}"#, devices());
        let server = replay::serve_answers(
            [boxes, account, usage, devices].map(|b| replay::Answer::new(200, b)).into(),
        );
        let c = Client::without_waits(&server.url);
        let s = fetch(&session(&c, &dir).unwrap()).unwrap();
        assert_eq!(s.remote_box.as_ref().unwrap().id, "box_a1");
        assert_eq!(s.devices.as_ref().unwrap().len(), 3);
        assert_eq!(unread(&s), 0);
        assert_eq!(s.raw["boxes"][0]["id"], "box_a1");
        assert_eq!(s.raw["usage"]["cap_cents"], 2000);
        assert_eq!(s.raw["devices"][1]["id"], "dev_a2");
        let paths: Vec<String> = server.requests().iter().map(|r| r.line.clone()).collect();
        assert_eq!(
            paths,
            [
                "GET /v1/boxes HTTP/1.1",
                "GET /v1/account HTTP/1.1",
                "GET /v1/usage HTTP/1.1",
                "GET /v1/devices HTTP/1.1"
            ]
        );
        assert!(
            server.requests().iter().all(|r| r.header("authorization") == Some("Bearer secret_a"))
        );
    }

    #[test]
    fn reads_how_far_a_park_is_and_keeps_what_the_service_sent_of_it() {
        let dir = folder("status-park");
        logged_in(&dir);
        let mut b = running();
        b["state"] = "parking".into();
        b["operation_id"] = "op_a1".into();
        b["parked_copy"] = serde_json::json!({"id": "copy_a1", "odd": [1]});
        let boxes = serde_json::json!({ "boxes": [b] }).to_string();
        let devices = serde_json::json!({ "devices": [] }).to_string();
        let op = r#"{"id": "op_a1", "kind": "park", "status": "running", "steps": []}"#;
        let answers = [boxes, paid().to_string(), usage(0, 2000).to_string(), devices, op.into()];
        let server = replay::serve_answers(answers.map(|b| replay::Answer::new(200, b)).into());
        let c = Client::without_waits(&server.url);
        let session = session(&c, &dir).unwrap();
        let s = fetch(&session).unwrap();
        assert_eq!(s.raw["boxes"][0], b);
        assert_eq!(parking(&session, &s).unwrap().unwrap().kind, "park");
        assert_eq!(server.requests()[4].line, "GET /v1/operations/op_a1 HTTP/1.1");
    }

    #[test]
    fn shows_the_parts_that_were_read() {
        let dir = folder("status-part");
        logged_in(&dir);
        let boxes = format!(r#"{{"boxes": [{}]}}"#, running());
        let failed = r#"{"title": "Internal error", "detail": "it broke"}"#.to_string();
        let devices = format!(r#"{{"devices": {}}}"#, devices());
        let server = replay::serve_answers(vec![
            replay::Answer::new(200, boxes),
            replay::Answer::new(500, failed.clone()),
            replay::Answer::new(500, failed),
            replay::Answer::new(200, devices),
        ]);
        let c = Client::without_waits(&server.url);
        let s = fetch(&session(&c, &dir).unwrap()).unwrap();
        let lines = report(&s, now(), utc).join("\n");
        assert!(lines.contains("Account     couldn't be read"), "{lines}");
        assert!(lines.contains("This month  couldn't be read"), "{lines}");
        assert!(lines.contains("State       running"), "{lines}");
        assert!(lines.contains("Logins      1 new"), "{lines}");
        let failed: Vec<_> = failures(&s).iter().map(|(what, _)| *what).collect();
        assert_eq!(failed, ["the account", "this month's usage"]);
        // The first failure's code: here the account's, a 500's.
        assert_eq!(unread(&s), super::super::exit::FAILED);
        assert_eq!(s.raw.as_object().unwrap().keys().collect::<Vec<_>>(), ["boxes", "devices"]);
        assert_eq!(next(&s, now(), utc).last().unwrap(), "Next: `taskman remote attach`.");
        // The box first: when it can't be read, nothing else is asked.
        let server = replay::serve_answers(vec![replay::Answer::new(500, "{}")]);
        let c = Client::without_waits(&server.url);
        assert!(fetch(&session(&c, &dir).unwrap()).is_err());
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn json_holds_nothing_a_terminal_acts_on() {
        let mut b = running();
        b["id"] = "box\u{9b}31m\u{202e}a\u{7f}\u{200b}1".into();
        let raw = serde_json::json!({"boxes": [b], "account": {}, "usage": {}, "devices": []});
        let out = untrusted::json(raw);
        for c in ['\u{9b}', '\u{202e}', '\u{7f}', '\u{200b}', '\u{1b}'] {
            assert!(!out.contains(c), "{c:?} in {out}");
        }
        let back: Value = serde_json::from_str(&out).unwrap();
        // What was removed doesn't come back: the id isn't the service's any more.
        assert_eq!(back["boxes"][0]["id"], "box31ma1");
        assert_eq!(back["boxes"][0]["state"], "running");
        // An object the service shaped as `untrusted::exact`'s mark stays an object.
        let marked = serde_json::json!({"usage": {"taskman:exact-path": "a\u{202e}b"}});
        let back: Value = serde_json::from_str(&untrusted::json(marked)).unwrap();
        assert_eq!(back["usage"]["taskman:exact-path"], "ab");
    }

    #[test]
    fn needs_a_login() {
        let dir = folder("status-none");
        let c = Client::without_waits("http://127.0.0.1:1");
        assert_eq!(status(&c, &dir, false).unwrap_err().code, super::super::exit::NOT_LOGGED_IN);
        assert_eq!(summary(&c, &dir).unwrap_err().code, super::super::exit::NOT_LOGGED_IN);
    }
}
