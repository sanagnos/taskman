//! What the service's API answers, as the client reads it. The client is lenient by design: it
//! ignores fields it doesn't know, takes a missing optional field as null, and keeps states,
//! reasons and codes as text, so a value added later still shows (as itself) rather than failing
//! the whole answer.

use crate::untrusted;
use serde::Deserialize;

/// A token or other secret from the service: it never prints, in `Debug` or anywhere else.
#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The box, as `GET /v1/boxes/{id}` and the list answer it. `RemoteBox` rather than `Box`, which
/// is Rust's own.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RemoteBox {
    pub id: String,
    /// `creating`, `starting`, `running`, `replacing`, `stopping`, `stopped`, `parking`, `parked`,
    /// `deleting`, or one added later.
    pub state: String,
    #[serde(default)]
    pub state_changed_at: Option<String>,
    /// The operation under way.
    #[serde(default)]
    pub operation_id: Option<String>,
    /// A stop to run after it.
    #[serde(default)]
    pub queued_operation_id: Option<String>,
    #[serde(default)]
    pub last_stop: Option<LastStop>,
    #[serde(default)]
    pub deadline_at: Option<String>,
    #[serde(default, rename = "type")]
    pub box_type: Option<BoxType>,
    #[serde(default)]
    pub idle_rule: Option<Rule>,
    #[serde(default)]
    pub deadline_rule: Option<Rule>,
    /// The copy of the home folder a park made. It can outlast the park, so it says nothing of the
    /// state.
    #[serde(default, deserialize_with = "parked_copy")]
    pub parked_copy: Option<ParkedCopy>,
}

/// A parked box's copy, each part none when the service didn't send it in a way taskman can read.
#[derive(Clone, Debug, PartialEq)]
pub struct ParkedCopy {
    pub created_at: Option<String>,
    pub size_bytes: Option<u64>,
    /// What the copy costs, while the box is parked.
    pub storage_rate: Option<StorageRate>,
}

/// Read field by field, so an odd one can't lose the box.
fn parked_copy<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ParkedCopy>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.is_object().then(|| ParkedCopy {
        created_at: field(&v, "created_at"),
        size_bytes: v.get("size_bytes").and_then(serde_json::Value::as_u64),
        storage_rate: v.get("storage_rate").and_then(StorageRate::read),
    }))
}

/// A start's answer: the box, and whether its deadline failed to move.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BoxWithTimer {
    #[serde(flatten)]
    pub remote_box: RemoteBox,
    #[serde(default)]
    pub timer_failed: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BoxList {
    pub boxes: Vec<RemoteBox>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LastStop {
    #[serde(default)]
    pub at: Option<String>,
    /// `requested`, `deadline`, `cap`, `data_out`, `payment`, `abuse`, `maintenance`, `box`,
    /// `start_failed`, or one added later.
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct BoxType {
    pub id: String,
    #[serde(default)]
    pub vcpus: Option<u32>,
    #[serde(default)]
    pub memory_gib: Option<u32>,
    #[serde(default)]
    pub rate: Option<Rate>,
    /// What its drives cost on top of `rate`; none from a service that doesn't say, as when
    /// something else it charges covers them.
    #[serde(default, deserialize_with = "storage_rate")]
    pub storage_rate: Option<StorageRate>,
}

/// A month's price for the box's drives, running or stopped, or for a parked box's copy.
#[derive(Clone, Debug, PartialEq)]
pub enum StorageRate {
    /// As the service writes it: a decimal string and its currency.
    Month { amount: String, currency: String },
    /// The service sent one, in a way taskman can't read.
    Unread,
}

fn storage_rate<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<StorageRate>, D::Error> {
    serde_json::Value::deserialize(d).map(|v| StorageRate::read(&v))
}

impl StorageRate {
    fn read(v: &serde_json::Value) -> Option<Self> {
        if v.is_null() {
            return None;
        }
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let decimal = |s: &String| {
            let (whole, part) = s.split_once('.').unwrap_or((s, "0"));
            digits(whole) && digits(part)
        };
        let code = |s: &String| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase());
        let amount = field(v, "per_month").filter(decimal);
        Some(match (amount, field(v, "currency").filter(code)) {
            (Some(amount), Some(currency)) => Self::Month { amount, currency },
            _ => Self::Unread,
        })
    }
}

/// An hour's price, as the service writes it: a decimal string and its currency.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Rate {
    pub per_hour: String,
    pub currency: String,
}

/// A rule the service stops a box by (idle, deadline), shown through the summary it writes, so a
/// rule this client doesn't know still shows.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Rule {
    pub summary: String,
}

/// Whether `id`, a box's or an operation's from the service, can go in a path as it is.
pub fn usable_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// A slow action: create, start, stop, park, delete.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Operation {
    pub id: String,
    #[serde(default, deserialize_with = "text")]
    pub kind: String,
    /// The box it acts on.
    #[serde(default, deserialize_with = "text")]
    pub box_id: String,
    /// `unconfirmed` (a park or a delete), `queued`, `running`, `done`, `failed`, `cancelled`, or
    /// one added later.
    pub status: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    /// On a start that brings back a parked box, the copy it's made from.
    #[serde(default)]
    pub restores_copy_id: Option<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub error: Option<OperationError>,
    /// Where a person confirms a park or a delete, while nobody has.
    #[serde(default)]
    pub confirmation: Option<Confirmation>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Confirmation {
    pub link: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    /// What's kept, what's lost and what it costs, in the service's words; empty when it doesn't
    /// say.
    #[serde(default, deserialize_with = "points")]
    pub points: Vec<String>,
}

/// Those that are text: an odd one can't lose the link.
fn points<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let points = v.as_array().into_iter().flatten().filter_map(|p| p.as_str());
    Ok(points.map(String::from).collect())
}

impl Operation {
    /// Whether it has ended, one way or another: by its status, or, for a status added later, by
    /// its end time.
    pub fn ended(&self) -> bool {
        matches!(self.status.as_str(), "done" | "failed" | "cancelled") || self.ended_at.is_some()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Step {
    #[serde(default, deserialize_with = "text")]
    pub name: String,
    pub summary: String,
    pub status: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OperationError {
    /// `no_capacity`, `timer_unavailable`, `host_keys_missing`, `restored`, `internal_error`, for
    /// a delete or a park `declined` or `not_confirmed`, `copy_failed`, `restore_failed`, or one
    /// added later.
    pub code: String,
    #[serde(default, deserialize_with = "text")]
    pub detail: String,
    /// With `no_capacity`, a faster type that may have room.
    #[serde(default)]
    pub offered_type: Option<BoxType>,
}

/// What `ssh` needs to reach the box: a certificate for this PC's key, where the box is, and the
/// host keys to pin.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SshCertificate {
    pub certificate: String,
    #[serde(default)]
    pub certificate_expires_at: Option<String>,
    pub address: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    pub ssh_user: String,
    pub host_keys: Vec<String>,
    #[serde(default)]
    pub deadline_at: Option<String>,
    #[serde(default)]
    pub timer_failed: bool,
}

fn ssh_port() -> u16 {
    22
}

/// One login on one PC.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    #[serde(default, deserialize_with = "text")]
    pub client: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct DeviceList {
    pub devices: Vec<Device>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Account {
    #[serde(default)]
    pub plan: Plan,
    /// What's left of the plan's hours.
    #[serde(default, rename = "hours", deserialize_with = "hours_left")]
    pub hours_left: Seconds,
    /// On a plan, that a payment failed.
    #[serde(default, deserialize_with = "flag")]
    pub payment_needed: bool,
    #[serde(default)]
    pub github: Option<GitHub>,
    /// The types a box of this account's can be, with their rates. One taskman can't read is none
    /// rather than a failure, and keeps its place: the first is the one a create makes.
    #[serde(default, deserialize_with = "box_types")]
    pub box_types: Vec<Option<BoxType>>,
}

/// The plan that has the box's running time in its price. Anything but null is one, however odd: an
/// account on a plan pays by the plan, not by the hour.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Plan {
    /// The service said nothing of plans, as one from before them.
    #[default]
    Unsaid,
    None,
    /// The running time it includes in a month.
    Of(Seconds),
}

impl<'de> Deserialize<'de> for Plan {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(if v.is_null() { Self::None } else { Self::Of(Seconds::read(&v, "included_seconds")) })
    }
}

/// An amount of running time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Seconds {
    Of(u64),
    NoLimit,
    /// The service left it out, or sent it in a way taskman can't read.
    #[default]
    Unread,
}

impl Seconds {
    /// Field `name` of `v`, null for no limit.
    fn read(v: &serde_json::Value, name: &str) -> Self {
        match v.get(name) {
            Some(serde_json::Value::Null) => Self::NoLimit,
            Some(n) => n.as_u64().map_or(Self::Unread, Self::Of),
            None => Self::Unread,
        }
    }
}

fn hours_left<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Seconds, D::Error> {
    serde_json::Value::deserialize(d).map(|v| Seconds::read(&v, "left_seconds"))
}

/// Whether it's true; anything else is false.
fn flag<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde_json::Value::deserialize(d).map(|v| v == true)
}

fn box_types<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Option<BoxType>>, D::Error> {
    let serde_json::Value::Array(types) = serde_json::Value::deserialize(d)? else {
        return Ok(Vec::new());
    };
    Ok(types.into_iter().map(|t| serde_json::from_value(t).ok()).collect())
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct GitHub {
    pub login: String,
}

/// This month's use and charge.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Usage {
    #[serde(default, deserialize_with = "text")]
    pub month: String,
    #[serde(default)]
    pub running_seconds: u64,
    pub currency: String,
    /// What is charged.
    pub charge_cents: u64,
    /// The charge at list prices; shown when it differs from what is charged.
    #[serde(default)]
    pub list_charge_cents: Option<u64>,
    pub cap_cents: u64,
}

/// The answer to a login's start (RFC 8628's device authorization response).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct DeviceCode {
    pub device_code: Secret,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    /// Seconds between polls; RFC 8628 says 5 when it's missing.
    #[serde(default = "five")]
    pub interval: u64,
}

fn five() -> u64 {
    5
}

/// A new pair of tokens.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Tokens {
    pub access_token: Secret,
    pub refresh_token: Secret,
    /// Seconds the access token lasts.
    pub expires_in: u64,
}

/// Text the service may also send as null, read as empty.
fn text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

/// Field `name` of JSON object `v` when it's a string; anything else, or nothing, is None.
fn field(v: &serde_json::Value, name: &str) -> Option<String> {
    v.get(name).and_then(serde_json::Value::as_str).map(String::from)
}

/// An error from any call but the two login ones (RFC 9457 problem details, with the service's
/// `code`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Problem {
    /// The answer's HTTP status.
    pub status: u16,
    /// What the client acts on; empty when the answer had none.
    pub code: String,
    /// What happened and what to do about it, to show as it is.
    pub detail: String,
    pub request_id: Option<String>,
    /// With `box_busy`, the operation under way.
    pub operation_id: Option<String>,
}

/// How a problem with nothing more to say ends, for the client to say when instead (`Answer`).
pub const LATER: &str = "try again later";

impl Problem {
    /// The problem an answer with `status` and `body` describes, whatever the body is. Each field
    /// is read on its own, so one of the wrong type or null can't lose the `code` the exit code
    /// comes from; a body that isn't problem details (a proxy's page, say) gives one with no code
    /// that names the status.
    pub fn read(status: u16, body: &str) -> Self {
        let v = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
        let code = field(&v, "code").unwrap_or_default();
        let detail = field(&v, "detail").filter(|d| !d.trim().is_empty()).unwrap_or_else(|| {
            if !code.is_empty() {
                format!("the service answered {status} ({code})")
            } else if (300..500).contains(&status) && status != 429 {
                format!(
                    "the service answered {status}, which isn't an answer its API gives: check \
                     remote_url in config.json"
                )
            } else {
                format!("the service answered {status}; {LATER}")
            }
        });
        Self {
            status,
            code,
            detail,
            request_id: field(&v, "request_id"),
            operation_id: field(&v, "operation_id"),
        }
    }

    /// The exit code for a command this problem ends.
    pub fn exit_code(&self) -> i32 {
        use super::exit;
        match self.code.as_str() {
            "client_too_old" => exit::TOO_OLD,
            "token_invalid" => exit::NOT_LOGGED_IN,
            "box_stopped" | "box_parking" | "state_changed" => exit::BOX_STOPPED,
            "cap_reached" | "payment_needed" => exit::CAP_REACHED,
            _ => exit::FAILED,
        }
    }

    /// The message to print: the service's own words on one line, so none of it passes for a
    /// line of taskman's, and for its own failures the request's id, to quote when asking for
    /// help.
    pub fn message(&self) -> String {
        let detail = untrusted::line(&self.detail);
        match &self.request_id {
            Some(id) if self.status >= 500 => format!("{detail} (request {})", untrusted::line(id)),
            _ => detail,
        }
    }
}

/// An error from the two login calls, in OAuth's shape (RFC 6749 §5.2, RFC 8628 §3.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OAuthError {
    /// `authorization_pending`, `slow_down`, `access_denied`, `expired_token`, `invalid_grant`,
    /// `client_too_old`, `from_box`, or another; empty when the answer had none.
    pub error: String,
    pub error_description: Option<String>,
}

impl OAuthError {
    /// Read field by field, as `Problem::read` is.
    pub fn read(body: &str) -> Self {
        let v = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
        Self {
            error: field(&v, "error").unwrap_or_default(),
            error_description: field(&v, "error_description"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::exit;
    use proptest::prelude::*;

    const STOPPED: &str = r#"{
        "id": "box_a1", "state": "stopped", "state_changed_at": "2026-12-05T13:20:03Z",
        "operation_id": null,
        "last_stop": {"at": "2026-12-05T13:20:03Z", "reason": "box"},
        "deadline_at": null,
        "type": {"id": "type_a", "vcpus": 2, "memory_gib": 4,
                 "rate": {"per_hour": "1", "currency": "XXX"}},
        "idle_rule": {"kind": "stop", "after_seconds": 100, "summary": "The idle rule."},
        "deadline_rule": {"after_seconds": 200, "summary": "The deadline rule."},
        "new_field": {"nested": [1, 2]}
    }"#;

    #[test]
    fn reads_a_box_and_ignores_fields_it_doesnt_know() {
        let b: RemoteBox = serde_json::from_str(STOPPED).unwrap();
        assert_eq!(b.state, "stopped");
        assert_eq!(b.last_stop.unwrap().reason, "box");
        assert_eq!(b.box_type.unwrap().rate.unwrap().per_hour, "1");
        assert_eq!(b.deadline_rule.unwrap().summary, "The deadline rule.");
        assert_eq!(b.idle_rule.unwrap().summary, "The idle rule.");
    }

    #[test]
    fn an_odd_plan_is_a_plan_and_loses_nothing_else() {
        use serde_json::json;
        let read = |mut v: serde_json::Value| {
            v["github"] = json!({"login": "octo"});
            let a: Account = serde_json::from_value(v).unwrap();
            assert_eq!(a.github.unwrap().login, "octo");
            (a.plan, a.hours_left, a.payment_needed)
        };
        let unread = Seconds::Unread;
        assert_eq!(read(json!({})), (Plan::Unsaid, unread, false));
        let none = json!({"plan": null, "hours": null, "payment_needed": true});
        assert_eq!(read(none), (Plan::None, unread, true));
        let on = json!({"plan": {"included_seconds": 7200}, "hours": {"left_seconds": 60}});
        assert_eq!(read(on), (Plan::Of(Seconds::Of(7200)), Seconds::Of(60), false));
        let no_limit = json!({"plan": {"included_seconds": null}, "hours": {"left_seconds": null}});
        assert_eq!(read(no_limit), (Plan::Of(Seconds::NoLimit), Seconds::NoLimit, false));
        for odd in [json!("plan_a"), json!(7), json!([]), json!({}), json!(false)] {
            let v = json!({"plan": odd, "hours": odd, "payment_needed": "odd"});
            assert_eq!(read(v), (Plan::Of(unread), unread, false), "{odd}");
        }
        for odd in [json!("7"), json!(-1), json!(1.5), json!({})] {
            let v = json!({"plan": {"included_seconds": odd}, "hours": {"left_seconds": odd}});
            assert_eq!(read(v), (Plan::Of(unread), unread, false), "{odd}");
        }
    }

    #[test]
    fn an_odd_copy_doesnt_lose_the_box() {
        let read = |copy: serde_json::Value| -> Option<ParkedCopy> {
            let mut v: serde_json::Value = serde_json::from_str(STOPPED).unwrap();
            v["parked_copy"] = copy;
            serde_json::from_value::<RemoteBox>(v).unwrap().parked_copy
        };
        let c = read(serde_json::json!({"id": "copy_a1", "created_at": "2026-12-05T13:20:03Z",
            "size_bytes": 5, "storage_rate": {"per_month": "1.5", "currency": "XXX"}}));
        let month = StorageRate::Month { amount: "1.5".into(), currency: "XXX".into() };
        assert_eq!(c.unwrap().storage_rate, Some(month));
        let odd = serde_json::json!({"created_at": 7, "size_bytes": "big", "storage_rate": 3});
        let none = ParkedCopy {
            created_at: None,
            size_bytes: None,
            storage_rate: Some(StorageRate::Unread),
        };
        assert_eq!(read(odd), Some(none));
        for odd in [serde_json::json!(null), serde_json::json!("copy_a1"), serde_json::json!([])] {
            assert_eq!(read(odd), None);
        }
    }

    #[test]
    fn takes_unknown_states_and_reasons_as_text_and_nulls_as_none() {
        let b: RemoteBox = serde_json::from_str(
            r#"{"id": "box_a1", "state": "hibernating", "last_stop": {"reason": "solar_flare"},
                "type": null, "idle_rule": null, "deadline_rule": null}"#,
        )
        .unwrap();
        assert_eq!(b.state, "hibernating");
        assert_eq!(b.last_stop.unwrap().reason, "solar_flare");
        assert_eq!((b.box_type, b.idle_rule, b.deadline_rule), (None, None, None));
    }

    #[test]
    fn reads_a_start_answer_with_its_timer() {
        let mut v: serde_json::Value = serde_json::from_str(STOPPED).unwrap();
        v["timer_failed"] = true.into();
        let b: BoxWithTimer = serde_json::from_value(v).unwrap();
        assert!(b.timer_failed);
        assert_eq!(b.remote_box.id, "box_a1");
        let b: BoxWithTimer = serde_json::from_str(STOPPED).unwrap();
        assert!(!b.timer_failed);
    }

    #[test]
    fn an_operation_ends_by_its_status_or_its_end_time() {
        let op = |status: &str, ended: &str| -> Operation {
            serde_json::from_str(&format!(
                r#"{{"id": "op_a1", "kind": "start", "box_id": "box_a1", "status": "{status}",
                    "created_at": "2026-12-05T09:00:00Z", "ended_at": {ended},
                    "steps": [{{"name": "step_a", "summary": "Doing step A",
                               "status": "running", "started_at": "2026-12-05T09:00:01Z",
                               "ended_at": null}}],
                    "error": null}}"#
            ))
            .unwrap()
        };
        assert!(!op("queued", "null").ended());
        assert!(!op("running", "null").ended());
        assert!(!op("paused", "null").ended());
        for s in ["done", "failed", "cancelled"] {
            assert!(op(s, "null").ended(), "{s}");
        }
        assert!(op("archived", r#""2026-12-05T09:01:00Z""#).ended());
        assert_eq!(op("running", "null").steps[0].summary, "Doing step A");
    }

    #[test]
    fn reads_a_failed_operation_and_the_type_it_offers() {
        let op: Operation = serde_json::from_str(
            r#"{"id": "op_a1", "status": "failed", "steps": [],
                "error": {"code": "no_capacity", "detail": "No room just now.",
                          "offered_type": {"id": "type_b", "vcpus": 4, "memory_gib": 8,
                                           "rate": {"per_hour": "2", "currency": "XXX"}}}}"#,
        )
        .unwrap();
        let e = op.error.unwrap();
        assert_eq!(e.code, "no_capacity");
        assert_eq!(e.offered_type.unwrap().id, "type_b");
    }

    #[test]
    fn reads_a_certificate() {
        let c: SshCertificate = serde_json::from_str(
            r#"{"certificate": "ssh-ed25519-cert-v01@openssh.com AAAA",
                "certificate_expires_at": "2026-12-06T21:40:00Z", "address": "192.0.2.44",
                "port": 2222, "ssh_user": "user_a", "host_keys": ["ssh-ed25519 AAAA"],
                "deadline_at": "2026-12-06T21:40:00Z", "timer_failed": false}"#,
        )
        .unwrap();
        assert_eq!((c.port, c.ssh_user.as_str(), c.host_keys.len()), (2222, "user_a", 1));
    }

    #[test]
    fn secrets_never_print() {
        let t: Tokens = serde_json::from_str(
            r#"{"access_token": "secret_a", "token_type": "Bearer", "expires_in": 3600,
                "refresh_token": "secret_r"}"#,
        )
        .unwrap();
        assert_eq!(t.access_token.expose(), "secret_a");
        let shown = format!("{t:?}");
        assert!(!shown.contains("secret"), "{shown}");
        let d: DeviceCode = serde_json::from_str(
            r#"{"device_code": "secret_d", "user_code": "ABCD-EFGH",
                "verification_uri": "https://example.com/login", "expires_in": 600}"#,
        )
        .unwrap();
        assert_eq!(d.interval, 5);
        assert!(!format!("{d:?}").contains("secret"));
    }

    #[test]
    fn problems_map_to_exit_codes() {
        let p = |code: &str| Problem::read(409, &format!(r#"{{"code": "{code}", "detail": "d"}}"#));
        assert_eq!(p("box_stopped").exit_code(), exit::BOX_STOPPED);
        assert_eq!(p("client_too_old").exit_code(), exit::TOO_OLD);
        assert_eq!(p("token_invalid").exit_code(), exit::NOT_LOGGED_IN);
        assert_eq!(p("cap_reached").exit_code(), exit::CAP_REACHED);
        assert_eq!(p("payment_needed").exit_code(), exit::CAP_REACHED);
        assert_eq!(p("box_busy").exit_code(), exit::FAILED);
        assert_eq!(p("a_code_added_later").exit_code(), exit::FAILED);
    }

    #[test]
    fn a_problem_says_something_whatever_the_body() {
        let p = Problem::read(502, "<html>Bad gateway</html>");
        assert_eq!((p.status, p.code.as_str()), (502, ""));
        assert_eq!(p.message(), "the service answered 502; try again later");
        let p = Problem::read(
            500,
            r#"{"status": 500, "code": "internal_error", "detail": "Our fault.",
                "request_id": "req_a1"}"#,
        );
        assert_eq!(p.message(), "Our fault. (request req_a1)");
        let p = Problem::read(409, r#"{"code": "box_busy", "detail": "Busy.", "request_id": "r"}"#);
        assert_eq!(p.message(), "Busy.");
        // Not the API's answer: the wrong address, most likely, which waiting won't mend.
        let p = Problem::read(404, "<html>Not found</html>");
        assert!(p.message().contains("check remote_url"), "{}", p.message());
        assert!(Problem::read(429, "").message().contains("try again later"));
        // A redirect: the client follows none, as remote_url should name the API itself.
        assert!(Problem::read(302, "").message().contains("check remote_url"));
        // The API's own answer, short of words: what it said, not a doubt about the address.
        let p = Problem::read(409, r#"{"code": "box_busy"}"#);
        assert_eq!(p.message(), "the service answered 409 (box_busy)");
    }

    #[test]
    fn a_wrongly_typed_field_doesnt_lose_the_code() {
        for body in [
            r#"{"code": "token_invalid", "detail": null}"#,
            r#"{"code": "token_invalid", "status": "401"}"#,
            r#"{"code": "token_invalid", "request_id": 7}"#,
            r#"{"code": "token_invalid", "operation_id": [], "link": {}}"#,
        ] {
            let p = Problem::read(401, body);
            assert_eq!((p.code.as_str(), p.exit_code()), ("token_invalid", exit::NOT_LOGGED_IN));
            assert_eq!(p.status, 401, "{body}");
            assert!(!p.message().is_empty(), "{body}");
        }
        let e = OAuthError::read(r#"{"error": "slow_down", "error_description": 5}"#);
        assert_eq!((e.error.as_str(), e.error_description), ("slow_down", None));
    }

    #[test]
    fn the_services_words_stay_on_one_line() {
        let p = Problem::read(
            500,
            r#"{"code": "internal_error", "request_id": "req\nfake",
                "detail": "Stopped.\ntaskman remote: box deleted\u001b[2J"}"#,
        );
        let m = p.message();
        assert!(!m.chars().any(char::is_control), "{m:?}");
        assert_eq!(m, "Stopped. taskman remote: box deleted [2J (request req fake)");
    }

    #[test]
    fn null_reads_as_empty_text() {
        let op: Operation = serde_json::from_str(
            r#"{"id": "op_a1", "kind": null, "status": "failed",
                "steps": [{"name": null, "summary": "Doing step A", "status": "done"}],
                "error": {"code": "internal_error", "detail": null, "offered_type": null}}"#,
        )
        .unwrap();
        assert_eq!((op.kind.as_str(), op.steps[0].name.as_str()), ("", ""));
        assert_eq!(op.error.unwrap().detail, "");
        let d: Device = serde_json::from_str(r#"{"id": "dev_a1", "client": null}"#).unwrap();
        assert_eq!(d.client, "");
        let u: Usage = serde_json::from_str(
            r#"{"month": null, "currency": "XXX", "charge_cents": 0, "cap_cents": 0}"#,
        )
        .unwrap();
        assert_eq!(u.month, "");
    }

    #[test]
    fn reads_oauth_errors() {
        let e = OAuthError::read(r#"{"error": "slow_down", "error_description": "Slower."}"#);
        assert_eq!(e.error, "slow_down");
        assert_eq!(OAuthError::read("not json").error, "");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn any_error_body_reads_as_a_problem_with_a_message(status in 400u16..600, body in ".*") {
            let p = Problem::read(status, &body);
            prop_assert_eq!(p.status, status);
            prop_assert!(!p.message().trim().is_empty());
            let _ = OAuthError::read(&body);
        }

        #[test]
        fn the_code_survives_any_other_fields(
            code in "[a-z_]{1,20}",
            extra in proptest::collection::btree_map("[a-z_]{1,12}", leaf(), 0..8),
        ) {
            let mut v = serde_json::Map::new();
            v.extend(extra);
            v.insert("code".into(), code.clone().into());
            let p = Problem::read(409, &serde_json::Value::Object(v).to_string());
            prop_assert_eq!(&p.code, &code);
            prop_assert!(!p.message().is_empty());
        }
    }

    /// Any JSON value but an array or object: what a field of the wrong type may hold.
    fn leaf() -> impl Strategy<Value = serde_json::Value> {
        prop_oneof![
            Just(serde_json::Value::Null),
            any::<bool>().prop_map(serde_json::Value::from),
            any::<i64>().prop_map(serde_json::Value::from),
            ".*".prop_map(serde_json::Value::from),
        ]
    }
}
