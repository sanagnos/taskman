//! `taskman remote`: a box on a hosting service that runs taskman for you, driven from this PC.
//! The service is reached over a small HTTP API at the address `remote_url` in config.json names
//! (`api`); with none set, `login` asks for it (`address`).

mod address;
mod api;
mod attach;
mod auth;
mod client;
mod confirm;
mod delete;
mod login;
mod operation;
mod park;
mod run;
mod ssh;
mod ssh_config;
mod status;
mod stop;
mod up;
mod update;

use crate::cli::{self, Arg, Lexer};
use crate::{store, untrusted};
use std::path::{Path, PathBuf};

pub use auth::{Found, PurgeItem, anothers_files, has_item, look_for};
pub use run::by_agent;

/// What `taskman uninstall --purge` removes of the client: its folder, and what to do about the
/// keychain item its login keeps its tokens in, if it may.
pub fn data() -> Result<(PathBuf, Option<PurgeItem>), Failure> {
    let dir = auth::dir();
    let item = auth::purge_item(&dir)?;
    Ok((dir, item))
}

/// The client's folder and the names of the files it keeps there, for `hook::Guarded`.
pub fn kept() -> (PathBuf, Vec<&'static str>) {
    (auth::dir(), auth::FILES.iter().chain(&ssh::FILES).copied().collect())
}

/// Whether what's at the client's folder is someone else's: a folder with something in it, none of
/// it the client's, and no service set. Beside a file `TASKMAN_CONFIG` names, one called `remote`
/// may be the user's own. Login's lock comes before anything secret, and a config.json that can't
/// be read may name a service.
pub fn folder_is_anothers() -> bool {
    let dir = auth::dir();
    let filled = std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some());
    filled
        && !auth::been_in(&dir)
        && !ssh::has_key(&dir)
        && store::load_config().is_ok_and(|c| set_url(&c).is_none())
}

/// The client's own files in its folder `dir` that are there: what `taskman uninstall --purge`
/// removes of a folder beside a config file of the user's, which could hold the user's own.
pub fn own_files(dir: &Path) -> Vec<PathBuf> {
    let mut names: Vec<String> = kept().1.into_iter().map(String::from).collect();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // What a save or an attach's write left, if interrupted.
        if auth::FILES.iter().chain(&ssh::FILES).any(|n| crate::token_file::is_temporary(&name, n))
        {
            names.push(name);
        }
    }
    // Files and links only: a folder by one of these names is the user's.
    let there = |p: &PathBuf| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() || m.file_type().is_symlink())
    };
    names.into_iter().map(|n| dir.join(n)).filter(there).collect()
}

const USAGE: &str = "Usage: taskman remote [COMMAND]

Drives your box on the hosting service set as remote_url in config.json. Alone, it says where you
stand and what to run next.

  up              create your box the first time, start it if it's stopped, bring it back if it's
                  parked, then attach. Before it creates one, it shows the price, or your plan's
                  hours, and asks; --create creates it without asking. --type ID starts it on
                  another type this once, --no-attach only starts it, --no-input never asks
  attach          go into taskman on your running box, over ssh; never starts a stopped box
  run -- COMMAND  run one of taskman's commands on your running box, with its output and exit code
                  here: status, events, add, close or wake, such as
                  `taskman remote run -- status --json`. To hear of changes, keep one
                  `run -- events --follow` open rather than ask again and again (a minute apart at
                  least). An agent, whose tools would end that, runs `run -- events` when it needs
                  to know. It never starts the box or moves its deadline
  update          install the latest taskman on your running box, then restart it there if it runs
                  an older one, asking first when that would cut work off. --restart
                  restarts it without asking, and --breaking installs a release with breaking
                  changes without asking; with no terminal neither is done without its option, and
                  an agent can do neither
  stop            stop the box and wait until it has stopped; everything on it is kept
  park            keep only a copy of the box's home folder: the machine goes, with whatever is
                  outside that folder, until `up` brings the box back. It names the sessions at work
                  first, then prints a link: nothing changes until you confirm there in a browser.
                  An agent can't run it
  delete          delete the box and everything on it, a parked box's copy too, once you confirm in
                  a browser through the link it prints; this PC stays logged in
  status          the box's state, its deadline, this month's use or your plan's hours, and new
                  logins (--json)
  login           sign this PC in, through a code you confirm in a browser (--name NAME). With no
                  remote_url set, it asks for the service's address first, or takes --url ADDRESS,
                  and saves it once you're logged in
  logout          sign this PC out, and delete its ssh key and certificate
  ssh-config      write an ssh config for your running box, and print a command each for ssh, scp
                  and a port forward that uses it; never touches ~/.ssh/config or starts the box.
                  It moves the box's deadline as attach does, unless an agent runs it

Exit codes: 0 done, 1 any other failure, 2 bad usage, 3 not logged in, 4 box stopped, parked
or none, 5 cap or plan's hours reached, or a plan or payment needed, 6 no room for the box's type,
7 gave up waiting, 8 client too old, 10 the create, the park or the delete was turned down, 11
nobody confirmed the park or the delete in time.
`run` exits with the command's own code, and with one of these for its own failures, 9 for any
other, 127 with no taskman on the box's PATH, or 255 when the connection to the box failed or ended";

/// Exit codes, one for each failure a script may act on; anything else exits `FAILED`. They're the
/// client's interface: `USAGE` lists them.
pub mod exit {
    pub const FAILED: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const NOT_LOGGED_IN: i32 = 3;
    /// The box is stopped, parked or being parked, or there's none.
    pub const BOX_STOPPED: i32 = 4;
    /// The month's cap is reached or the plan's hours are used, or a start waits on a plan or a
    /// payment.
    pub const CAP_REACHED: i32 = 5;
    pub const NO_CAPACITY: i32 = 6;
    pub const TIMED_OUT: i32 = 7;
    pub const TOO_OLD: i32 = 8;
    /// A failure of `run`'s with no code here, as 1 is the code of a command it ran.
    pub const NOT_RUN: i32 = 9;
    /// Someone said no: to creating or parking the box, or on the page that confirms its park or
    /// delete.
    pub const DECLINED: i32 = 10;
    /// The park's or the delete's request lapsed with nobody confirming it.
    pub const NOT_CONFIRMED: i32 = 11;
    /// The box's shell found no taskman for `run`, as shells say it.
    pub const NOT_FOUND: i32 = 127;
    /// The connection `run` had to the box failed or ended, as ssh says it.
    pub const LOST: i32 = 255;
}

/// Why a command failed: the message for stderr and the exit code.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

impl Failure {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new(exit::FAILED, message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::new(exit::FAILED, message)
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().take_while(|a| *a != "--").any(|a| a == "-h" || a == "--help") {
        cli::out!("{USAGE}");
        return 0;
    }
    match remote(args) {
        Ok(code) => code,
        Err(f) => {
            // To a terminal that may have gone, so a failed write is no failure. A message may
            // quote the service's own text.
            use std::io::Write;
            let message = untrusted::clean(&f.message);
            let _ = writeln!(std::io::stderr(), "taskman remote: {message}");
            f.code
        }
    }
}

const RUN_HOW: &str = "put -- before the command for your box, like `taskman remote run -- status`";

fn remote(args: &[String]) -> Result<i32, Failure> {
    let mut lex = Lexer::new(args, USAGE);
    let command = match lex.next().map_err(usage)? {
        None => None,
        Some(Arg::Word(w)) => Some(w),
        Some(Arg::Option(_)) => return Err(usage(lex.unknown())),
    };
    match command {
        Some("login") => {
            let (mut name, mut url) = (None, None);
            while let Some(arg) = lex.next().map_err(usage)? {
                match arg {
                    Arg::Option("--name") => name = Some(lex.value().map_err(usage)?),
                    Arg::Option("--url") => url = Some(lex.value().map_err(usage)?),
                    other => return Err(unexpected(&lex, &other)),
                }
            }
            if let Some(name) = name {
                login::check_name(name)?;
            }
            let (config, dir) = (store::load_config()?, auth::dir());
            let ask = &mut |question: &str| {
                ask_line(question).map_or(address::Typed::NoTerminal, address::Typed::Line)
            };
            let chosen = address::choose(&config, url, &dir, run::by_agent(), ask)?;
            if !chosen.logged_in {
                let service = &chosen.service;
                let pause = &mut |d| std::thread::sleep(d);
                login::login(&client::Client::to(service), service, &dir, name, pause)
                    .map_err(|f| chosen.not_saved(f))?;
            }
            chosen.save()?;
            Ok(0)
        }
        Some("logout") => {
            no_more(&mut lex)?;
            // Logged out here with no service to tell, or config.json unreadable: the tokens and
            // key go all the same.
            let client = store::load_config()
                .map_err(Failure::from)
                .and_then(|config| base_url(&config))
                .map(|service| client::Client::to(&service));
            login::logout(client.as_ref(), &auth::dir())
        }
        Some("status") => {
            let mut json = false;
            while let Some(arg) = lex.next().map_err(usage)? {
                match arg {
                    Arg::Option("--json") => json = true,
                    other => return Err(unexpected(&lex, &other)),
                }
            }
            let service = base_url(&store::load_config()?)?;
            status::status(&client::Client::to(&service), &auth::dir(), json)
        }
        Some("attach") => {
            no_more(&mut lex)?;
            let service = base_url(&store::load_config()?)?;
            attach::attach(&client::Client::to(&service), &auth::dir(), None)
        }
        Some("run") => {
            // As typed, not through the lexer: what follows the -- is the command's own.
            let [_, dashes, command @ ..] = args else { return Err(usage(RUN_HOW.into())) };
            if args[0] != "run" || dashes != "--" {
                return Err(usage(RUN_HOW.into()));
            }
            run_on_box(command).map_err(run::own)
        }
        Some("update") => {
            let mut asked = update::Asked { agent: run::by_agent(), ..Default::default() };
            while let Some(arg) = lex.next().map_err(usage)? {
                match arg {
                    Arg::Option("--restart") => asked.restart = true,
                    Arg::Option("--breaking") => asked.breaking = true,
                    other => return Err(unexpected(&lex, &other)),
                }
            }
            asked.allowed()?;
            asked.terminal = terminal();
            let service = base_url(&store::load_config()?)?;
            let latest = &mut || crate::update::latest_release(update::LOOKUP);
            update::update(&client::Client::to(&service), &auth::dir(), &asked, latest, &mut ask)
        }
        Some("ssh-config") => {
            no_more(&mut lex)?;
            let service = base_url(&store::load_config()?)?;
            ssh_config::ssh_config(&client::Client::to(&service), &auth::dir(), run::by_agent())
        }
        Some("stop") => {
            no_more(&mut lex)?;
            let service = base_url(&store::load_config()?)?;
            let pause = &mut |d| std::thread::sleep(d);
            stop::stop(&client::Client::to(&service), &auth::dir(), operation::LIMIT, pause)
        }
        Some("park") => {
            no_more(&mut lex)?;
            park::allowed(run::by_agent())?;
            let service = base_url(&store::load_config()?)?;
            let (client, dir) = (client::Client::to(&service), auth::dir());
            let pause = &mut |d| std::thread::sleep(d);
            let at_work = &mut |s: &auth::Session| update::at_work(s, &dir);
            park::park(&client, &service, &dir, park::LIMITS, pause, at_work, &mut ask)
        }
        Some("delete") => {
            no_more(&mut lex)?;
            let service = base_url(&store::load_config()?)?;
            let pause = &mut |d| std::thread::sleep(d);
            let client = client::Client::to(&service);
            delete::delete(&client, &service, &auth::dir(), delete::LIMITS, pause)
        }
        Some("up") => {
            let mut up = up::Up { type_id: None, attach: true, create: false };
            let mut input = true;
            while let Some(arg) = lex.next().map_err(usage)? {
                match arg {
                    Arg::Option("--type") => {
                        let id = lex.value().map_err(usage)?;
                        if !api::usable_id(id) {
                            return Err(usage(format!(
                                "--type takes a box type's id, such as the one `up` offers, not \
                                 {}",
                                untrusted::line(id)
                            )));
                        }
                        up.type_id = Some(id.to_string());
                    }
                    Arg::Option("--create") => up.create = true,
                    Arg::Option("--no-attach") => up.attach = false,
                    Arg::Option("--no-input") => input = false,
                    other => return Err(unexpected(&lex, &other)),
                }
            }
            let service = base_url(&store::load_config()?)?;
            let pause = &mut |d| std::thread::sleep(d);
            let offer =
                &mut |_: &api::BoxType, question: &str| input && ask(question) == Some(true);
            let confirm = &mut |question: &str| if input { ask(question) } else { None };
            let client = client::Client::to(&service);
            up::up(&client, &auth::dir(), up, up::LIMITS, pause, offer, confirm)
        }
        Some(c) => Err(usage(format!("unknown command {}\n\n{USAGE}", untrusted::line(c)))),
        None => {
            let service = base_url(&store::load_config()?)?;
            status::summary(&client::Client::to(&service), &auth::dir())
        }
    }
}

/// `taskman remote run -- ARGS`, its arguments checked before anything is read or asked.
fn run_on_box(args: &[String]) -> Result<i32, Failure> {
    let command = run::OnBox::read(args, run::by_agent())?;
    let service = base_url(&store::load_config()?)?;
    run::run(&client::Client::to(&service), &auth::dir(), &command)
}

fn usage(message: String) -> Failure {
    Failure::new(exit::USAGE, message)
}

/// Asks `question` on the terminal: whether the answer was yes. None when there's no terminal to
/// ask on, as for a script.
pub fn ask(question: &str) -> Option<bool> {
    ask_line(question).map(|answer| says_yes(&answer))
}

/// Whether there's a terminal to ask on (`ask_line`).
pub fn terminal() -> bool {
    use std::io::IsTerminal;
    !cfg!(test) && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Asks `question` on the terminal: the line typed, with its line end if it was ended with Enter,
/// and empty when it couldn't be read. None when there's no terminal to ask on, and always in unit
/// tests: `cargo test` leaves them the terminal it's run in, where a question would wait, unseen,
/// and Enter answer it.
fn ask_line(question: &str) -> Option<String> {
    use std::io::{BufRead, Write};
    if !terminal() {
        return None;
    }
    eprint!("{question}");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    let read = std::io::stdin().lock().read_line(&mut answer);
    if read.is_err() {
        answer.clear();
    }
    // The cursor is still on the question's line, where the next message would start.
    if !answer.ends_with('\n') {
        eprintln!();
    }
    Some(answer)
}

/// Whether `line`, as read at a question, is a yes. Only a line ended with Enter is an answer: what
/// was typed before the end of input (ctrl+d) is someone getting out.
fn says_yes(line: &str) -> bool {
    line.ends_with('\n') && matches!(line.trim(), "y" | "Y" | "yes" | "Yes")
}

/// The error for an argument the command doesn't take.
fn unexpected(lex: &Lexer, arg: &Arg) -> Failure {
    match arg {
        Arg::Option(_) => usage(lex.unknown()),
        Arg::Word(w) => usage(format!("unexpected {}\n\n{USAGE}", untrusted::line(w))),
    }
}

/// Refuses any argument left: the command takes none.
fn no_more(lex: &mut Lexer) -> Result<(), Failure> {
    match lex.next().map_err(usage)? {
        Some(arg) => Err(unexpected(lex, &arg)),
        None => Ok(()),
    }
}

/// The service `remote_url` names.
#[derive(Debug, PartialEq)]
pub struct Service {
    /// Its address, without a trailing `/`; `localhost` as 127.0.0.1.
    pub url: String,
    /// `remote_url` named `localhost`, for messages: a server listening only on IPv6's loopback
    /// doesn't answer at 127.0.0.1.
    pub localhost: bool,
}

impl Service {
    /// Where a browser can open a page of the service's, as a message says it: only on this PC,
    /// for one that runs here.
    pub fn opens(&self) -> &'static str {
        if on_this_pc(&self.url) { "on this PC" } else { "on any device" }
    }
}

/// Whether the service at `url` runs on this PC.
fn on_this_pc(url: &str) -> bool {
    let host = client::host(url);
    let number = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    let host = host.rsplit_once(':').filter(|(_, p)| number(p)).map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// `config`'s `remote_url`, as written; none when it's missing or empty.
fn set_url(config: &store::Config) -> Option<&str> {
    config.remote_url.as_deref().map(str::trim).filter(|u| !u.is_empty())
}

/// The service config.json's `remote_url` names.
pub fn base_url(config: &store::Config) -> Result<Service, Failure> {
    let Some(url) = set_url(config) else {
        return Err(format!("no service is set{}", auth::LOG_IN).into());
    };
    checked("remote_url", url).map_err(Failure::from)
}

/// `url` if it's one the client may send a token to: https, or plain http to this machine only (a
/// local test server). Decided on the parsed URL, so nothing before an `@` passes for the host: a
/// URL with a user name is refused outright, as it would be sent as a password. `what` is what gave
/// it, for the message.
fn checked(what: &str, url: &str) -> Result<Service, String> {
    let refused = || {
        format!(
            "{what} must be an https:// address, or http:// to this machine (127.0.0.1, \
             localhost or [::1]), with no user name, query or fragment: {}",
            untrusted::line(url)
        )
    };
    let uri: ureq::http::Uri = url.parse().map_err(|_| refused())?;
    let scheme = uri.scheme_str().unwrap_or_default().to_ascii_lowercase();
    let authority = uri.authority().ok_or_else(refused)?;
    let host = authority.host().to_ascii_lowercase();
    let port = authority.port_u16().map(|p| format!(":{p}")).unwrap_or_default();
    // The authority must be the host and a numeric port, nothing else: no user name, and no port
    // that isn't one, which the parser would otherwise leave out.
    if !authority.as_str().eq_ignore_ascii_case(&format!("{host}{port}"))
        || host.is_empty()
        || uri.query().is_some()
        || url.contains('#')
    {
        return Err(refused());
    }
    let allowed = match scheme.as_str() {
        "https" => true,
        "http" => matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]"),
        _ => false,
    };
    if !allowed {
        return Err(refused());
    }
    // `localhost` is 127.0.0.1, never looked up: a search domain could otherwise answer for it
    // with another host, which would get the token over plain http.
    let localhost = scheme == "http" && host == "localhost";
    let host = if localhost { "127.0.0.1".into() } else { host };
    let url = format!("{scheme}://{host}{port}{}", uri.path().trim_end_matches('/'));
    Ok(Service { url, localhost })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(ToString::to_string).collect()
    }

    fn checked_url(u: &str) -> Result<Service, String> {
        checked("remote_url", u)
    }

    fn url(u: &str) -> Result<String, String> {
        checked_url(u).map(|s| s.url)
    }

    #[test]
    fn only_a_line_ended_with_enter_is_a_yes() {
        for yes in ["y\n", "Y\n", "yes\n", " Yes \r\n"] {
            assert!(says_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "y", "yes", "n\n", "yep\n", "y y\n"] {
            assert!(!says_yes(no), "{no:?}");
        }
    }

    #[test]
    fn a_folder_of_the_users_own_by_the_clients_name_is_told_apart() {
        let dir = auth::dir();
        assert!(!folder_is_anothers(), "none there");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!folder_is_anothers(), "empty");
        // The tokens' file and the config's go by names that could be anyone's.
        for f in ["notes.md", "remote", "ssh_config"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert!(folder_is_anothers());
        // The client's once it's set up, or has been.
        let config = store::Config {
            remote_url: Some("https://api.example.com".into()),
            ..store::Config::default()
        };
        store::save_config(&config).unwrap();
        assert!(!folder_is_anothers());
        std::fs::write(store::config_path(), "not json").unwrap();
        assert!(!folder_is_anothers());
        std::fs::remove_file(store::config_path()).unwrap();
        assert!(folder_is_anothers());
        for f in ["login.json", "login.lock", "refresh.lock", "id_ed25519"] {
            std::fs::write(dir.join(f), "x").unwrap();
            assert!(!folder_is_anothers(), "{f}");
            std::fs::remove_file(dir.join(f)).unwrap();
        }
    }

    #[test]
    fn takes_https_or_this_machine_only() {
        assert_eq!(url("https://api.example.com/").unwrap(), "https://api.example.com");
        assert_eq!(url("http://127.0.0.1:4010").unwrap(), "http://127.0.0.1:4010");
        // Never looked up: this machine, whatever DNS says.
        assert_eq!(url("http://localhost").unwrap(), "http://127.0.0.1");
        assert!(checked_url("http://localhost:4010").unwrap().localhost);
        assert!(!checked_url("http://127.0.0.1:4010").unwrap().localhost);
        assert!(!checked_url("https://localhost").unwrap().localhost);
        assert_eq!(url("http://[::1]:8080/").unwrap(), "http://[::1]:8080");
        assert_eq!(url("HTTPS://API.example.com").unwrap(), "https://api.example.com");
        assert_eq!(url("http://LOCALHOST:4010").unwrap(), "http://127.0.0.1:4010");
        assert_eq!(url("https://localhost").unwrap(), "https://localhost");
        assert_eq!(url("https://example.com/api/").unwrap(), "https://example.com/api");
        for bad in [
            // What comes before an `@` is a user name, not the host.
            "http://127.0.0.1:80@evil.example",
            "http://127.0.0.1:@evil.example",
            "http://localhost:x@evil.example",
            "http://[::1]:1@evil.example",
            "http://127.0.0.1@evil.example",
            "https://user:password@api.example.com",
            "https://@",
            "https:///x",
            "https://api.example.com/?a",
            "https://api.example.com/#a",
            "http://localhost:x",
            "http://api.example.com",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com:80",
            "ftp://example.com",
            "https://",
            "api.example.com",
            "https://a b",
        ] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_unset_url_points_to_login() {
        let config: store::Config = serde_json::from_str("{}").unwrap();
        let e = base_url(&config).unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert_eq!(e.message, "no service is set: run `taskman remote login`");
        let config: store::Config =
            serde_json::from_str(r#"{"remote_url": " https://api.example.com/ "}"#).unwrap();
        assert_eq!(base_url(&config).unwrap().url, "https://api.example.com");
    }

    #[test]
    fn unknown_commands_and_options_are_usage_errors() {
        assert_eq!(remote(&args(&["nope"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["--nope"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["up", "--bogus"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["status", "extra"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["login", "--bogus"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["login", "--name"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["login", "laptop"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["logout", "now"])).unwrap_err().code, exit::USAGE);
        // Known ones get as far as the service's address, which a unit test's config doesn't set.
        assert_eq!(remote(&args(&["status", "--yaml"])).unwrap_err().code, exit::USAGE);
        assert_eq!(remote(&args(&["up", "--type"])).unwrap_err().code, exit::USAGE);
        let e = remote(&args(&["up", "--type", "../x"])).unwrap_err();
        assert_eq!(e.code, exit::USAGE, "{}", e.message);
        assert!(e.message.contains("--type takes a box type's id"), "{}", e.message);
        // `login` too: no question is put to the terminal the tests run in (`ask_line`).
        for c in ["up", "login", "status"] {
            let e = remote(&args(&[c])).unwrap_err();
            assert_eq!(e.code, exit::FAILED, "{c}");
            assert!(e.message.contains("no service is set"), "{c}: {}", e.message);
        }
        assert!(remote(&[]).unwrap_err().message.contains("no service is set"));
        // But a logout needs none: what's on this PC goes all the same.
        assert_eq!(remote(&args(&["logout"])), Ok(0));
    }
}
