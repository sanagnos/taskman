//! The service's address for `taskman remote login`, when config.json has no `remote_url`: asked
//! for, or given with `--url`, and saved there once the login has succeeded, so a typo doesn't
//! stick.

use super::auth::{self, Login};
use super::{Failure, Service, base_url, checked, exit, login, set_url, usage};
use crate::{store, untrusted, util};
use std::path::Path;

/// The address offered when this PC has no login and config.json names no service.
const DEFAULT: &str = "https://api.taskman.agentic.works";

/// What came of asking for a line on the terminal.
pub enum Typed {
    /// Nobody to ask: a script, say.
    NoTerminal,
    /// As read, with its line end if Enter was pressed.
    Line(String),
}

/// The service a login is to.
#[derive(Debug, PartialEq)]
pub struct Chosen {
    pub service: Service,
    /// Its address as given, to save once there's a login; none when config.json has it.
    pub unsaved: Option<String>,
    /// This PC is logged in to it already, so there's only its address to save.
    pub logged_in: bool,
}

/// The service to log in to: the one `config` names, else `url` (`--url`'s), else the one typed
/// when `ask` asks. Contacts nothing and changes nothing. An agent (`by_agent`) gets only what
/// would be offered: the address decides where the login and this PC's key go, and the page that
/// approves the login is the chosen service's own. A guard against accidents, not a boundary: an
/// agent's shell can write config.json itself.
pub fn choose(
    config: &store::Config,
    url: Option<&str>,
    dir: &Path,
    by_agent: bool,
    ask: &mut dyn FnMut(&str) -> Typed,
) -> Result<Chosen, Failure> {
    let given = url.map(|u| checked("--url", u).map(|s| (s, u))).transpose().map_err(usage)?;
    if set_url(config).is_some() {
        let service = base_url(config)?;
        if let Some((given, _)) = given
            && !same(&given.url, &service.url)
        {
            return Err(format!(
                "remote_url in {} names {}, not {}: nothing was changed. To use another service, \
                 run `taskman remote logout`, change remote_url there, then log in",
                untrusted::path(&store::config_path()),
                untrusted::line(&service.url),
                untrusted::line(&given.url)
            )
            .into());
        }
        return Ok(Chosen { service, unsaved: None, logged_in: false });
    }
    if let Some(f) = auth::not_ours(dir) {
        return Err(f);
    }
    let login = Login::read(dir)?;
    let own = login.as_ref().and_then(Login::service);
    if let Some(login) = &login
        && own.is_none()
    {
        // One that doesn't say its service is refused, as everywhere.
        login.check("")?;
    }
    if let (Some(login), Some(own)) = (&login, &own)
        && let Some(f) = login.unread()
    {
        // Not one to save an address for, nor to call logged in. Tokens of another service's, or
        // that aren't tokens, are read well enough: only a logout helps.
        if let Some(why) = f.message.strip_suffix(auth::AGAIN) {
            return Err(Failure::new(
                f.code,
                format!("this PC has a login to {own}, but {why}{}", auth::AGAIN),
            ));
        }
        // Why comes first: a good login may only be out of reach, as its keychain is over ssh, and
        // a logout would give it up.
        let why = match auth::without_advice(&f.message) {
            _ if f == auth::not_logged_in() => format!("there are none in {}", login.place()),
            why => why.trim_end_matches("; otherwise run `taskman remote login`").to_string(),
        };
        return Err(Failure::new(
            f.code,
            format!(
                "this PC has a login to {own}, but its tokens couldn't be read: {} Put that \
                 right and try again, or if the login is gone, run `taskman remote logout`, then \
                 `taskman remote login`",
                util::sentence(&why)
            ),
        ));
    }
    let offered = login.and_then(|l| l.url()).unwrap_or_else(|| DEFAULT.to_string());
    let (service, address) = match given {
        Some((service, address)) => (service, address.trim().to_string()),
        None => ask_for(own.is_some(), &offered, ask)?,
    };
    let to = login::address(&service.url);
    match &own {
        Some(own) if *own != to => Err(Failure::new(
            exit::NOT_LOGGED_IN,
            format!(
                "this PC is logged in to {own}, not {}: run `taskman remote logout`, then \
                 `taskman remote login`",
                untrusted::line(&to)
            ),
        )),
        None if by_agent && !same(&service.url, DEFAULT) => Err(format!(
            "an agent can log this PC in to {DEFAULT} only, unless remote_url is set: to log in \
             to {}, run `taskman remote login` in your own terminal, outside the session",
            untrusted::line(&service.url)
        )
        .into()),
        _ => Ok(Chosen { service, unsaved: Some(address), logged_in: own.is_some() }),
    }
}

/// Whether `a` and `b`, as `checked` gives them, are one address, the scheme's own port written out
/// or not.
fn same(a: &str, b: &str) -> bool {
    let path = |url: &str| {
        let uri = url.parse::<ureq::http::Uri>().ok()?;
        Some(uri.path().trim_end_matches('/').to_string())
    };
    login::address(a) == login::address(b) && path(a) == path(b)
}

/// Asks for the address until one can be used, `offered` being Enter's: the service, and its
/// address as typed. `logged_in` when `offered` is the service of this PC's login.
fn ask_for(
    logged_in: bool,
    offered: &str,
    ask: &mut dyn FnMut(&str) -> Typed,
) -> Result<(Service, String), Failure> {
    let mut question = if logged_in {
        format!(
            "This PC is logged in to {offered}, but config.json has no remote_url. Give the \
             service's address to save it there.\n"
        )
    } else {
        "`taskman remote` drives a box on a hosting service: give that service's address. Nothing \
         has been contacted yet.\n"
            .to_string()
    };
    loop {
        question += &format!("Service address [{offered}]: ");
        let line = match ask(&question) {
            Typed::Line(line) => line,
            Typed::NoTerminal => {
                return Err(format!(
                    "no service is set, and there's no terminal to ask on: give its address with \
                     --url, such as `taskman remote login --url {offered}`"
                )
                .into());
            }
        };
        // Only Enter gives an answer: what was typed before the end of input (ctrl+d) is someone
        // getting out.
        let Some(typed) = line.strip_suffix('\n').map(str::trim) else {
            return Err("no address was given, so nothing was changed".into());
        };
        let address = if typed.is_empty() { offered } else { typed };
        match checked("the address", address) {
            Ok(service) => return Ok((service, address.to_string())),
            Err(why) => question = format!("{why}\n"),
        }
    }
}

impl Chosen {
    /// `f`, why the login failed, with what became of the address.
    pub fn not_saved(&self, f: Failure) -> Failure {
        match &self.unsaved {
            Some(address) => Failure::new(
                f.code,
                format!(
                    "{}\nThe address {} wasn't saved: give it, or another, at the next `taskman \
                     remote login`.",
                    f.message,
                    untrusted::line(address)
                ),
            ),
            None => f,
        }
    }

    /// Saves the address as config.json's `remote_url`, this PC being logged in to it. One set
    /// there meanwhile is left as it is.
    pub fn save(&self) -> Result<(), Failure> {
        let Some(address) = &self.unsaved else { return Ok(()) };
        let shown = untrusted::line(address);
        let path = untrusted::path(&store::config_path());
        let unsaved = |why: String| {
            Failure::from(format!(
                "this PC is logged in, but its service's address couldn't be saved: {why}\nOnce \
                 that's put right, run `taskman remote login --url {shown}`: it saves the address, \
                 with no new login"
            ))
        };
        // Read again, as the login may have taken minutes. A taskman saving its settings between
        // this read and the write would lose one of the two: a window of milliseconds, and the
        // next login saves a lost address without another approval.
        let mut config = store::load_config().map_err(unsaved)?;
        if let Some(set) = set_url(&config) {
            let own = login::address(&self.service.url);
            return match checked("remote_url", set) {
                Ok(s) if login::address(&s.url) == own => Ok(()),
                _ => Err(format!(
                    "this PC is logged in to {}, but remote_url in {path} was set to {} meanwhile, \
                     and is left as it is: change it there, or run `taskman remote logout`, then \
                     `taskman remote login`",
                    untrusted::line(&own),
                    untrusted::line(set)
                )
                .into()),
            };
        }
        config.remote_url = Some(address.clone());
        store::save_config(&config).map_err(|e| unsaved(format!("couldn't write {path}: {e}")))?;
        let already = if self.logged_in { "This PC is logged in already. " } else { "" };
        eprintln!("{already}The service's address, {shown}, is saved as remote_url in {path}.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::auth::Kept;
    use super::*;

    const ONE: &str = "https://api.example.com";
    const OTHER: &str = "https://other.example.com";

    fn config(url: Option<&str>) -> store::Config {
        store::Config { remote_url: url.map(String::from), ..store::Config::default() }
    }

    /// The client's folder, with a login to `service` noted in it if there's one.
    fn folder(name: &str, service: Option<&str>) -> std::path::PathBuf {
        let dir = store::scratch::dir().join(name);
        if let Some(service) = service {
            let tokens = r#"{"access_token": "secret_a", "token_type": "Bearer",
                             "expires_in": 3600, "refresh_token": "secret_r"}"#;
            let login = Login::new(&dir, Kept::File).at(service);
            login.save(&serde_json::from_str(tokens).unwrap()).unwrap();
        }
        dir
    }

    /// `choose` with nothing set, each question answered with the next of `typed`, then nobody to
    /// ask: what it chose, and the questions.
    fn chosen(
        dir: &Path,
        url: Option<&str>,
        by_agent: bool,
        typed: &[&str],
    ) -> (Result<Chosen, Failure>, Vec<String>) {
        let mut typed = typed.iter();
        let mut asked = Vec::new();
        let ask = &mut |q: &str| {
            asked.push(q.to_string());
            typed.next().map_or(Typed::NoTerminal, |t| Typed::Line(t.to_string()))
        };
        let chosen = choose(&config(None), url, dir, by_agent, ask);
        (chosen, asked)
    }

    fn address(c: Result<Chosen, Failure>) -> String {
        c.unwrap().unsaved.unwrap()
    }

    #[test]
    fn enter_takes_the_address_offered() {
        let dir = folder("address-enter", None);
        for enter in ["\n", " \r\n"] {
            let (c, asked) = chosen(&dir, None, false, &[enter]);
            assert_eq!(address(c), DEFAULT);
            assert_eq!(asked.len(), 1);
            assert!(asked[0].contains("Nothing has been contacted yet."), "{}", asked[0]);
            assert!(
                asked[0].ends_with(&format!("\nService address [{DEFAULT}]: ")),
                "{}",
                asked[0]
            );
        }
        // One a client would refuse could never be used.
        assert_eq!(checked("the address", DEFAULT).unwrap().url, DEFAULT);
    }

    #[test]
    fn a_bad_address_is_asked_for_again_and_only_enter_answers() {
        let dir = folder("address-typed", None);
        let typed = ["api.example.com\n", "https://a@b.example\n", " http://localhost:4010/ \n"];
        let (c, asked) = chosen(&dir, None, false, &typed);
        // As typed, not as it's reached.
        assert_eq!(address(c), "http://localhost:4010/");
        assert_eq!(asked.len(), 3);
        for q in &asked[1..] {
            assert!(q.starts_with("the address must be an https:// address"), "{q}");
        }
        for out in ["", ONE] {
            let e = chosen(&dir, None, false, &[out]).0.unwrap_err();
            assert_eq!(e.message, "no address was given, so nothing was changed");
        }
    }

    #[test]
    fn with_an_address_set_nothing_is_asked() {
        let dir = folder("address-set", None);
        let choose = |url| choose(&config(Some(ONE)), url, &dir, true, &mut |_| panic!("asked"));
        for url in
            [None, Some(ONE), Some("https://API.example.com/"), Some("https://api.example.com:443")]
        {
            let c = choose(url).unwrap();
            assert_eq!((&*c.service.url, c.unsaved), (ONE, None));
        }
        let e = choose(Some(OTHER)).unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.contains(ONE) && e.message.contains(OTHER), "{}", e.message);
        for other in ["https://api.example.com/v2", "https://api.example.com:8443"] {
            assert!(choose(Some(other)).unwrap_err().message.contains(other));
        }
        assert_eq!(choose(Some("nope")).unwrap_err().code, exit::USAGE);
    }

    #[test]
    fn an_agent_gets_only_what_is_offered() {
        let dir = folder("address-agent", None);
        assert_eq!(address(chosen(&dir, Some(DEFAULT), true, &[]).0), DEFAULT);
        assert_eq!(address(chosen(&dir, Some(ONE), false, &[]).0), ONE);
        for (url, typed) in [(Some(ONE), &[][..]), (None, &["https://api.example.com\n"])] {
            let e = chosen(&dir, url, true, typed).0.unwrap_err();
            assert!(e.message.contains("in your own terminal"), "{}", e.message);
        }
        // The service this PC is logged in to was the user's choice.
        let dir = folder("address-agent-own", Some(ONE));
        assert_eq!(address(chosen(&dir, Some(ONE), true, &[]).0), ONE);
        assert!(chosen(&dir, Some(DEFAULT), true, &[]).0.is_err());
    }

    #[test]
    fn a_login_with_no_address_set_offers_its_own_service() {
        let dir = folder("address-own", Some(ONE));
        let (c, asked) = chosen(&dir, None, false, &["\n"]);
        let c = c.unwrap();
        assert!(c.logged_in && c.unsaved.as_deref() == Some(ONE));
        assert!(asked[0].contains(&format!("logged in to {ONE}")), "{}", asked[0]);
        assert!(!asked[0].contains("contacted"), "{}", asked[0]);
        // One with a path on it is still the login's service.
        let c = chosen(&dir, Some("https://api.example.com/v2"), false, &[]).0;
        assert_eq!(address(c), "https://api.example.com/v2");
        let e = chosen(&dir, None, false, &["https://other.example.com\n"]).0.unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN);
        // The whole address is offered where it's noted, but only one of the login's own service.
        for (noted, offered) in
            [("https://api.example.com/v2", "https://api.example.com/v2"), (OTHER, ONE)]
        {
            let note = serde_json::json!({ "tokens": "file", "service": ONE, "url": noted });
            std::fs::write(dir.join("login.json"), note.to_string()).unwrap();
            assert_eq!(address(chosen(&dir, None, false, &["\n"]).0), offered);
        }
        // Tokens from another service, from one they don't name, or that aren't tokens: the note
        // doesn't vouch for them, whichever way the address is given.
        let kept = std::fs::read_to_string(dir.join("remote")).unwrap();
        let mut tokens: serde_json::Value = serde_json::from_str(&kept).unwrap();
        tokens["service"] = OTHER.into();
        let others = tokens.to_string();
        tokens.as_object_mut().unwrap().remove("service");
        for (text, says) in [
            (others, " is to https://other.example.com: run "),
            (tokens.to_string(), " doesn't say which service it's to: run "),
            ("{}".to_string(), " isn't one taskman can read: run "),
        ] {
            std::fs::write(dir.join("remote"), text).unwrap();
            for (url, typed) in [(None, &["\n"][..]), (Some(ONE), &[]), (Some(OTHER), &[])] {
                let (c, asked) = chosen(&dir, url, false, typed);
                let m = c.unwrap_err().message;
                assert!(m.starts_with(&format!("this PC has a login to {ONE}, but ")), "{m}");
                assert!(m.contains(says) && m.ends_with(auth::AGAIN), "{m}");
                assert!(asked.is_empty(), "{asked:?}");
            }
        }
        assert_eq!(store::load_config().unwrap().remote_url, None);
        // A keychain that can't be read may yet be: its own full stop isn't doubled.
        let note = std::fs::read_to_string(dir.join("login.json")).unwrap();
        let in_keychain = serde_json::json!({ "tokens": "keychain", "service": ONE });
        std::fs::write(dir.join("login.json"), in_keychain.to_string()).unwrap();
        std::fs::write(crate::keychain::stub().join("fail"), "No keyring.").unwrap();
        let m = chosen(&dir, None, false, &[]).0.unwrap_err().message;
        assert!(m.contains(": No keyring. Put that right and try again"), "{m}");
        std::fs::write(dir.join("login.json"), note).unwrap();
        // A save stopped before the tokens left only its note: that's no login to go on with.
        std::fs::remove_file(dir.join("remote")).unwrap();
        for (url, typed) in [(None, &["\n"][..]), (Some(ONE), &[])] {
            let (c, asked) = chosen(&dir, url, false, typed);
            let e = c.unwrap_err();
            assert_eq!((e.code, asked.len()), (exit::NOT_LOGGED_IN, 0));
            assert!(e.message.contains("couldn't be read: there are none in "), "{}", e.message);
        }
        // Nor are tokens in a keychain that gives none now, whose own words say why.
        let stub = crate::keychain::stub();
        let note = serde_json::json!({ "tokens": "keychain", "service": ONE });
        std::fs::write(dir.join("login.json"), note.to_string()).unwrap();
        std::fs::write(stub.join("fail"), "No session bus.").unwrap();
        let e = chosen(&dir, None, false, &["\n"]).0.unwrap_err();
        assert!(e.message.contains("No session bus."), "{}", e.message);
        std::fs::remove_file(stub.join("fail")).unwrap();
        let e = chosen(&dir, None, false, &["\n"]).0.unwrap_err();
        assert!(e.message.contains("no login found in your "), "{}", e.message);
        assert_eq!(e.message.matches("run `taskman remote login`").count(), 0, "{}", e.message);
        // One that doesn't say its service is refused.
        std::fs::write(dir.join("login.json"), r#"{"tokens": "file"}"#).unwrap();
        let e = chosen(&dir, None, false, &["\n"]).0.unwrap_err();
        assert!(e.message.contains("doesn't say which service"), "{}", e.message);
    }

    #[test]
    fn nothing_is_asked_where_the_folder_is_the_users_own() {
        let dir = folder("address-others", None);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        std::fs::write(dir.join("login.json"), "mine").unwrap();
        let (c, asked) = chosen(&dir, None, false, &["\n"]);
        let e = c.unwrap_err();
        assert!(e.message.contains("files that aren't taskman's"), "{}", e.message);
        assert!(asked.is_empty());
    }

    #[test]
    fn saves_the_address_unless_one_was_set_meanwhile() {
        let c = Chosen {
            service: checked("the address", ONE).unwrap(),
            unsaved: Some(ONE.into()),
            logged_in: false,
        };
        c.save().unwrap();
        assert_eq!(store::load_config().unwrap().remote_url.as_deref(), Some(ONE));
        // The same service, spelled as the user has it.
        store::save_config(&config(Some("https://api.example.com/v2"))).unwrap();
        c.save().unwrap();
        let set = || store::load_config().unwrap().remote_url.unwrap();
        assert_eq!(set(), "https://api.example.com/v2");
        store::save_config(&config(Some(OTHER))).unwrap();
        let e = c.save().unwrap_err();
        assert!(e.message.contains("set to https://other.example.com meanwhile"), "{}", e.message);
        assert_eq!(set(), OTHER);
        std::fs::write(store::config_path(), "not json").unwrap();
        let e = c.save().unwrap_err();
        assert!(e.message.contains("this PC is logged in, but"), "{}", e.message);
        assert_eq!(std::fs::read_to_string(store::config_path()).unwrap(), "not json");
    }
}
