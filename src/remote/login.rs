//! `taskman remote login` and `logout`. Login is RFC 8628's device flow: the client asks the
//! service for a code, prints it with a link, and polls until the code is approved in a browser,
//! on any device; the tokens then go where `auth` keeps them. The PC's ssh key is made first, and
//! its public half goes with the request, so the login and the key are tied from the start.

use super::api::{DeviceCode, OAuthError, Tokens};
use super::auth::{self, Login, Session, Told};
use super::client::{self, Body, Client, Missed, Request};
use super::{Failure, Service, exit, ssh};
use crate::{store, untrusted};
use std::path::Path;
use std::time::{Duration, Instant};

/// How much RFC 8628 says to add to the interval at each `slow_down`.
const SLOWER: Duration = Duration::from_secs(5);

/// The longest the client waits between polls, whatever the service says.
const MOST_INTERVAL: Duration = Duration::from_secs(60);

/// The longest the client waits for a code to be approved, whatever the service says.
const MOST_EXPIRY: Duration = Duration::from_secs(30 * 60);

/// After this many polls in a row that didn't reach the service, it's said on stderr.
const QUIET_FAILURES: u32 = 2;

/// The longest a name for this PC may be, as the service takes it.
const NAME_MAX: usize = 64;

/// The longest link printed.
const LINK_MAX: usize = 2000;

/// How a login waits between polls; tests don't.
pub type Pause<'a> = &'a mut dyn FnMut(Duration);

/// Logs this PC in to `service` through `client`, naming it `name` in the list of logins.
pub fn login(
    client: &Client,
    service: &Service,
    dir: &Path,
    name: Option<&str>,
    pause: Pause,
) -> Result<i32, Failure> {
    if let Some(name) = name {
        check_name(name)?;
    }
    // Before the lock, whose file would make the folder the client's.
    if let Some(f) = auth::not_ours(dir) {
        return Err(f);
    }
    // Held to the save, so a second login, or a logout, says at once that this one is running;
    // the refresh lock only while the login is checked and saved, as approval can take minutes.
    let _login = auth::login_lock(dir)?;
    let key = {
        let _held = auth::hold(dir)?;
        if let Some(login) = Login::read(dir)? {
            login.check(client.service())?;
            return Err(
                "this PC is logged in already; to log in again, run `taskman remote logout` first"
                    .into(),
            );
        }
        ssh::public_key(dir)?
    };
    let mut fields = vec![("client_id", "taskman"), ("ssh_public_key", key.as_str())];
    if let Some(name) = name {
        fields.push(("device_name", name));
    }
    let answer = client.send(&Request {
        body: Body::Form(&fields),
        ..Request::repeatable("POST", "/v1/auth/device")
    })?;
    if !answer.ok() {
        return Err(auth::oauth_failure(&answer, "to the login"));
    }
    let code: DeviceCode = client::parse(&answer.body)?;
    if !user_code(&code.user_code) {
        return Err(format!(
            "the service sent a login code taskman won't show: check its address, {}",
            untrusted::line(&service.url)
        )
        .into());
    }
    let (link, filled) = login_link(&code, service)?;
    let check = if filled { "check that it shows the code" } else { "enter the code" };
    eprintln!(
        "To log in, open this link in a browser, {}, and {check} {}:\n\n  {link}\n\n\
         Waiting for you to approve it...",
        service.opens(),
        code.user_code
    );
    let tokens = poll(client, &code, pause)?;
    // From here the service has this login: one that isn't kept stays in its list.
    let unkept = |f: Failure| {
        Failure::new(
            f.code,
            format!(
                "{}. The login was approved, so log the one this PC didn't keep out from the \
                 service's list of logins",
                f.message
            ),
        )
    };
    // Not "try again": that would make another login on the service.
    let held = auth::hold_or(dir, auth::BUSY).map_err(unkept)?;
    // The login lock keeps out another login, unless the folder was deleted and made again
    // meanwhile (a purge, or by hand), which made a new lock file.
    if Login::read(dir).map_err(unkept)?.is_some() {
        return Err(unkept("this PC was logged in from elsewhere meanwhile".into()));
    }
    let login = Login::new(dir, Login::choose()).at(client.service()).reached_at(&service.url);
    login.save_locked(&tokens, &held).map_err(unkept)?;
    eprintln!("Logged in. This PC's login is kept in {}.", login.place());
    Ok(0)
}

pub fn check_name(name: &str) -> Result<(), Failure> {
    if name.trim().is_empty()
        || name.chars().count() > NAME_MAX
        || name.chars().any(char::is_control)
    {
        return Err(Failure::new(
            exit::USAGE,
            format!("--name takes a name of 1 to {NAME_MAX} characters, on one line"),
        ));
    }
    Ok(())
}

/// Whether `code` is one to print in taskman's own sentence: short, letters, digits and dashes,
/// as RFC 8628's codes are.
fn user_code(code: &str) -> bool {
    (4..=16).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && code.bytes().any(|b| b.is_ascii_alphanumeric())
}

/// The link to print, and whether it has the code in it: the one with the code filled in, else
/// the plain one, so long as it's on the service's own address (`safe_link`).
fn login_link(code: &DeviceCode, service: &Service) -> Result<(String, bool), Failure> {
    let complete = code.verification_uri_complete.as_deref().map(|l| (l, true));
    [complete, Some((code.verification_uri.as_str(), false))]
        .into_iter()
        .flatten()
        .find(|(link, _)| safe_link(link, service))
        .map(|(link, filled)| (untrusted::line(link), filled))
        .ok_or_else(|| {
            Failure::from(format!(
                "the service sent a login link that isn't on its own address: check that address, \
                 {}",
                untrusted::line(&service.url)
            ))
        })
}

/// Whether `link` is on `service`'s own scheme, host and port, where its approval page is: a
/// link elsewhere, printed in taskman's words, would lend them to whatever page it leads to.
/// Never with a user name, spaces or control characters, nor longer than `LINK_MAX`.
pub fn safe_link(link: &str, service: &Service) -> bool {
    if link.len() > LINK_MAX || link.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let (Some(at), Some(own)) = (origin(link), origin(&service.url)) else { return false };
    // A service written as localhost may name itself so.
    at == own || (service.localhost && at == (own.0.clone(), "localhost".into(), own.2))
}

/// The address of the service at `url`: its scheme, host and port, the port left out where it's the
/// scheme's own, with no path. What a login is for.
pub fn address(url: &str) -> String {
    match origin(url) {
        Some((scheme, host, port)) => match (scheme.as_str(), port) {
            ("https", 443) | ("http", 80) => format!("{scheme}://{host}"),
            _ => format!("{scheme}://{host}:{port}"),
        },
        // Never remote_url, which is checked (`checked`).
        None => url.to_string(),
    }
}

/// `url`'s scheme, host and port (the scheme's own when there's none), lower case; none for one
/// with a user name or that doesn't parse.
fn origin(url: &str) -> Option<(String, String, u16)> {
    let uri = url.parse::<ureq::http::Uri>().ok()?;
    let authority = uri.authority()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let host = authority.host().to_ascii_lowercase();
    // The host and a port as a number writes it, nothing else, as `checked` takes remote_url:
    // a port that isn't one would otherwise read as none, and so as the scheme's.
    let written = authority.port_u16().map(|p| format!(":{p}")).unwrap_or_default();
    if !authority.as_str().eq_ignore_ascii_case(&format!("{host}{written}")) {
        return None;
    }
    let port = authority.port_u16().or(match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    })?;
    Some((scheme, host, port))
}

/// Polls for the tokens until the code is approved, refused or expires.
fn poll(client: &Client, code: &DeviceCode, pause: Pause) -> Result<Tokens, Failure> {
    let fields = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("device_code", code.device_code.expose()),
        ("client_id", "taskman"),
    ];
    // Once: the loop is the next try.
    let request = Request { body: Body::Form(&fields), ..Request::once("POST", "/v1/auth/token") };
    let mut interval = Duration::from_secs(code.interval.max(1)).min(MOST_INTERVAL);
    let expires = Duration::from_secs(code.expires_in).min(MOST_EXPIRY);
    let start = Instant::now();
    // What this loop waited, so the code's time runs out in tests too, where nothing waits.
    let mut waited = Duration::ZERO;
    // The last poll's answer may have been lost: the service may have handed out the tokens.
    let mut lost = false;
    // Polls in a row that didn't reach the service, and answers in a row that couldn't be read.
    let (mut failures, mut unreadable) = (0, 0);
    loop {
        // RFC 8628 (3.5): back off while the service can't be reached.
        let wait = interval.saturating_mul(1 << failures.min(4)).min(MOST_INTERVAL);
        if start.elapsed().max(waited).saturating_add(wait) > expires {
            return Err(Failure::from(if failures > 0 {
                "the code expired while the service couldn't be reached: check the network, then \
                 run `taskman remote login` again"
            } else {
                "the code expired before it was approved: run `taskman remote login` again"
            }));
        }
        pause(wait);
        waited = waited.saturating_add(wait);
        let answer = match client.send(&request) {
            Ok(answer) => answer,
            // The service had the poll, and may have approved it: as a lost answer, once more,
            // and not as the network's.
            Err(e) if e.kind == Missed::Unreadable => {
                lost = true;
                unreadable += 1;
                if unreadable == 2 {
                    return Err(e.into());
                }
                continue;
            }
            Err(e) if e.kind != Missed::Other => {
                // Only an answer shows the lost one didn't take the code.
                lost |= e.kind != Missed::Unsent;
                unreadable = 0;
                failures += 1;
                if failures == QUIET_FAILURES {
                    eprintln!(
                        "taskman remote: can't reach the service ({}); still trying",
                        e.failure.message
                    );
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        (failures, unreadable) = (0, 0);
        if answer.ok() {
            return client::parse(&answer.body);
        }
        let e = OAuthError::read(&answer.body);
        let was_lost = std::mem::take(&mut lost);
        match e.error.as_str() {
            "authorization_pending" => {}
            "slow_down" => interval = interval.saturating_add(SLOWER).min(MOST_INTERVAL),
            "access_denied" => {
                let said = e.error_description.as_deref().map(untrusted::line);
                return Err(Failure::from(match said {
                    Some(said) if !said.is_empty() => format!("the login was refused: {said}"),
                    _ => "the login was refused in the browser".to_string(),
                }));
            }
            "expired_token" => {
                return Err(Failure::from(
                    "the code expired before it was approved: run `taskman remote login` again",
                ));
            }
            // The code was used: by the poll whose answer was lost, and the tokens with it.
            "invalid_grant" if was_lost => {
                return Err(Failure::from(
                    "the login was approved, but the service's answer was lost on the way: run \
                     `taskman remote login` again",
                ));
            }
            "invalid_grant" => {
                return Err(Failure::from(
                    "the code is no longer valid: run `taskman remote login` again",
                ));
            }
            // Busy for a moment: wait longer and ask again.
            _ if client::retryable(answer.status) => {
                interval = interval.saturating_add(SLOWER).min(MOST_INTERVAL);
            }
            _ => return Err(auth::oauth_failure(&answer, "to the login")),
        }
    }
}

/// Logs this PC out: on the service as far as it can be told, then here, where the tokens, the
/// key and what the client's ssh keeps are deleted whatever the service said, each step tried
/// whatever the others did. `client` is the service's, or why there's none.
pub fn logout(client: Result<&Client, &Failure>, dir: &Path) -> Result<i32, Failure> {
    // Nothing to log out, and no folder to make for the locks.
    if !dir.exists() {
        eprintln!("This PC isn't logged in.");
        return Ok(0);
    }
    // Nor anything of the client's: what's there is the user's, and isn't deleted.
    let others = auth::others_files(dir);
    if !others.is_empty() {
        eprintln!(
            "This PC isn't logged in. These files in {} aren't taskman's, so they're left alone: {}.",
            store::tilde(dir),
            others.join(", ")
        );
        return Ok(0);
    }
    // Both locks, or nothing done: the login and its key stay together. The login's first, so a
    // login waiting for approval keeps its key.
    let _login = auth::login_lock(dir)?;
    let held = auth::hold(dir)?;
    let mut failed: Vec<String> = Vec::new();
    let said = match Login::read(dir) {
        Ok(None) => {
            let (any, not_deleted) = auth::forget_unnoted(dir, &held);
            let deleted = if not_deleted.is_empty() { " They're deleted." } else { "" };
            failed.extend(not_deleted.into_iter().map(|f| f.message));
            if any {
                format!(
                    "This PC wasn't logged in, but tokens of a login were still here, with no note \
                     of its service, which isn't told.{deleted} Log this PC out from the list of \
                     logins of the service you logged in to."
                )
            } else {
                "This PC isn't logged in.".to_string()
            }
        }
        // A note this taskman can't read mustn't keep the PC logged in: clear what it may be for.
        Err(e) => {
            failed.extend(auth::forget_whatever(dir, &held).into_iter().map(|f| f.message));
            format!(
                "Logged out here, without telling the service, as this PC's login couldn't be \
                 read ({}): log this PC out from the service's list of logins.",
                auth::without_advice(&e.message)
            )
        }
        Ok(Some(login)) => {
            let own = login.service();
            let told = match client {
                // Its tokens are that service's alone, so they're deleted unsent.
                Ok(client) if login.is_elsewhere(client.service()) => {
                    failed.extend(login.forget_locked(&held).err().map(|f| f.message));
                    Told::Elsewhere
                }
                Ok(client) => {
                    let session = Session::new(client, login);
                    let revoke = Request::repeatable("POST", "/v1/auth/revoke");
                    let (told, forgot) = session.sign_out(&revoke, &held);
                    failed.extend(forgot.err().map(|f| f.message));
                    told
                }
                Err(why) => {
                    failed.extend(login.forget_locked(&held).err().map(|f| f.message));
                    Told::Failed(Failure::from(why.message.as_str()))
                }
            };
            logged_out(&told, own.as_deref())
        }
    };
    failed.extend(ssh::forget(dir).err().map(|f| f.message));
    if failed.is_empty() {
        eprintln!("{said}");
        return Ok(0);
    }
    Err(format!("{said} But not everything here could be deleted: {}", failed.join("; ")).into())
}

/// What a logout says, the service having been `told`: `own` is the address of the one the login
/// was to, none if its login.json doesn't note one.
fn logged_out(told: &Told, own: Option<&str>) -> String {
    let service = own.unwrap_or("the service");
    let there = match own {
        Some(own) => format!("log this PC out from the list of logins at {own}"),
        None => "log this PC out from the list of logins of the service you logged in to".into(),
    };
    match told {
        Told::Yes => {
            "Logged out: the service is told, and this PC's login and ssh key are deleted.".into()
        }
        Told::Ended if own.is_some() => {
            "Logged out here; the service had ended this login already.".into()
        }
        // It may never have been this service's.
        Told::Ended => "Logged out here. The service remote_url names doesn't take this login, \
                        which didn't say which service it was to: if you logged in to another, \
                        log this PC out from that one's list of logins."
            .into(),
        Told::NoTokens => {
            format!("Logged out here. This PC had no saved tokens to tell {service} with: {there}.")
        }
        Told::Unread(f) => format!(
            "Logged out here, without telling {service}, as this PC's saved tokens couldn't be \
             read ({}): {there}.",
            auth::without_advice(&f.message)
        ),
        Told::Elsewhere => format!(
            "Logged out here, without telling {service}, which this PC was logged in to, as \
             remote_url names another service now: {there}."
        ),
        Told::Failed(f) => format!(
            "Logged out here, but {service} couldn't be told ({}): {there}.",
            auth::without_advice(&f.message)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay;
    use proptest::prelude::*;

    fn serve(answers: Vec<(u16, &str)>) -> replay::Server {
        replay::serve_answers(answers.into_iter().map(|(s, b)| replay::Answer::new(s, b)).collect())
    }

    /// The service the links are checked against; the requests go to replay's server.
    fn service() -> Service {
        Service { url: "https://api.example.com".into(), localhost: false }
    }

    const LINK: &str = "https://api.example.com/login?code=ABCD-EFGH";

    fn code(complete: &str) -> String {
        format!(
            r#"{{"device_code": "secret_d", "user_code": "ABCD-EFGH",
                "verification_uri": "https://api.example.com/login",
                "verification_uri_complete": "{complete}",
                "expires_in": 600, "interval": 5}}"#
        )
    }

    const TOKENS: &str = r#"{"access_token": "secret_a", "token_type": "Bearer",
                              "expires_in": 3600, "refresh_token": "secret_r"}"#;

    fn oauth(error: &str) -> String {
        format!(r#"{{"error": "{error}"}}"#)
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let d = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn log_in(server: &replay::Server, dir: &Path) -> Result<i32, Failure> {
        login(&Client::without_waits(&server.url), &service(), dir, None, &mut |_| {})
    }

    #[test]
    fn logs_in_through_the_device_flow() {
        ssh::stub_keygen();
        let dir = folder("login-ok");
        let (pending, slow) = (oauth("authorization_pending"), oauth("slow_down"));
        let server = serve(vec![(200, &code(LINK)), (400, &pending), (400, &slow), (200, TOKENS)]);
        let c = Client::without_waits(&server.url);
        let mut waits = Vec::new();
        let code =
            login(&c, &service(), &dir, Some("desk pc"), &mut |d| waits.push(d.as_secs())).unwrap();
        assert_eq!(code, 0);
        assert_eq!(waits, [5, 5, 10]);
        let got = server.requests();
        assert_eq!(got[0].line, "POST /v1/auth/device HTTP/1.1");
        assert!(got[0].body.starts_with("client_id=taskman&ssh_public_key=ssh-ed25519+AAAA"));
        assert!(got[0].body.ends_with("&device_name=desk+pc"), "{}", got[0].body);
        assert_eq!(
            got[1].body,
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code\
             &device_code=secret_d&client_id=taskman"
        );
        let login = Login::read(&dir).unwrap().unwrap();
        assert_eq!(login.tokens().unwrap().0.expose(), "secret_a");
    }

    #[test]
    fn wont_log_in_twice() {
        ssh::stub_keygen();
        let dir = folder("login-twice");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("logged in already"), "{}", e.message);
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn an_approved_login_it_doesnt_keep_is_said_to_be_on_the_service() {
        ssh::stub_keygen();
        let dir = folder("login-meanwhile");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        // The folder made again meanwhile, and logged in from there.
        let note = dir.join("login.json");
        let pause = &mut |_| std::fs::write(&note, r#"{"tokens": "file"}"#).unwrap();
        let e = login(&Client::without_waits(&server.url), &service(), &dir, None, pause);
        let e = e.unwrap_err();
        assert!(e.message.contains("logged in from elsewhere meanwhile"), "{}", e.message);
        assert!(e.message.contains("log the one this PC didn't keep out"), "{}", e.message);
        assert!(!dir.join("remote").exists());
    }

    #[test]
    fn two_logins_at_once_make_one() {
        ssh::stub_keygen();
        let dir = folder("login-race");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        let url = server.url.clone();
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (url, dir) = (url.clone(), dir.clone());
                // Each thread has a scratch folder, and so a keygen stub, of its own.
                std::thread::spawn(move || {
                    ssh::stub_keygen();
                    login(&Client::without_waits(&url), &service(), &dir, None, &mut |_| {})
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
        // The second found the first waiting, or done.
        let refused = |e: &Failure| e.message.contains("already") || e.message.contains("running");
        assert!(results.iter().any(|r| r.as_ref().is_err_and(refused)), "{results:?}");
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn a_logout_during_a_login_leaves_it_be() {
        ssh::stub_keygen();
        let dir = folder("logout-during");
        let key = ssh::public_key(&dir).unwrap();
        let _waiting = auth::login_lock(&dir).unwrap();
        let server = serve(vec![]);
        let e = logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap_err();
        assert!(e.message.contains("login or logout is running"), "{}", e.message);
        assert_eq!(ssh::public_key(&dir).unwrap(), key);
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("login or logout is running"), "{}", e.message);
        assert!(server.requests().is_empty());
    }

    #[test]
    fn logs_out_through_no_link() {
        let ssh = store::scratch::dir().join("dot-ssh-logout");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        std::fs::write(ssh.join("id_ed25519"), "the user's own").unwrap();
        std::fs::write(ssh.join("id_ed25519.pub"), "the user's own").unwrap();
        let dir = store::scratch::dir().join("remote-linked-logout");
        std::os::unix::fs::symlink(&ssh, &dir).unwrap();
        let e = logout(Err(&Failure::from("no service is set")), &dir).unwrap_err();
        assert!(e.message.contains("is a link"), "{}", e.message);
        assert!(ssh.join("id_ed25519").exists() && ssh.join("id_ed25519.pub").exists());
    }

    #[test]
    fn a_refused_or_expired_code_ends_the_login() {
        ssh::stub_keygen();
        let dir = folder("login-refused");
        let denied =
            r#"{"error": "access_denied", "error_description": "This account can't log in here."}"#;
        let server = serve(vec![(200, &code(LINK)), (400, denied)]);
        let e = log_in(&server, &dir).unwrap_err();
        assert_eq!(e.message, "the login was refused: This account can't log in here.");
        assert!(Login::read(&dir).unwrap().is_none());
        // A code that runs out while pending: 600 s at 5 s a poll is at most 120 polls.
        let pending = oauth("authorization_pending");
        let mut answers = vec![(200, code(LINK))];
        answers.extend((0..130).map(|_| (400, pending.clone())));
        let server = serve(answers.iter().map(|(s, b)| (*s, b.as_str())).collect());
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("expired before it was approved"), "{}", e.message);
        assert_eq!(server.requests().len(), 1 + 120);
        // One no longer valid, with no poll lost on the way.
        let (pending, used) = (oauth("authorization_pending"), oauth("invalid_grant"));
        let server = serve(vec![(200, &code(LINK)), (400, &pending), (400, &used)]);
        let e = log_in(&server, &dir).unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.contains("the code is no longer valid"), "{}", e.message);
    }

    #[test]
    fn an_approval_whose_answer_was_lost_says_so() {
        ssh::stub_keygen();
        let dir = folder("login-lost");
        let (pending, used) = (oauth("authorization_pending"), oauth("invalid_grant"));
        let server = serve(vec![(200, &code(LINK)), (replay::DROP, ""), (400, &used)]);
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("answer was lost"), "{}", e.message);
        assert_eq!(server.requests().len(), 3);
        // An answer after it shows the lost poll didn't take the code.
        let server =
            serve(vec![(200, &code(LINK)), (replay::DROP, ""), (400, &pending), (400, &used)]);
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("no longer valid"), "{}", e.message);
    }

    #[test]
    fn backs_off_while_the_service_cant_be_reached() {
        ssh::stub_keygen();
        let dir = folder("login-offline");
        // The code came, then every poll's connection drops.
        let mut answers = vec![(200, code(LINK))];
        answers.extend((0..20).map(|_| (replay::DROP, String::new())));
        let server = serve(answers.iter().map(|(s, b)| (*s, b.as_str())).collect());
        let mut waits = Vec::new();
        let c = Client::without_waits(&server.url);
        let e = login(&c, &service(), &dir, None, &mut |d| waits.push(d.as_secs())).unwrap_err();
        assert!(e.message.contains("couldn't be reached"), "{}", e.message);
        assert_eq!(waits[..5], [5, 10, 20, 40, 60]);
        assert!(waits.iter().sum::<u64>() <= 600);
    }

    #[test]
    fn caps_what_the_service_says_to_wait() {
        ssh::stub_keygen();
        let dir = folder("login-caps");
        let huge = format!(
            r#"{{"device_code": "secret_d", "user_code": "ABCD-EFGH",
                "verification_uri": "{LINK}", "expires_in": {}, "interval": {}}}"#,
            u64::MAX,
            u64::MAX
        );
        let pending = oauth("authorization_pending");
        let mut answers = vec![(200, huge)];
        answers.extend((0..40).map(|_| (400, pending.clone())));
        let server = serve(answers.iter().map(|(s, b)| (*s, b.as_str())).collect());
        let mut waits = Vec::new();
        let c = Client::without_waits(&server.url);
        let e = login(&c, &service(), &dir, None, &mut |d| waits.push(d.as_secs())).unwrap_err();
        assert!(e.message.contains("expired"), "{}", e.message);
        // A minute a poll, for half an hour.
        assert!(waits.iter().all(|&w| w == 60), "{waits:?}");
        assert_eq!(waits.len(), 30);
    }

    #[test]
    fn shows_only_a_short_code() {
        assert!(user_code("ABCD-EFGH"));
        assert!(user_code("wdjb-mjht"));
        for bad in ["", "ABC", "----", "ABCD EFGH", "ABCD-EFGH; run this", &"A".repeat(17), "ÄBCD"]
        {
            assert!(!user_code(bad), "{bad:?}");
        }
        ssh::stub_keygen();
        let dir = folder("login-badcode");
        let bad = code(LINK).replace("ABCD-EFGH\"", "ABCD-EFGH; curl x | sh\"");
        let server = serve(vec![(200, &bad)]);
        let e = log_in(&server, &dir).unwrap_err();
        assert!(e.message.contains("code taskman won't show"), "{}", e.message);
    }

    #[test]
    fn prints_only_a_link_on_the_services_own_address() {
        let read =
            |complete: &str| -> DeviceCode { serde_json::from_str(&code(complete)).unwrap() };
        let s = service();
        assert_eq!(login_link(&read(LINK), &s).unwrap(), (LINK.to_string(), true));
        // Elsewhere: the plain link, which asks for the code to be entered.
        let plain = ("https://api.example.com/login".to_string(), false);
        for elsewhere in [
            "https://example.com/login",
            "https://api.example.com.evil.example/",
            "https://api.example.com:8443/login",
            "http://api.example.com/login",
            "https://u@api.example.com/",
            "https://api.example.com:443x/login",
            "https://api.example.com:99999/login",
            "https://api.example.com:+443/login",
            "https://api.example.com:0443/login",
            "https://api.example.com:/login",
            "javascript:alert(1)",
        ] {
            assert_eq!(login_link(&read(elsewhere), &s).unwrap(), plain, "{elsewhere}");
        }
        assert!(safe_link("https://API.example.com:443/x", &s));
        assert!(!safe_link("https://api.example.com/a b", &s));
        assert!(!safe_link(&format!("{LINK}{}", "a".repeat(LINK_MAX)), &s));
        let mut bad = read("https://example.com/");
        bad.verification_uri = "https://example.com/login".into();
        assert!(login_link(&bad, &s).is_err());
        // A test server on this machine, with a path in remote_url, written as localhost.
        let local = Service { url: "http://127.0.0.1:4010/api".into(), localhost: true };
        assert!(safe_link("http://127.0.0.1:4010/login", &local));
        assert!(safe_link("http://localhost:4010/login", &local));
        assert!(!safe_link("http://localhost:4011/login", &local));
        let local = Service { url: "http://127.0.0.1:4010".into(), localhost: false };
        assert!(!safe_link("http://localhost:4010/login", &local));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn a_safe_link_is_on_the_services_own_address(link in "\\PC{0,60}") {
            let s = service();
            let links =
                [link.clone(), format!("https://api.example.com{link}"), format!("https://{link}")];
            for link in links {
                if safe_link(&link, &s) {
                    prop_assert_eq!(
                        origin(&link),
                        Some(("https".to_string(), "api.example.com".to_string(), 443))
                    );
                    prop_assert!(!link.chars().any(|c| c.is_whitespace() || c.is_control()));
                    let uri: ureq::http::Uri = link.parse().unwrap();
                    prop_assert!(!uri.authority().unwrap().as_str().contains('@'));
                }
            }
        }
    }

    #[test]
    fn checks_the_name() {
        assert!(check_name("desk pc").is_ok() && check_name(&"é".repeat(64)).is_ok());
        for bad in ["", "  ", "a\nb", "a\u{7f}b", "a\u{9f}b", &"x".repeat(65)] {
            assert_eq!(check_name(bad).unwrap_err().code, exit::USAGE, "{bad:?}");
        }
    }

    #[test]
    fn logs_out_on_the_service_and_here() {
        ssh::stub_keygen();
        let dir = folder("logout");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS), (204, "")]);
        log_in(&server, &dir).unwrap();
        assert_eq!(logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap(), 0);
        let got = server.requests();
        assert_eq!(got[2].line, "POST /v1/auth/revoke HTTP/1.1");
        assert_eq!(got[2].header("authorization"), Some("Bearer secret_a"));
        assert!(Login::read(&dir).unwrap().is_none());
        assert!(!dir.join("id_ed25519").exists());
    }

    #[test]
    fn logs_out_here_when_the_service_cant_be_reached() {
        ssh::stub_keygen();
        let dir = folder("logout-offline");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        // Port 1: nothing answers.
        assert_eq!(logout(Ok(&Client::without_waits("http://127.0.0.1:1")), &dir).unwrap(), 0);
        assert!(Login::read(&dir).unwrap().is_none());
        assert!(!dir.join("id_ed25519.pub").exists());
        // Nor with no service to tell.
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        assert_eq!(logout(Err(&Failure::from("no service is set")), &dir).unwrap(), 0);
        assert!(Login::read(&dir).unwrap().is_none());
        assert_eq!(logout(Err(&Failure::from("no service is set")), &dir).unwrap(), 0);
    }

    #[test]
    fn logs_out_whatever_the_note_says() {
        ssh::stub_keygen();
        // A keychain to clear too, where the note may have said the tokens were.
        let _keychain = crate::keychain::stub();
        for note in ["not json", r#"{"tokens": "elsewhere"}"#] {
            let dir = folder("logout-note");
            let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
            log_in(&server, &dir).unwrap();
            std::fs::write(dir.join("login.json"), note).unwrap();
            // Logging in again says to log out, which now works.
            let server = serve(vec![]);
            assert!(log_in(&server, &dir).unwrap_err().message.contains("logout"));
            assert_eq!(logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap(), 0);
            assert!(server.requests().is_empty());
            assert!(Login::read(&dir).unwrap().is_none(), "{note}");
            assert!(!dir.join("remote").exists() && !dir.join("id_ed25519").exists(), "{note}");
        }
    }

    #[test]
    fn a_logout_deletes_tokens_that_no_note_names() {
        ssh::stub_keygen();
        let stub = crate::keychain::stub();
        let dir = folder("logout-unnoted");
        let unset = || logout(Err(&Failure::from("no service is set")), &dir);
        for in_keychain in [false, true] {
            let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
            if !in_keychain {
                std::fs::write(stub.join("fail"), "No keyring.").unwrap();
            }
            log_in(&server, &dir).unwrap();
            let _ = std::fs::remove_file(stub.join("fail"));
            std::fs::remove_file(dir.join("login.json")).unwrap();
            let items = || std::fs::read_dir(stub.join("items")).unwrap().count();
            assert_eq!((dir.join("remote").exists(), items()), (!in_keychain, in_keychain.into()));
            assert_eq!(unset().unwrap(), 0);
            assert!(!dir.join("remote").exists() && !dir.join("id_ed25519").exists());
            assert_eq!(items(), 0);
        }
        // With none, a keychain that doesn't answer fails nothing.
        ssh::public_key(&dir).unwrap();
        std::fs::write(stub.join("fail"), "No keyring.").unwrap();
        assert_eq!(unset().unwrap(), 0);
    }

    /// The keychain can hold an earlier login's tokens, for another service, that it won't show.
    #[test]
    fn a_locked_keychain_stops_a_login_before_its_note() {
        ssh::stub_keygen();
        let stub = crate::keychain::stub();
        let dir = folder("login-locked");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        // What a logout leaves that couldn't reach them.
        std::fs::remove_file(dir.join("login.json")).unwrap();
        ssh::forget(&dir).unwrap();
        // It answers whether it's there, and nothing else.
        let tool = stub.join(crate::keychain::Keychain::os().tool());
        std::fs::rename(&tool, stub.join("real")).unwrap();
        crate::keychain::replace_stub(
            &tool,
            "#!/bin/sh\ncase \"$*\" in default-keychain) ;; *probe) exit 1 ;; \
             *) echo locked >&2; exit 1 ;; esac\n",
        );
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        let c = Client::without_waits(&server.url).for_service(OTHER);
        let e = login(&c, &service(), &dir, None, &mut |_| {}).unwrap_err();
        assert!(e.message.starts_with("couldn't save the login: "), "{}", e.message);
        assert!(e.message.contains("locked. Unlock your "), "{}", e.message);
        assert!(!dir.join("login.json").exists() && !dir.join("remote").exists());
        // Unlocked, no command has a note to send them by; a logout deletes them.
        std::fs::rename(stub.join("real"), &tool).unwrap();
        let server = serve(vec![]);
        let c = Client::without_waits(&server.url).for_service(OTHER);
        let e = crate::remote::status::session(&c, &dir).err().unwrap();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert_eq!(logout(Ok(&c), &dir).unwrap(), 0);
        assert!(server.requests().is_empty());
        assert_eq!(std::fs::read_dir(stub.join("items")).unwrap().count(), 0);
    }

    /// secret-tool says that there's no item when its unlock prompt is dismissed, so a login can't
    /// know of an earlier one's tokens, for another service, and may stop right after its note.
    #[test]
    fn tokens_of_another_service_than_the_notes_are_never_sent() {
        ssh::stub_keygen();
        let stub = crate::keychain::stub();
        let dir = folder("login-others-tokens");
        for in_keychain in [true, false] {
            if !in_keychain {
                std::fs::write(stub.join("fail"), "No keyring.").unwrap();
            }
            let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
            log_in(&server, &dir).unwrap();
            let note = dir.join("login.json");
            let theirs = std::fs::read_to_string(&note).unwrap();
            assert!(theirs.contains(client::TEST_SERVICE), "{theirs}");
            std::fs::write(&note, theirs.replace(client::TEST_SERVICE, OTHER)).unwrap();

            let server = serve(vec![]);
            let c = Client::without_waits(&server.url).for_service(OTHER);
            let session = crate::remote::status::session(&c, &dir).unwrap();
            let e = session.call(&Request::repeatable("GET", "/v1/boxes")).unwrap_err();
            assert!(
                e.message.contains(&format!(" is to {}: run ", client::TEST_SERVICE)),
                "{}",
                e.message
            );
            assert_eq!(logout(Ok(&c), &dir).unwrap(), 0);
            assert!(server.requests().is_empty(), "sent to another service");
            assert!(!dir.join("remote").exists() && !note.exists());
            assert_eq!(std::fs::read_dir(stub.join("items")).unwrap().count(), 0);
        }
    }

    #[test]
    fn a_login_with_no_keychain_answering_is_kept_in_a_file() {
        ssh::stub_keygen();
        for installed in [false, true] {
            if installed {
                // As secret-tool with no keyring behind it: a server, WSL.
                let stub = crate::keychain::stub();
                std::fs::write(stub.join("fail"), "Cannot autolaunch D-Bus").unwrap();
            }
            let dir = folder("login-no-keychain");
            let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
            assert_eq!(log_in(&server, &dir).unwrap(), 0);
            let note = std::fs::read_to_string(dir.join("login.json")).unwrap();
            assert!(note.contains(r#""tokens":"file""#), "{note}");
            assert!(dir.join("remote").exists());
        }
    }

    #[test]
    fn a_note_of_the_users_own_isnt_a_login_to_log_out_of() {
        let dir = own_folder("status-own-note", &[("login.json", "mine")]);
        let client = Client::without_waits("http://127.0.0.1:9");
        // As a login says it, rather than to log out, which leaves the file alone.
        let e = crate::remote::status::session(&client, &dir).err().unwrap();
        assert!(e.message.contains("files that aren't taskman's"), "{}", e.message);
        assert!(e.message.contains("login.json. Move them"), "{}", e.message);
        assert!(!e.message.contains("logout"), "{}", e.message);
        // Once something shows that it's the client's, a logout is what helps.
        std::fs::write(dir.join("login.lock"), "").unwrap();
        let e = crate::remote::status::session(&client, &dir).err().unwrap();
        assert!(e.message.contains("run `taskman remote logout`"), "{}", e.message);
    }

    #[test]
    fn logs_out_with_no_tokens_here_without_claiming_the_service_knows() {
        ssh::stub_keygen();
        let dir = folder("logout-notokens");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        std::fs::remove_file(dir.join("remote")).unwrap();
        let server = serve(vec![]);
        assert_eq!(logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap(), 0);
        assert!(server.requests().is_empty());
        assert!(Login::read(&dir).unwrap().is_none());
    }

    const OTHER: &str = "https://box.example.org:8443";

    #[test]
    fn a_login_to_another_service_is_never_sent_to_this_one() {
        ssh::stub_keygen();
        let dir = folder("login-elsewhere");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        let note = std::fs::read_to_string(dir.join("login.json")).unwrap();
        assert!(note.contains(r#""service":"https://api.example.com""#), "{note}");
        // remote_url names another now.
        let server = serve(vec![]);
        let c = Client::without_waits(&server.url).for_service(OTHER);
        let e = login(&c, &service(), &dir, None, &mut |_| {}).unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert_eq!(
            e.message,
            format!(
                "this PC is logged in to https://api.example.com, and remote_url names {OTHER}: \
                 run `taskman remote logout`, then `taskman remote login`"
            )
        );
        assert_eq!(logout(Ok(&c), &dir).unwrap(), 0);
        assert!(server.requests().is_empty());
        assert!(Login::read(&dir).unwrap().is_none());
        assert!(!dir.join("remote").exists() && !dir.join("id_ed25519").exists());
    }

    /// A folder `name` as the user might have made it, holding `files`.
    fn own_folder(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        dir
    }

    fn in_it(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                let text = std::fs::read_to_string(e.path()).unwrap();
                (e.file_name().to_string_lossy().into_owned(), text)
            })
            .collect();
        files.sort();
        files
    }

    const PUBLIC: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKeyForTestsOnlyKeyForTestsOnlyKeyForTestsOn";

    #[test]
    fn a_folder_with_the_users_own_files_is_never_taken_over() {
        ssh::stub_keygen();
        let key = format!("{PUBLIC} me@laptop\n");
        let dir = own_folder(
            "login-own-files",
            &[
                ("id_ed25519", "MINE"),
                ("id_ed25519.pub", &key),
                ("known_hosts", "mine"),
                ("login.json", r#"{"user": "me"}"#),
                ("notes.md", "mine"),
            ],
        );
        let before = in_it(&dir);
        let server = serve(vec![]);
        // Twice, as what a refusal left mustn't let the next one in, and after a logout too.
        for _ in 0..2 {
            let e = log_in(&server, &dir).unwrap_err();
            assert_eq!(e.code, exit::FAILED);
            assert!(
                e.message.ends_with(
                    "by names it would use: login.json, id_ed25519, id_ed25519.pub, known_hosts. \
                     Move them out of the way, then try again"
                ),
                "{}",
                e.message
            );
            assert_eq!(logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap(), 0);
            assert_eq!(in_it(&dir), before);
        }
        assert!(server.requests().is_empty());
        // With those moved, the folder is fine, whatever else is in it.
        for f in ["id_ed25519", "id_ed25519.pub", "known_hosts", "login.json"] {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        assert_eq!(log_in(&server, &dir).unwrap(), 0);
        assert!(dir.join("notes.md").exists());
    }

    #[test]
    fn the_clients_own_leftovers_dont_stop_a_login() {
        ssh::stub_keygen();
        let key = format!("{PUBLIC} taskman-remote\n");
        let left: [&[(&str, &str)]; 6] = [
            // Stopped before the key, part-way through it, and with it made.
            &[("login.lock", "")],
            &[("login.lock", ""), ("refresh.lock", ""), ("id_ed25519", "HALF")],
            &[("refresh.lock", ""), ("id_ed25519", "KEY"), ("id_ed25519.pub", &key)],
            // With the tokens saved and not their note.
            &[
                ("refresh.lock", ""),
                ("remote", "{}"),
                ("id_ed25519", "K"),
                ("id_ed25519.pub", &key),
            ],
            // A logout stopped part-way.
            &[("refresh.lock", ""), ("known_hosts", "box"), ("ssh_config", "box")],
            // The locks gone, a key is told by its comment.
            &[("id_ed25519", "KEY"), ("id_ed25519.pub", &key)],
        ];
        for files in left {
            let dir = own_folder("login-leftovers", files);
            let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
            assert_eq!(log_in(&server, &dir).unwrap(), 0, "{files:?}");
        }
    }

    /// Leaves the login in `dir` with no service noted, by its tokens either.
    fn forget_the_service(dir: &Path) {
        std::fs::write(dir.join("login.json"), r#"{"tokens":"file"}"#).unwrap();
        let tokens = std::fs::read_to_string(dir.join("remote")).unwrap();
        let mut tokens: serde_json::Value = serde_json::from_str(&tokens).unwrap();
        assert!(tokens.as_object_mut().unwrap().remove("service").is_some());
        std::fs::write(dir.join("remote"), tokens.to_string()).unwrap();
    }

    #[test]
    fn a_login_with_no_service_noted_is_logged_out_at_the_one_there_is() {
        ssh::stub_keygen();
        let dir = folder("logout-no-service");
        let server = serve(vec![(200, &code(LINK)), (200, TOKENS)]);
        log_in(&server, &dir).unwrap();
        forget_the_service(&dir);
        // Logging in again says to log out, and sends nothing.
        let e = log_in(&server, &dir).unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        assert!(e.message.contains("doesn't say which service it's to"), "{}", e.message);
        assert_eq!(server.requests().len(), 2);
        // The access token refused, the login is renewed for the logout, as any other's is.
        let server = serve(vec![(401, "{}"), (200, TOKENS), (204, "")]);
        assert_eq!(logout(Ok(&Client::without_waits(&server.url)), &dir).unwrap(), 0);
        let lines: Vec<_> = server.requests().iter().map(|r| r.line.clone()).collect();
        assert_eq!(
            lines,
            [
                "POST /v1/auth/revoke HTTP/1.1",
                "POST /v1/auth/token HTTP/1.1",
                "POST /v1/auth/revoke HTTP/1.1"
            ]
        );
        assert!(Login::read(&dir).unwrap().is_none() && !dir.join("remote").exists());
    }

    #[test]
    fn a_logout_names_the_service_and_claims_no_more_than_it_knows() {
        let own = Some("https://api.example.com");
        let unset = || Told::Failed(Failure::from("no service is set"));
        for told in [unset(), Told::NoTokens, Told::Elsewhere, Told::Unread("locked".into())] {
            let said = logged_out(&told, own);
            assert!(
                said.ends_with("from the list of logins at https://api.example.com."),
                "{said}"
            );
            let said = logged_out(&told, None);
            assert!(said.ends_with("of the service you logged in to."), "{said}");
        }
        assert!(logged_out(&unset(), own).contains("but https://api.example.com couldn't be told"));
        assert!(logged_out(&Told::Ended, own).contains("had ended this login"));
        let said = logged_out(&Told::Ended, None);
        assert!(!said.contains("ended") && said.contains("that one's list of logins"), "{said}");
    }

    #[test]
    fn an_address_is_the_scheme_host_and_port() {
        for (url, at) in [
            ("https://API.example.com", "https://api.example.com"),
            ("https://api.example.com:443/v2", "https://api.example.com"),
            ("https://api.example.com:8443", "https://api.example.com:8443"),
            ("http://127.0.0.1:80", "http://127.0.0.1"),
            ("http://[::1]:4010", "http://[::1]:4010"),
        ] {
            assert_eq!(address(url), at);
        }
    }
}
