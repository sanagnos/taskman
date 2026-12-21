//! The HTTP side of `taskman remote`: one request to the service, sent with taskman's user agent,
//! retried only when that's safe, and its answer read into `api`'s types or a `Problem`.
//!
//! The agent never uses a proxy from the environment: `remote_url` may be plain http to this
//! machine, and a proxy variable set for other tools would carry the token there in the clear. It
//! follows no redirect either, which could take the token to another host; the API sends none.
//!
//! For the command line only: a long wait is said on stderr, which would draw over the TUI.

use super::api::{self, Problem, Secret};
use super::{Failure, Service, exit};
use crate::tracker::{self, FetchError};
use crate::{net, untrusted, util};
use serde::de::DeserializeOwned;
use std::time::{Duration, Instant};

/// How long one request may take, from connecting to the end of the answer: more than the 20
/// seconds a wait on an operation holds the answer back.
pub const TIMEOUT: Duration = Duration::from_secs(40);

/// How long making the connection may take, within a request's limit: well inside the shortest
/// one, a renewal's first try (`auth::REFRESH_LIMIT`), so a host that never answers fails as one
/// that refuses the connection does, as not sent, rather than as a try that may have been taken.
/// It includes the TLS handshake, so not much less.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a command that doesn't wait on the service (`status`, `attach`) keeps trying a call,
/// so a renewal of the login the service may have taken is tried again within its grace.
pub const BRIEF: Duration = Duration::from_secs(30);

/// How many times a request that may be repeated is sent at most.
const TRIES: u32 = 3;

/// The longest the client waits before trying again. A `Retry-After` asking for longer isn't
/// waited out: the answer comes back at once, saying when to try again.
const MOST_WAIT: Duration = Duration::from_secs(30);

/// A wait at least this long is said on stderr first, so it doesn't look like a hang.
const NOTICE: Duration = Duration::from_secs(5);

pub struct Client {
    base: String,
    /// The service's address without a path, which a login is for (`login::address`).
    service: String,
    /// `remote_url` named `localhost`, which `base` has as 127.0.0.1 (`super::Service`).
    localhost: bool,
    agent: ureq::Agent,
    /// For the certificate call, which must reach the service over IPv4: the service opens the
    /// box's port to the address the call came from, and the box sees this PC's IPv4 one.
    agent_v4: ureq::Agent,
    /// How the client waits between tries; tests don't.
    pause: fn(Duration),
}

/// A request's body.
#[derive(Clone, Copy)]
pub enum Body<'a> {
    None,
    Json(&'a serde_json::Value),
    /// Form-encoded, as the two login calls take it.
    Form(&'a [(&'a str, &'a str)]),
}

/// A request.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub method: &'a str,
    /// After the base URL, such as `/v1/boxes`.
    pub path: &'a str,
    pub token: Option<&'a Secret>,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: Body<'a>,
    /// Whether sending it twice does no harm, so it's tried again after a network error, 429, 502,
    /// 503 or 504. Each call says, through the constructor it's made with.
    pub repeatable: bool,
    /// Over IPv4 only.
    pub ipv4: bool,
    /// How long it may take, from connecting to the end of the answer.
    pub limit: Duration,
    /// When the whole call must be over, its tries and the waits between them: for a command that
    /// waits on the service only so long (`Missed::Late` once it's past). Each try's limit is cut
    /// to fit, and no try or wait starts that would end after it.
    pub by: Option<Instant>,
}

impl<'a> Request<'a> {
    /// A request that does no harm sent twice: a read, or a call the service takes once whatever
    /// comes (an idempotency key, a revoke).
    pub fn repeatable(method: &'a str, path: &'a str) -> Self {
        Self {
            method,
            path,
            token: None,
            headers: &[],
            body: Body::None,
            repeatable: true,
            ipv4: false,
            limit: TIMEOUT,
            by: None,
        }
    }

    /// A request sent once whatever happens: its caller decides what a lost one means.
    pub fn once(method: &'a str, path: &'a str) -> Self {
        Self { repeatable: false, ..Self::repeatable(method, path) }
    }
}

/// An answer, whatever its status.
pub struct Answer {
    pub status: u16,
    pub body: String,
    pub etag: Option<String>,
    /// Seconds the service asked the client to wait before trying again.
    pub retry_after: Option<u64>,
    /// When the service answered, by its own clock (`Date`), in Unix seconds.
    pub date: Option<i64>,
}

/// Without the body, which may hold tokens.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answer")
            .field("status", &self.status)
            .field("etag", &self.etag)
            .field("body_len", &self.body.len())
            .finish_non_exhaustive()
    }
}

impl Answer {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as `T` for a 2xx answer; else the problem the answer describes.
    pub fn read<T: DeserializeOwned>(&self) -> Result<T, Failure> {
        if !self.ok() {
            return Err(self.problem().into());
        }
        parse(&self.body)
    }

    /// The problem the answer describes; for one the service asked to have again later, when.
    pub fn problem(&self) -> Problem {
        let mut p = Problem::read(self.status, &self.body);
        if let Some(when) = self.when() {
            p.detail = match p.detail.strip_suffix(api::LATER) {
                Some(start) => format!("{start}{when}"),
                None => format!("{} ({when})", p.detail.trim_end()),
            };
        }
        p
    }

    /// The service's own words for the problem, without when to try again.
    pub fn detail(&self) -> String {
        Problem::read(self.status, &self.body).detail
    }

    /// "try again in 5 min" when the service said how long to wait, else "try again later".
    pub fn try_again(&self) -> String {
        self.when().unwrap_or_else(|| api::LATER.to_string())
    }

    fn when(&self) -> Option<String> {
        let secs = self.retry_after.filter(|&s| s > 0)?;
        retryable(self.status).then(|| format!("try again in {}", wait_words(secs)))
    }
}

/// `body` as `T`. The error says where the answer went wrong, never what it held, which may be a
/// token.
pub fn parse<T: DeserializeOwned>(body: &str) -> Result<T, Failure> {
    serde_json::from_str(body).map_err(|e| {
        Failure::from(format!(
            "couldn't read the service's answer (line {}, column {}); is taskman up to date?",
            e.line(),
            e.column()
        ))
    })
}

impl From<Problem> for Failure {
    fn from(p: Problem) -> Self {
        Failure::new(p.exit_code(), p.message())
    }
}

/// The user agent the service checks the client's version by, and nothing else about it.
fn user_agent() -> String {
    format!("taskman/{}", env!("CARGO_PKG_VERSION"))
}

fn agent(ipv4: bool) -> ureq::Agent {
    let config = net::config(TIMEOUT)
        // A connection that isn't made in this long never will be, as with a host that drops
        // what's sent to it: the request never went out (`Missed::Unsent`), so it says so at
        // once rather than wait out the whole limit.
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .user_agent(user_agent().as_str())
        .ip_family(if ipv4 {
            ureq::config::IpFamily::Ipv4Only
        } else {
            ureq::config::IpFamily::Any
        });
    // Unit tests stay on `replay`'s plain HTTP, and away from this machine's certificates.
    if cfg!(test) {
        return config.build().into();
    }
    config.tls_config(net::tls_config()).build().into()
}

/// `request` on `agent`, limited to `limit` as a whole.
fn run<S: ureq::AsSendBody>(
    agent: &ureq::Agent,
    request: ureq::http::Request<S>,
    limit: Duration,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    agent.run(agent.configure_request(request).timeout_global(Some(limit)).build())
}

/// The service a test's client is for (`Client::pausing`), and its logins.
#[cfg(test)]
pub const TEST_SERVICE: &str = "https://api.example.com";

impl Client {
    /// A client for the service at URL `base`.
    pub fn new(base: &str) -> Self {
        Self {
            base: base.to_string(),
            service: super::login::address(base),
            localhost: false,
            agent: agent(false),
            agent_v4: agent(true),
            pause,
        }
    }

    /// A client for the service `remote_url` names (`super::base_url`).
    pub fn to(service: &Service) -> Self {
        Self { localhost: service.localhost, ..Self::new(&service.url) }
    }

    /// The service's address, as a login notes it.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// A client that doesn't wait between tries, for tests. Each server a test starts is the same
    /// service to it, whatever its port (`for_service`).
    #[cfg(test)]
    pub fn without_waits(base: &str) -> Self {
        Self::pausing(base, |_| {})
    }

    /// A client that waits between tries with `pause`, for tests that note the waits.
    #[cfg(test)]
    pub fn pausing(base: &str, pause: fn(Duration)) -> Self {
        Self { pause, ..Self::new(base) }.for_service(TEST_SERVICE)
    }

    /// This client as one for the service at `address`.
    #[cfg(test)]
    pub fn for_service(self, address: &str) -> Self {
        Self { service: address.to_string(), ..self }
    }

    /// Waits `d`, as the client waits between tries; a long wait is said on stderr first, so it
    /// doesn't look like a hang.
    pub fn wait(&self, d: Duration) {
        if d >= NOTICE {
            eprintln!(
                "taskman remote: the service is busy; trying again in {}",
                wait_words(d.as_secs())
            );
        }
        (self.pause)(d);
    }

    /// Sends `r`, and if it's repeatable, again after a network failure or a busy answer, and
    /// returns the last answer, whatever its status. Fails only when no answer came, saying why.
    ///
    /// Never from the TUI's thread: it may wait, between tries and for an answer, for minutes.
    pub fn send(&self, r: &Request) -> Result<Answer, NoAnswer> {
        let tries = if r.repeatable { TRIES } else { 1 };
        let mut attempt = 1;
        loop {
            let left = time_left(r.by);
            if left.is_zero() {
                return Err(NoAnswer::late());
            }
            let result = self.send_once(&Request { limit: r.limit.min(left), ..*r });
            let wait = match &result {
                Ok(a) if retryable(a.status) => match a.retry_after {
                    // Not before the service said: the answer, which says when, comes back.
                    Some(secs) if Duration::from_secs(secs) > MOST_WAIT => None,
                    asked => Some(delay(attempt, asked)),
                },
                Ok(_) => None,
                Err(e) if matches!(e.kind, Missed::Unsent | Missed::Lost) => {
                    Some(delay(attempt, None))
                }
                Err(_) => None,
            };
            match wait {
                // Past the time the call has: the time ran out rather than the service failing.
                Some(wait) if attempt < tries && wait >= time_left(r.by) => {
                    return Err(NoAnswer::late());
                }
                Some(wait) if attempt < tries => {
                    self.wait(wait);
                    attempt += 1;
                }
                // A try cut short to fit, or the network failing as the time ran out.
                _ if result
                    .as_ref()
                    .is_err_and(|e| matches!(e.kind, Missed::Unsent | Missed::Lost))
                    && r.by.is_some()
                    && time_left(r.by).is_zero() =>
                {
                    return Err(NoAnswer::late());
                }
                _ => break result,
            }
        }
    }

    fn send_once(&self, r: &Request) -> Result<Answer, NoAnswer> {
        // No unit test reaches a real service, the one `login` offers above all.
        #[cfg(test)]
        assert!(super::on_this_pc(&self.base), "a unit test would contact {}", self.base);
        if r.ipv4 && host(&self.base).starts_with('[') {
            return Err(NoAnswer::other(
                "this call must go over IPv4, and remote_url is an IPv6 address: use the \
                 service's host name or an IPv4 address in remote_url (127.0.0.1 for a server on \
                 this machine)",
            ));
        }
        let url = format!("{}{}", self.base, r.path);
        let agent = if r.ipv4 { &self.agent_v4 } else { &self.agent };
        let mut builder = ureq::http::Request::builder().method(r.method).uri(&url);
        if let Some(token) = r.token {
            builder = builder.header("Authorization", format!("Bearer {}", token.expose()));
        }
        for (name, value) in r.headers {
            builder = builder.header(*name, *value);
        }
        let body = match &r.body {
            // Empty rather than none for a method that has a body: ureq sends one with none
            // chunked, and a server may refuse that with no length. Other methods have no length.
            Body::None if matches!(r.method, "POST" | "PUT" | "PATCH") => Some(Vec::new()),
            Body::None => None,
            Body::Json(v) => {
                builder = builder.header("Content-Type", "application/json");
                Some(v.to_string().into_bytes())
            }
            Body::Form(fields) => {
                builder = builder.header("Content-Type", "application/x-www-form-urlencoded");
                Some(form(fields).into_bytes())
            }
        };
        let response = match body {
            None => run(agent, builder.body(()).map_err(|_| bad_request(r.path))?, r.limit),
            Some(b) => run(agent, builder.body(b).map_err(|_| bad_request(r.path))?, r.limit),
        };
        let mut response = response.map_err(|e| self.no_answer(&e, r.limit))?;
        let header = |name: &str| {
            response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
        };
        let etag = header("etag");
        // Whole seconds only, as the API sends it; a date reads as none, and the usual backoff.
        let retry_after = header("retry-after").and_then(|v| v.trim().parse().ok());
        let date = header("date").and_then(|v| http_date(&v));
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().map_err(|e| self.no_answer(&e, r.limit))?;
        Ok(Answer { status, body, etag, retry_after, date })
    }

    /// Why `e` left the request without an answer, in the words the trackers' errors use, and
    /// whether the network was why. A refused certificate or an answer too large to read isn't.
    fn no_answer(&self, e: &ureq::Error, limit: Duration) -> NoAnswer {
        if let ureq::Error::BodyExceedsLimit(_) = e {
            return NoAnswer {
                // `login` may have an address remote_url doesn't yet.
                failure: Failure::from(format!(
                    "the service's answer was too large to read: check its address, {}",
                    untrusted::line(&self.base)
                )),
                kind: Missed::Unreadable,
            };
        }
        let failed = tracker::request_failed(e, "the service", &self.base, limit);
        let kind = match failed {
            FetchError::Unreachable(_) if unsent(e) => Missed::Unsent,
            FetchError::Unreachable(_) => Missed::Lost,
            // Mostly an answer that couldn't be read, so after the request went out; a few of
            // ureq's protocol errors are its own, before it, where the refresh's one resend is
            // harmless.
            _ if matches!(
                e,
                ureq::Error::Protocol(_)
                    | ureq::Error::Decompress(..)
                    | ureq::Error::LargeResponseHeader(..)
            ) =>
            {
                Missed::Unreadable
            }
            _ => Missed::Other,
        };
        let mut message = String::from(failed);
        if self.localhost && kind == Missed::Unsent {
            let port = host(&self.base).trim_start_matches("127.0.0.1");
            message = format!(
                "nothing answers at localhost{port}, which taskman takes as 127.0.0.1: for a \
                 server listening on IPv6 only, give its address as http://[::1]{port}"
            );
        }
        NoAnswer { failure: Failure::from(message), kind }
    }
}

/// Whether `e` came before the request could go out: no name, no route, nothing listening.
///
/// The `Io` kinds are taken as unsent though a system may report them on a read too, once a
/// connection has gone unanswered long enough (Linux's soft errors, after its retransmissions,
/// some 15 minutes): a request's limit, far shorter, ends it first, as a `Timeout`, which counts as
/// lost. A longer limit, or a TCP user timeout, would need this looked at again: the refresh
/// resends an unsent request whenever, as the service never had it.
fn unsent(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::*;
    use ureq::Timeout;
    match e {
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Timeout(Timeout::Resolve | Timeout::Connect) => true,
        ureq::Error::Io(io) => {
            io.to_string().starts_with("failed to lookup address")
                || matches!(
                    io.kind(),
                    ConnectionRefused
                        | PermissionDenied
                        | NetworkUnreachable
                        | HostUnreachable
                        | AddrNotAvailable
                        | NetworkDown
                )
        }
        _ => false,
    }
}

/// Why a request got no answer.
#[derive(Debug)]
pub struct NoAnswer {
    pub failure: Failure,
    pub kind: Missed,
}

/// What kept an answer from coming.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Missed {
    /// The network, before the request went out (no name, no route, nothing listening): the
    /// service never had it.
    Unsent,
    /// The network, after the connection was made (it broke, or the answer didn't come in time):
    /// the service may have had the request, and acted on it.
    Lost,
    /// An answer came but couldn't be read (malformed, or too large): the service had the
    /// request, and may have acted on it. Not tried again, as the next answer is likely the same.
    Unreadable,
    /// Not the network, before the request went out, so another try fails the same way: a
    /// refused certificate, a request that couldn't be made.
    Other,
    /// The call's time (`Request::by`) ran out before an answer came: the service may have had
    /// the request, and acted on it.
    Late,
}

impl NoAnswer {
    fn other(message: &str) -> Self {
        Self { failure: Failure::from(message), kind: Missed::Other }
    }

    pub fn late() -> Self {
        Self { failure: late(), kind: Missed::Late }
    }
}

/// What a command says when its time to wait on the service ran out before an answer came.
pub fn late() -> Failure {
    Failure::new(
        exit::TIMED_OUT,
        "taskman stopped waiting, as the service didn't answer in time: `taskman remote status` \
         says how things stand",
    )
}

/// The time left before `by`; all the time there is with none.
pub fn time_left(by: Option<Instant>) -> Duration {
    by.map_or(Duration::MAX, |by| by.saturating_duration_since(Instant::now()))
}

impl From<NoAnswer> for Failure {
    fn from(n: NoAnswer) -> Self {
        n.failure
    }
}

/// The host and port of URL `base`, without the path.
pub fn host(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

fn bad_request(path: &str) -> NoAnswer {
    NoAnswer::other(
        format!("taskman couldn't make the request for {}", untrusted::line(path)).as_str(),
    )
}

fn pause(d: Duration) {
    std::thread::sleep(d);
}

/// Statuses that may pass if the request comes again a little later.
pub fn retryable(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

/// How long to wait before try `attempt + 1`: what `Retry-After` says, else 1, 2, 4... seconds;
/// never more than `MOST_WAIT` (`send` doesn't wait at all for a `Retry-After` past it).
fn delay(attempt: u32, retry_after: Option<u64>) -> Duration {
    let backoff = 1u64 << attempt.saturating_sub(1).min(5);
    Duration::from_secs(retry_after.unwrap_or(backoff)).min(MOST_WAIT)
}

/// `secs` in words: "45s", "5 min", "2 h"; past a day, just that.
fn wait_words(secs: u64) -> String {
    match secs {
        0..120 => format!("{secs}s"),
        120..7200 => format!("{} min", secs.div_ceil(60)),
        7200..=86_400 => format!("{} h", secs.div_ceil(3600)),
        _ => "more than a day".to_string(),
    }
}

/// A `Date` header's time in Unix seconds: `Sun, 06 Dec 2026 20:00:00 GMT` (RFC 9110 §5.6.7), the
/// one form a server may send.
fn http_date(v: &str) -> Option<i64> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let words: Vec<&str> = v.split(' ').collect();
    let [_, day, month, year, time, "GMT"] = words[..] else { return None };
    let month = MONTHS.iter().position(|m| *m == month)? + 1;
    util::parse_ts(&format!("{year}-{month:02}-{day}T{time}Z"))
}

/// `fields` form-encoded (application/x-www-form-urlencoded).
fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&")
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            b' ' => "+".to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::api::RemoteBox;
    use crate::remote::exit;
    use crate::replay::{self, Answer as Recorded};
    use proptest::prelude::*;
    use std::cell::RefCell;

    thread_local! {
        /// The waits a test's client made, in order: recorded, not slept.
        static WAITS: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
    }

    fn record(d: Duration) {
        WAITS.with(|w| w.borrow_mut().push(d));
    }

    fn waits() -> Vec<u64> {
        WAITS.with(|w| w.borrow_mut().drain(..).map(|d| d.as_secs()).collect())
    }

    fn client(url: &str) -> Client {
        Client { pause: record, ..Client::new(url) }
    }

    const BOX: &str = r#"{"id": "box_a1", "state": "running"}"#;

    #[test]
    fn sends_the_user_agent_and_token_and_reads_the_answer() {
        let server = replay::serve(vec![(200, BOX)]);
        let token = Secret::new("secret_a");
        let r = Request { token: Some(&token), ..Request::repeatable("GET", "/v1/boxes/box_a1") };
        let b: RemoteBox = client(&server.url).send(&r).unwrap().read().unwrap();
        assert_eq!(b.state, "running");
        let got = server.requests();
        assert_eq!(got[0].line, "GET /v1/boxes/box_a1 HTTP/1.1");
        assert_eq!(got[0].header("authorization"), Some("Bearer secret_a"));
        let ua = format!("taskman/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(got[0].header("user-agent"), Some(ua.as_str()));
    }

    #[test]
    fn sends_json_and_forms() {
        let server = replay::serve(vec![(202, "{}"), (200, "{}")]);
        let c = client(&server.url);
        let v = serde_json::json!({"type_id": "type_b"});
        let key = [("Idempotency-Key", "k1")];
        let r = Request {
            body: Body::Json(&v),
            headers: &key,
            ..Request::repeatable("POST", "/v1/boxes")
        };
        assert_eq!(c.send(&r).unwrap().status, 202);
        let fields = [("client_id", "taskman"), ("ssh_public_key", "ssh-ed25519 AA+/= c")];
        let r = Request { body: Body::Form(&fields), ..Request::once("POST", "/v1/auth/device") };
        c.send(&r).unwrap();
        let got = server.requests();
        assert_eq!(got[0].json(), v);
        assert_eq!(got[0].header("content-type"), Some("application/json"));
        assert_eq!(got[0].header("idempotency-key"), Some("k1"));
        assert_eq!(got[1].header("content-type"), Some("application/x-www-form-urlencoded"));
        assert_eq!(got[1].body, "client_id=taskman&ssh_public_key=ssh-ed25519+AA%2B%2F%3D+c");
    }

    #[test]
    fn a_post_with_no_body_says_its_length() {
        let server = replay::serve(vec![(200, "{}")]);
        client(&server.url).send(&Request::repeatable("POST", "/v1/auth/revoke")).unwrap();
        let got = server.requests();
        assert_eq!(got[0].header("content-length"), Some("0"));
        assert_eq!(got[0].header("transfer-encoding"), None);
        // A method with no body has no length either.
        let server = replay::serve(vec![(204, "")]);
        client(&server.url).send(&Request::repeatable("DELETE", "/v1/x")).unwrap();
        let got = server.requests();
        assert_eq!(got[0].header("content-length"), None);
        assert_eq!(got[0].header("transfer-encoding"), None);
    }

    #[test]
    fn tries_a_repeatable_request_again_after_a_busy_answer_or_a_dropped_connection() {
        let server = replay::serve_answers(vec![
            Recorded::new(503, r#"{"code": "unavailable"}"#).header("Retry-After", "2"),
            Recorded::new(replay::DROP, ""),
            Recorded::new(200, BOX),
        ]);
        let a = client(&server.url).send(&Request::repeatable("GET", "/v1/boxes/box_a1")).unwrap();
        assert_eq!(a.status, 200);
        assert_eq!(server.requests().len(), 3);
        // As the service asked, then the usual backoff for a second try.
        assert_eq!(waits(), [2, 2]);
    }

    #[test]
    fn doesnt_wait_past_the_limit_but_says_when_to_try_again() {
        let busy = r#"{"code": "unavailable", "detail": "Down for maintenance."}"#;
        let server = replay::serve_answers(vec![
            Recorded::new(503, busy).header("Retry-After", "300"),
            Recorded::new(200, BOX),
        ]);
        let a = client(&server.url).send(&Request::repeatable("GET", "/v1/boxes")).unwrap();
        assert_eq!(a.status, 503);
        assert_eq!(server.requests().len(), 1);
        assert!(waits().is_empty());
        assert_eq!(a.problem().message(), "Down for maintenance. (try again in 5 min)");
    }

    #[test]
    fn tries_no_failure_again_that_isnt_the_network() {
        // A request the agent refuses to send is the same the next time.
        let server = replay::serve(vec![(200, BOX)]);
        let bad = [("X-Bad", "a\nb")];
        let r = Request { headers: &bad, ..Request::repeatable("GET", "/v1/boxes") };
        let e = client(&server.url).send(&r).unwrap_err();
        assert_eq!(e.kind, Missed::Other);
        let m = e.failure.message;
        assert!(m.starts_with("taskman couldn't make the request"), "{m}");
        assert!(waits().is_empty());
        // Nor does a call that must go over IPv4 go anywhere when remote_url is IPv6.
        let r = Request {
            ipv4: true,
            ..Request::repeatable("POST", "/v1/boxes/box_a1/ssh-certificate")
        };
        let e = client("http://[::1]:9").send(&r).unwrap_err();
        assert_eq!(e.kind, Missed::Other);
        let m = e.failure.message;
        assert!(m.contains("IPv4") && m.contains("host name"), "{m}");
        assert!(waits().is_empty());
    }

    #[test]
    fn an_answer_that_cant_be_read_came_after_the_request() {
        let c = client("http://127.0.0.1:1");
        let garbled = ureq::Error::Decompress("gzip", std::io::Error::other("bad header"));
        assert_eq!(c.no_answer(&garbled, TIMEOUT).kind, Missed::Unreadable);
        let large = ureq::Error::BodyExceedsLimit(10);
        assert_eq!(c.no_answer(&large, TIMEOUT).kind, Missed::Unreadable);
        assert_eq!(c.no_answer(&ureq::Error::ConnectionFailed, TIMEOUT).kind, Missed::Unsent);
        assert_eq!(c.no_answer(&ureq::Error::BadUri("x".into()), TIMEOUT).kind, Missed::Other);
    }

    #[test]
    fn says_in_plain_words_when_nothing_answers() {
        // Port 1, which no test's server can take (`replay::closed`'s port can be, once it's let
        // go, by a test running alongside), and nothing on a test machine listens on.
        let url = "http://127.0.0.1:1";
        let r = Request::repeatable("GET", "/v1/boxes");
        let e = client(&format!("{url}/api")).send(&r).unwrap_err();
        assert_eq!(e.kind, Missed::Unsent);
        let m = e.failure.message;
        assert!(m.starts_with("can't reach 127.0.0.1:1: "), "{m}");
        assert_eq!(waits(), [1, 2]);
        // Written as localhost, it's named so, with what to do about a server on IPv6 only.
        let service = Service { url: url.into(), localhost: true };
        let c = Client { pause: record, ..Client::to(&service) };
        let e = c.send(&Request::once("GET", "/v1/boxes")).unwrap_err();
        assert_eq!(
            e.failure.message,
            "nothing answers at localhost:1, which taskman takes as 127.0.0.1: for a server \
             listening on IPv6 only, give its address as http://[::1]:1"
        );
    }

    #[test]
    fn a_request_has_its_own_time_limit() {
        let server = replay::serve(vec![(replay::HANG, "")]);
        let r = Request { limit: Duration::from_millis(300), ..Request::once("GET", "/v1/x") };
        let e = client(&server.url).send(&r).unwrap_err();
        assert_eq!(e.kind, Missed::Lost);
        assert!(e.failure.message.contains("didn't answer within 0.3s"), "{}", e.failure.message);
    }

    #[test]
    fn says_when_to_try_again_once() {
        let answer = |secs| Answer {
            status: 429,
            body: String::new(),
            etag: None,
            retry_after: secs,
            date: None,
        };
        let said = |secs| answer(secs).problem().message();
        assert_eq!(said(Some(31)), "the service answered 429; try again in 31s");
        assert_eq!(said(Some(0)), "the service answered 429; try again later");
        assert_eq!(said(None), "the service answered 429; try again later");
        assert_eq!(said(Some(u64::MAX)), "the service answered 429; try again in more than a day");
        assert_eq!(said(Some(7200)), "the service answered 429; try again in 2 h");
    }

    #[test]
    fn an_answers_debug_leaves_the_body_out() {
        let a = Answer { status: 200, body: pair(), etag: None, retry_after: None, date: None };
        let shown = format!("{a:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("200"), "{shown}");
    }

    fn pair() -> String {
        r#"{"access_token": "secret_a", "refresh_token": "secret_r", "expires_in": 3600}"#.into()
    }

    #[test]
    fn gives_up_after_three_tries_with_the_last_answer() {
        let busy = r#"{"code": "rate_limited", "detail": "Slow down."}"#;
        let server = replay::serve(vec![(429, busy), (429, busy), (429, busy), (200, BOX)]);
        let a = client(&server.url).send(&Request::repeatable("GET", "/v1/boxes")).unwrap();
        assert_eq!((a.status, a.problem().detail.as_str()), (429, "Slow down."));
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn sends_a_request_that_isnt_repeatable_once() {
        let server = replay::serve(vec![(503, "{}"), (200, BOX)]);
        let a = client(&server.url).send(&Request::once("POST", "/v1/auth/token")).unwrap();
        assert_eq!(a.status, 503);
        assert_eq!(server.requests().len(), 1);
        // Nor is it sent again after a dropped connection.
        let server = replay::serve(vec![(replay::DROP, ""), (200, BOX)]);
        let e = client(&server.url).send(&Request::once("POST", "/v1/auth/token")).unwrap_err();
        assert_eq!(e.kind, Missed::Lost);
        let m = e.failure.message;
        assert!(m.starts_with("the connection to 127.0.0.1:"), "{m}");
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn a_problem_answer_reads_as_its_failure() {
        let server = replay::serve(vec![(
            409,
            r#"{"code": "box_stopped", "detail": "Your box stopped. Run `taskman remote up`."}"#,
        )]);
        let e = client(&server.url)
            .send(&Request::repeatable("POST", "/v1/boxes/box_a1/ssh-certificate"))
            .unwrap()
            .read::<RemoteBox>()
            .unwrap_err();
        assert_eq!(
            e,
            Failure::new(exit::BOX_STOPPED, "Your box stopped. Run `taskman remote up`.")
        );
    }

    #[test]
    fn an_unreadable_answer_doesnt_quote_it() {
        let e = parse::<crate::remote::api::Tokens>(r#"{"access_token": 5, "x": "secret_a"}"#)
            .unwrap_err();
        assert!(!e.message.contains("secret"), "{}", e.message);
        assert!(e.message.contains("line 1"), "{}", e.message);
    }

    #[test]
    fn keeps_the_etag() {
        let server = replay::serve_answers(vec![Recorded::new(200, "{}").header("ETag", "\"3\"")]);
        let a =
            client(&server.url).send(&Request::repeatable("GET", "/v1/operations/op_a1")).unwrap();
        assert_eq!(a.etag.as_deref(), Some("\"3\""));
    }

    #[test]
    fn waits_as_told_then_backs_off_within_a_limit() {
        assert_eq!(delay(1, Some(7)), Duration::from_secs(7));
        assert_eq!(delay(1, Some(3600)), MOST_WAIT);
        assert_eq!(delay(1, None), Duration::from_secs(1));
        assert_eq!(delay(2, None), Duration::from_secs(2));
        assert_eq!(delay(3, None), Duration::from_secs(4));
        assert_eq!(delay(40, None), MOST_WAIT);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn form_encoding_round_trips(
            pairs in proptest::collection::vec(("\\PC*", "\\PC*"), 1..5),
        ) {
            let fields: Vec<(&str, &str)> =
                pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let encoded = form(&fields);
            prop_assert!(encoded.bytes().all(|b| b.is_ascii_graphic()));
            // Read back as a server does: split on `&`, then on the first `=`.
            let decoded: Vec<(String, String)> = encoded
                .split('&')
                .map(|pair| {
                    let (k, v) = pair.split_once('=').unwrap();
                    (decode(k), decode(v))
                })
                .collect();
            prop_assert_eq!(decoded, pairs);
        }
    }

    fn decode(s: &str) -> String {
        let mut out = Vec::new();
        let mut bytes = s.bytes();
        while let Some(b) = bytes.next() {
            match b {
                b'+' => out.push(b' '),
                b'%' => {
                    let hex: String = bytes.by_ref().take(2).map(char::from).collect();
                    out.push(u8::from_str_radix(&hex, 16).unwrap());
                }
                b => out.push(b),
            }
        }
        String::from_utf8(out).unwrap()
    }
}
