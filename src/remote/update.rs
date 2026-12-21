//! `taskman remote update`: the latest release on the running box, installed by the box's own
//! `taskman update`, then its taskman restarted if it runs an older one. Everything is done over
//! ssh with what every release with the background service has, so a box from before this command
//! works. Like `run`, it never starts the box and never moves its deadline.

use super::Failure;
use super::attach;
use super::auth::Session;
use super::client::Client;
use super::run::{Asks, left_alone, shell_line};
use super::ssh::{self, Target};
use super::status::session;
use super::up::Confirm;
use super::{exit, usage};
use crate::cli::out;
use crate::update::{REPO_URL, how_checked, newer, parse, same_minor};
use crate::{add, proc, untrusted, util};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

const ASKS: Asks = Asks { needs: attach::UPDATE, undone: "nothing was sent to your box" };

/// How long this PC may take to look up the latest release.
pub const LOOKUP: Duration = Duration::from_secs(30);

/// How long a look at the box may take, and the box's own update: its downloads and gh's check.
const LOOK_LIMIT: Duration = Duration::from_secs(30);
const INSTALL_LIMIT: Duration = Duration::from_secs(600);

/// How long the sessions' states are waited for: `status` asks the trackers and GitHub too.
const STATES_LIMIT: Duration = Duration::from_secs(20);

/// How long the restart may take: a stop is cut off at 45 seconds, and the start follows.
const RESTART_LIMIT: Duration = Duration::from_secs(90);

/// How long a service that has just started gets to have its taskman say it runs.
const COMES_UP: Duration = Duration::from_secs(10);

/// How long between two looks at a box that's restarting.
const APART: Duration = Duration::from_secs(1);

/// What each line of `LOOK`'s starts with, as a login file there may print lines of its own.
const MARK: &str = "taskman-box ";

/// Says which taskman the box has and which one runs. No command says the second, so it's read
/// from the running taskman's `alive` file (`add::who_runs`), with the name of the process it
/// gives: a pid left by one that was killed may be another program's by now.
const LOOK: &str = r#"say() { printf 'taskman-box %s\n' "$*"; }
command -v taskman >/dev/null || exit 127
say "installed $(taskman --version)"
say "unit $(systemctl --user show taskman.service -p ActiveState | sed -n 's/^ActiveState=//p')"
d=${XDG_STATE_HOME:-}
case $d in /*) ;; *) d=$HOME/.local/state ;; esac
a=$(tr -d '\n' <"$d/taskman/inbox/alive") || exit 0
p=$(printf '%s\n' "$a" | sed -n 's/.*"pid":\([0-9][0-9]*\).*/\1/p')
[ -n "$p" ] || exit 0
say "process $(cat "/proc/$p/comm")"
say "alive $a""#;

const INSTALL: &str = "exec taskman update";
const STATES: &str = "exec taskman status --all-projects --json";
const SERVICE: &str = "exec taskman service status";

/// systemd's own restart, which has taskman save and quit first and goes on if this connection
/// drops. `try-restart` leaves a service that was stopped as it is. Starts by hand count towards
/// the unit's start limit, and one it refused would leave taskman stopped, so the count is reset.
const RESTART: &str = "systemctl --user reset-failed taskman.service; \
exec systemctl --user try-restart taskman.service";

const MAY_HAVE: &str = "It may have carried on at your box. Running `taskman remote update` again \
is safe: it looks at what's there first.";

/// The most shown of a line of the box's own.
const LINE: usize = 300;

/// What the command was asked, and by whom.
#[derive(Default)]
pub struct Asked {
    /// Restart without asking.
    pub restart: bool,
    /// Install a release with breaking changes without asking.
    pub breaking: bool,
    /// An agent runs it (`run::by_agent`).
    pub agent: bool,
    /// There's a terminal to ask on.
    pub terminal: bool,
}

impl Asked {
    /// Refuses an agent what only the user decides, before anything is read or sent.
    pub fn allowed(&self) -> Result<(), Failure> {
        if self.agent && (self.restart || self.breaking) {
            return Err(usage(
                "an agent can't use --restart or --breaking: a restart stops the sessions on the \
                 box, and a release can have breaking changes, so the user runs `taskman remote \
                 update` in a terminal of their own"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// What a look at the box found.
#[derive(Debug, PartialEq)]
struct Look {
    /// The version its `taskman` is, as a tag.
    installed: String,
    /// The background service's state, in systemd's words.
    unit: String,
    /// The version that runs, as a tag, and its process; none when it can't be told.
    running: Option<(String, u32)>,
}

impl Look {
    fn read(text: &str) -> Option<Self> {
        let said = |what: &str| {
            let line = |l: &str| Some(l.strip_prefix(MARK)?.strip_prefix(what)?.trim().to_string());
            text.lines().find_map(line)
        };
        let tag = |v: &str| parse(v).map(|(a, b, c)| format!("v{a}.{b}.{c}"));
        let taskmans = said("process ").is_some_and(|p| p == "taskman");
        let running = said("alive ").filter(|_| taskmans).and_then(|a| add::who_runs(&a));
        Some(Self {
            installed: tag(said("installed ")?.strip_prefix("taskman ")?)?,
            unit: said("unit ").unwrap_or_default(),
            running: running.and_then(|(v, pid)| Some((tag(&v)?, pid))),
        })
    }

    /// The service is on its way up or down.
    fn changing(&self) -> bool {
        matches!(self.unit.as_str(), "activating" | "deactivating")
    }

    fn active(&self) -> bool {
        self.unit == "active"
    }
}

/// The running box, reached over ssh.
struct There<'a> {
    session: &'a Session<'a>,
    config: PathBuf,
}

impl<'a> There<'a> {
    fn reach(session: &'a Session<'a>, dir: &Path, asks: &Asks) -> Result<Self, Failure> {
        let c = left_alone(session, dir, asks)?;
        let config = ssh::write(dir, &Target::read(&c)?, ssh::RUN)?;
        Ok(Self { session, config })
    }

    /// Runs `script` there for at most `limit`. `may_have` is what's said should the connection,
    /// or this command, end first; "" for a script that changes nothing.
    fn call(
        &self,
        script: &str,
        limit: Duration,
        may_have: &'static str,
    ) -> Result<Output, Failure> {
        let mut cmd = ssh::no_terminal(&self.config, &shell_line(script, &[]));
        proc::say_if_ended(may_have);
        let out = proc::run(&mut cmd, limit);
        proc::say_if_ended("");
        let lost = |code, why: String| {
            Failure::new(code, format!("{why}. {may_have}").trim_end().to_string())
        };
        match out {
            Ok(out) if !matches!(out.status.code(), None | Some(exit::LOST)) => Ok(out),
            Ok(out) => {
                let why = because(&out.stderr);
                let ended = "the connection to your box ended, or couldn't be made";
                Err(lost(exit::FAILED, format!("{ended}{why}")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                let why = format!("your box didn't answer within {} seconds", limit.as_secs());
                Err(lost(exit::TIMED_OUT, why))
            }
            Err(e) => Err(ssh::not_started(&e)),
        }
    }

    fn look(&self) -> Result<Look, Failure> {
        let out = self.call(LOOK, LOOK_LIMIT, "")?;
        if out.status.code() == Some(exit::NOT_FOUND) {
            return Err("taskman isn't on your box's PATH, so there's nothing to update".into());
        }
        Look::read(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
            let why = because(&out.stderr);
            Failure::from(format!("your box didn't say which taskman it has{why}"))
        })
    }

    /// Looks until `done`, for at most `limit`: the last look.
    fn look_until(&self, limit: Duration, done: impl Fn(&Look) -> bool) -> Result<Look, Failure> {
        let until = Instant::now() + limit;
        loop {
            let look = self.look()?;
            if done(&look) || Instant::now() >= until {
                return Ok(look);
            }
            self.session.client.wait(APART);
        }
    }

    /// A look at a box that isn't between two states, as one restarting is.
    fn settled(&self) -> Result<Look, Failure> {
        let look = self.look_until(RESTART_LIMIT, |l| !l.changing())?;
        if look.active() && look.running.is_none() {
            return self.look_until(COMES_UP, |l| l.running.is_some());
        }
        Ok(look)
    }

    /// The box's own update: what it has afterwards. Of its words only how it checked the release
    /// is passed on, as the last ones say how to restart by hand, or why it failed.
    fn install(&self, had: &str) -> Result<Look, Failure> {
        let out = self.call(INSTALL, INSTALL_LIMIT, MAY_HAVE)?;
        if !out.status.success() {
            return Err(Failure::from(format!(
                "the update failed on your box, which still has {had}{}",
                because(&out.stderr)
            )));
        }
        for line in how_checked(&String::from_utf8_lossy(&out.stdout)).take(3) {
            out!("Your box says: {}", util::truncate(&untrusted::line(line), LINE));
        }
        self.settled()
    }

    /// The sessions a restart would take work from; none when it can't be told.
    fn busy(&self) -> Option<Vec<String>> {
        // It exits 1 when a tracker didn't answer, with the sessions' states all the same.
        let out = self.call(STATES, STATES_LIMIT, "").ok()?;
        busy(&String::from_utf8_lossy(&out.stdout))
    }

    /// Restarts the taskman `look` found, whose process is `pid`, and checks that what the box has
    /// installed runs then.
    fn restart(&self, look: &Look, pid: u32) -> Result<(), Failure> {
        let installed = &look.installed;
        out!(
            "Restarting taskman on your box. Anyone attached is disconnected: `taskman remote \
             attach` goes back in."
        );
        let asked = self.call(RESTART, RESTART_LIMIT, MAY_HAVE);
        let until = Instant::now() + RESTART_LIMIT;
        let (last, code) = loop {
            let look = self.look();
            let up = |l: &Look| !l.changing() && l.running.as_ref().is_some_and(|r| r.1 != pid);
            // Refused by systemd, or down once it's done, it won't come by itself.
            let over = match (&asked, &look) {
                (Ok(out), Ok(l)) => !out.status.success() || !l.active() && !l.changing(),
                _ => false,
            };
            if look.as_ref().is_ok_and(up) || over {
                break (look, exit::FAILED);
            }
            if Instant::now() >= until {
                break (look, exit::TIMED_OUT);
            }
            self.session.client.wait(APART);
        };
        let why = match &asked {
            Ok(out) if !out.status.success() => because(&out.stderr),
            Ok(_) => String::new(),
            Err(e) => format!(": {}", e.message),
        };
        let runs = match last.as_ref().map(|l| &l.running) {
            Ok(Some((v, p))) if *p != pid && v == installed => {
                out!("Your box runs taskman {installed} now.");
                return Ok(());
            }
            Ok(Some((v, p))) if *p == pid => {
                format!("taskman wasn't restarted, and still runs {v} on your box")
            }
            Ok(Some((v, _))) => {
                format!("taskman was restarted on your box, but runs {v}, not {installed}")
            }
            Ok(None) => {
                let said = self.call(SERVICE, LOOK_LIMIT, "").map(|o| first_line(&o.stdout));
                let said = said.ok().filter(|s| !s.is_empty());
                let said = said.map(|s| format!(" (its service: {s})")).unwrap_or_default();
                format!("taskman isn't running after the restart, or doesn't say so{said}")
            }
            Err(e) => {
                format!("can't tell whether taskman runs after the restart: {}", e.message)
            }
        };
        let how = "`taskman remote attach` goes in, and starts taskman if it isn't running; \
                   `taskman remote update` tries again";
        Err(Failure::new(code, format!("{runs}{why}. {how}")))
    }
}

/// The sessions at work on the running box, for a park, which ends them; none when it can't say.
pub fn at_work(session: &Session, dir: &Path) -> Result<Option<Vec<String>>, Failure> {
    let asks = Asks { needs: attach::PARK, undone: "your box wasn't asked about its sessions" };
    Ok(There::reach(session, dir, &asks)?.busy())
}

/// Updates the running box's taskman. `latest` looks up the latest release from this PC, as an
/// older box can't say what it would install.
pub fn update(
    client: &Client,
    dir: &Path,
    asked: &Asked,
    latest: &mut dyn FnMut() -> Result<String, String>,
    confirm: Confirm,
) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    let mut there = There::reach(&session, dir, &ASKS)?;
    let mut look = there.settled()?;
    match &look.running {
        Some((v, _)) if *v != look.installed => {
            out!("Your box has taskman {}, and still runs {v}.", look.installed);
        }
        Some((v, _)) => out!("Your box runs taskman {v}."),
        None => out!("Your box has taskman {}.", look.installed),
    }
    let latest = latest();
    let had = look.installed.clone();
    let pending = look.running.as_ref().is_some_and(|(v, _)| newer(&had, v));
    let mut yes = asked.breaking;
    if latest.as_ref().is_ok_and(|l| !newer(l, &had)) {
        out!("{had} is the latest release: nothing to install.");
    } else if agreed(&had, &latest, asked, pending, confirm)? {
        // A question may have stood for longer than the certificate lasts.
        there = There::reach(&session, dir, &ASKS)?;
        out!("Installing the latest release on your box...");
        look = there.install(&had)?;
        // Only to what was asked about: the box may have found a newer release than this PC did.
        yes |= look.installed != had
            && latest
                .as_ref()
                .map_or(true, |l| !same_minor(l, &had) && same_minor(l, &look.installed));
        match &latest {
            _ if look.installed != had => out!("Installed {}.", look.installed),
            Err(_) => out!("{had} is the latest release: nothing to install."),
            Ok(l) => {
                return Err(Failure::from(format!(
                    "the update on your box ended well, but `taskman` there is still {had}, not \
                     {l}: is there another copy ahead of it on its PATH?"
                )));
            }
        }
    } else if pending {
        out!("Not installed. A restart starts {had}, which your box has already.");
    } else {
        out!("Not installed: your box still has {had}.");
    }
    let installed = &look.installed;
    if let Some((running, _)) = look.running.as_ref().filter(|(v, _)| !newer(installed, v)) {
        out!("Your box runs {running}: nothing to restart.");
        return Ok(0);
    }
    let Some((running, pid)) = look.running.clone().filter(|_| look.active()) else {
        if look.running.is_none() && !look.active() {
            out!("taskman isn't running on your box: `taskman remote attach` starts {installed}.");
            return Ok(0);
        }
        out!(
            "taskman on your box can't be restarted from here: it isn't its background service's, \
             or doesn't say which version it is. If it's older than {installed}, quit it there and \
             start it again."
        );
        return Ok(i32::from(asked.restart));
    };
    // One nobody said yes to, as one installed by hand there: the restart brings its changes.
    let breaks = !yes && !same_minor(installed, &running);
    if !asked.restart || breaks {
        if asked.agent || !asked.terminal {
            let how = match (asked.agent, breaks) {
                (true, _) => {
                    "a restart stops its sessions, so it's for the user, who runs `taskman remote \
                     update` in a terminal of their own"
                }
                (_, true) => {
                    "the installed one has breaking changes, so `taskman remote update` in a \
                     terminal asks, or --restart and --breaking do it without one"
                }
                _ => "`taskman remote update` in a terminal restarts it, or --restart without one",
            };
            out!("Your box still runs {running} until it's restarted: {how}.");
            return Ok(i32::from(asked.restart));
        }
        let breaks = breaks.then(|| breaking(installed));
        if let Some(question) = question(there.busy().as_deref(), breaks.as_deref()) {
            if confirm(&question) != Some(true) {
                out!("Not restarted: your box still runs {running}.");
                return Ok(0);
            }
            // As above; and it may have been restarted meanwhile.
            there = There::reach(&session, dir, &ASKS)?;
            look = there.settled()?;
            if look.running.as_ref().is_none_or(|(_, p)| *p != pid) {
                out!("taskman was stopped or restarted on your box meanwhile: left as it is.");
                return Ok(0);
            }
        }
    }
    there.restart(&look, pid)?;
    Ok(0)
}

fn breaking(tag: &str) -> String {
    format!("{tag} has breaking changes: see its notes, {REPO_URL}/releases/tag/{tag}")
}

/// Whether to install the `latest` release over `had`: one with breaking changes, or that may have
/// them as it couldn't be looked up, only when the user says so. With nobody to ask that fails,
/// but for a `--restart` with an older taskman running than the one there (`pending`).
fn agreed(
    had: &str,
    latest: &Result<String, String>,
    asked: &Asked,
    pending: bool,
    confirm: Confirm,
) -> Result<bool, Failure> {
    let why = match latest {
        Ok(l) if same_minor(l, had) => return Ok(true),
        Ok(l) => breaking(l),
        Err(e) => format!("{e}, so taskman can't tell whether it has breaking changes"),
    };
    if asked.breaking {
        return Ok(true);
    }
    if asked.agent {
        return Err(Failure::from(format!(
            "{why}. Nothing was installed: whether to is the user's to say, who runs `taskman \
             remote update` in a terminal of their own"
        )));
    }
    let question = format!("{}.\nInstall it on your box? [y/N] ", untrusted::line(&why));
    match confirm(&question) {
        Some(yes) => Ok(yes),
        None if asked.restart && pending => {
            out!("{why}. Only --breaking installs it with no terminal to ask on.");
            Ok(false)
        }
        None => Err(Failure::from(format!(
            "{why}. Nothing was installed, as there's no terminal to ask on: --breaking installs it"
        ))),
    }
}

/// Which sessions the box says are at work.
pub fn who(busy: Option<&[String]>) -> String {
    match busy {
        Some([]) => "No session on your box is working, by what it says.".into(),
        Some(busy) => format!("On your box, {}.", busy.join(", ")),
        None => "Your box couldn't say which of its sessions are working.".into(),
    }
}

/// What to ask before a restart with these sessions `busy`, to a version with breaking changes when
/// `breaks` says so; none when there's nothing to ask.
fn question(busy: Option<&[String]>, breaks: Option<&str>) -> Option<String> {
    if breaks.is_none() && busy.is_some_and(<[String]>::is_empty) {
        return None;
    }
    let who = who(busy);
    let breaks = breaks.map(|b| format!("The restart starts a new version: {b}.\n"));
    Some(format!(
        "{}{who}\nA restart stops every session and its background tasks. A turn that's cut off \
         isn't carried on, and a question on screen is lost: the conversation is back at its \
         prompt once you select it.\n\
         Restart taskman there now? [y/N] ",
        breaks.unwrap_or_default()
    ))
}

/// The sessions `taskman status --all-projects --json` says a restart would take work from, each as
/// "ENG-52 (acme) is working"; none when `text` doesn't say of all of them.
fn busy(text: &str) -> Option<Vec<String>> {
    // After what a login file there may have printed.
    let start = if text.starts_with('{') { 0 } else { text.find("\n{")? };
    let all: serde_json::Value = serde_json::from_str(&text[start..]).ok()?;
    let list = |v: &serde_json::Value, name: &str| v.get(name)?.as_array().cloned();
    let mut busy = Vec::new();
    if !list(&all, "failed_projects")?.is_empty() {
        return None;
    }
    for p in list(&all, "projects")? {
        if !list(&p, "failed")?.is_empty() {
            return None;
        }
        let tickets =
            list(&p, "tickets")?.into_iter().map(|t| (t["key"].clone(), t["session"].clone()));
        let agents =
            list(&p, "agents")?.into_iter().map(|a| (a["name"].clone(), a["state"].clone()));
        for (name, session) in tickets.chain(agents) {
            // Its turn may be over with subagents still at work. An older taskman doesn't say.
            let background = session["background"].as_u64().unwrap_or(0);
            let does = match (session["state"].as_str()?, background) {
                ("working", _) => "is working".to_string(),
                ("needs you", _) => "needs you".to_string(),
                (_, 0) => continue,
                (_, 1) => "has a background task".to_string(),
                (_, n) => format!("has {n} background tasks"),
            };
            let line = |v: &serde_json::Value| Some(untrusted::line(v.as_str()?));
            busy.push(format!("{} ({}) {does}", line(&name)?, line(&p["project"])?));
        }
    }
    Some(busy)
}

/// What the box said on its error output, cleaned, to end a message with; "" for nothing.
fn because(stderr: &[u8]) -> String {
    let said = untrusted::clean(&String::from_utf8_lossy(stderr));
    match said.trim() {
        "" => String::new(),
        said => format!(": {said}"),
    }
}

fn first_line(said: &[u8]) -> String {
    untrusted::line(String::from_utf8_lossy(said).trim().lines().next().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn looked(process: &str, alive: &str) -> String {
        format!(
            "Welcome back\ntaskman-box installed taskman 0.1.66\ntaskman-box unit active\n\
             taskman-box process {process}\ntaskman-box alive {alive}\n"
        )
    }

    #[test]
    fn reads_what_the_box_says() {
        let alive = r#"{"version":"0.1.51","inbox":9,"lock":true,"pid":77,"host":"box"}"#;
        let look = Look::read(&looked("taskman", alive)).unwrap();
        assert_eq!(look.installed, "v0.1.66");
        assert!(look.active() && !look.changing());
        assert_eq!(look.running, Some(("v0.1.51".into(), 77)));
        // Not known: another program with the pid, none with it, no pid, no file.
        for (process, alive) in [
            ("bash", alive),
            ("", alive),
            ("taskman", r#"{"version":"0.1.51","inbox":9}"#),
            ("taskman", r#"{"version":"\u001b[2J","inbox":9,"pid":77}"#),
            ("taskman", ""),
        ] {
            assert_eq!(Look::read(&looked(process, alive)).unwrap().running, None, "{alive}");
        }
        let look = Look::read("taskman-box installed taskman 0.1.66\ntaskman-box unit \n").unwrap();
        assert_eq!((look.unit.as_str(), look.running), ("", None));
        for text in ["", "taskman-box installed \n", "taskman-box installed taskman soon\n"] {
            assert_eq!(Look::read(text), None);
        }
    }

    #[test]
    fn names_the_busy_sessions_of_every_project() {
        let session = |state: &str| json!({ "state": state });
        let mut all = json!({
            "projects": [
                { "project": "acme", "failed": [], "tickets": [
                    { "key": "ENG-52", "session": session("working") },
                    { "key": "ENG-53", "session": session("your turn") },
                ], "agents": [{ "name": "lead\u{1b}[2J", "state": session("needs you") }] },
                { "project": "web", "failed": [], "agents": [],
                    "tickets": [{ "key": "ENG-52", "session": session("asleep") }] },
            ],
            "failed_projects": [], "note": "quoted",
        });
        let is = ["ENG-52 (acme) is working", "lead [2J (acme) needs you"].map(String::from);
        assert_eq!(busy(&all.to_string()), Some(is.to_vec()));
        assert_eq!(busy(&format!("Welcome {{back}}\n{all:#}\n")), Some(is.to_vec()));
        // Its turn over, with subagents still at work.
        all["projects"][0]["tickets"][1]["session"]["background"] = json!(3);
        all["projects"][1]["tickets"][0]["session"]["background"] = json!(null);
        let with = busy(&all.to_string()).unwrap();
        assert_eq!(with[1], "ENG-53 (acme) has 3 background tasks");
        assert_eq!(with.len(), 3);
        // Not all of them known.
        all["projects"][1]["failed"] = json!([{ "key": "ENG-54" }]);
        assert_eq!(busy(&all.to_string()), None);
        for text in ["", "taskman: no", "{}", r#"{"projects": [{}], "failed_projects": []}"#] {
            assert_eq!(busy(text), None, "{text}");
        }
    }

    #[test]
    fn asks_only_when_something_would_be_lost() {
        assert_eq!(question(Some(&[]), None), None);
        let one = ["ENG-52 (acme) is working".to_string()];
        let q = question(Some(&one), None).unwrap();
        assert!(q.starts_with("On your box, ENG-52 (acme) is working.\n"), "{q}");
        assert!(question(None, None).unwrap().contains("couldn't say which"));
        let q = question(Some(&[]), Some(&breaking("v0.2.0"))).unwrap();
        assert!(q.starts_with("The restart starts a new version: v0.2.0 has breaking"), "{q}");
    }
}
