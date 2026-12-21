//! `taskman remote run -- COMMAND`: one of taskman's own commands, run on the box over ssh with no
//! terminal, its output and exit code passed on. For an agent or a script here as much as for a
//! person, so it never starts the box and never moves its deadline.

use super::api::{RemoteBox, SshCertificate};
use super::attach::{self, Needs, can_attach, running, the_box};
use super::auth::Session;
use super::client::{self, Body, Client, Request};
use super::ssh::{self, Target};
use super::status::{local_at, session};
use super::{Failure, exit};
use crate::{events, proc, untrusted, util};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The commands it runs there, and no others: it isn't a way to run anything on the box.
const COMMANDS: [&str; 5] = ["status", "events", "add", "close", "wake"];

/// The longest command sent, quoted. The system caps one argument at 128 KB, and the command is
/// one to ssh here and to the shell there.
const LONGEST: usize = 100_000;

/// How long the certificate call may take, waits for a busy service included.
const CERTIFICATE_LIMIT: Duration = Duration::from_secs(90);

/// Less than this before its deadline, the box is about to stop, and the service signs nothing.
const ABOUT_TO_STOP: i64 = 60;

/// What the shell on the box runs with the arguments as `$@`.
const ONCE: &str = "exec taskman \"$@\"";

/// `ONCE` for a command that runs until it's stopped. With no terminal nothing there hears this
/// end go, so it's stopped once its ssh's input closes, which happens however this end ends. Only
/// taskman there keeps the errors' output: some bashes (macOS's 3.2 is one) say on theirs that what
/// they waited for was terminated.
const UNTIL_CLOSED: &str = "exec 3<&0 4>&2 2>/dev/null; \
taskman \"$@\" 2>&4 3<&- 4>&- </dev/null & p=$!; \
{ cat <&3 >/dev/null; kill $p; } 4>&- & w=$!; \
exec 3<&- 4>&-; wait $p; s=$?; kill $w; exit $s";

/// How many times the certificate is asked for while each answer shows the deadline moved. `up` in
/// another terminal moves it twice, its start and its attach.
const ASKS: usize = 3;

/// How long after an answer that moved the deadline the next is asked for. A deadline is in whole
/// seconds, so a service that moves it again within one would seem to have left it.
const APART: Duration = Duration::from_millis(1500);

/// How often a follow checks that its output still has a reader.
const READER_EVERY: Duration = Duration::from_millis(250);

/// How long ssh gets to end once its input has closed.
const ENDS_WITHIN: Duration = Duration::from_secs(5);

/// A command for the box.
#[derive(Debug, PartialEq)]
pub struct OnBox {
    /// What ssh sends: one line for the box's shell.
    line: String,
    /// It runs until it's stopped (`events --follow`).
    follows: bool,
    /// What it may have done on the box though this end never heard, and where to look before it's
    /// run again; none if it only reads.
    may_have: Option<&'static str>,
}

impl OnBox {
    /// `args`, a taskman command and its arguments, as it runs on the box; `by_agent` when an
    /// agent runs this, so that the box's taskman asks its user about what it would ask about
    /// had a session there run it.
    pub fn read(args: &[String], by_agent: bool) -> Result<Self, Failure> {
        let allowed = "status, events, add, close and wake";
        let Some(command) = args.first() else {
            return Err(refused(format!(
                "name the command to run on your box, like `taskman remote run -- status`: \
                 {allowed} can be"
            )));
        };
        if !COMMANDS.contains(&command.as_str()) {
            return Err(refused(format!(
                "`taskman remote run` runs only {allowed} on your box, not {}",
                untrusted::line(command)
            )));
        }
        let mut args = args.to_vec();
        if by_agent && args[0] == "add" && asks(&args) {
            // First, where it's always read as an option.
            args.insert(1, "--asked-by-agent".into());
        }
        let named = |names: [&str; 2]| args.iter().any(|a| names.contains(&a.as_str()));
        let follows = args[0] == "events" && named(["--follow", "-f"]) && !named(["--help", "-h"]);
        let may_have = match args[0].as_str() {
            _ if named(["--help", "-h"]) => None,
            "add" if has_option(&args, "--agent") => Some(
                "the agent may have been added all the same, or be waiting for a yes in taskman \
                 there, which `status` doesn't show. Look with `taskman remote run -- status` \
                 before you run it again",
            ),
            "add" if has_option(&args, "--asked-by-agent") => Some(
                "the ticket may have been created all the same, or be waiting for a yes in \
                 taskman there, which `status` doesn't show. Look in the tracker, where it can be \
                 without being open in taskman, and with `taskman remote run -- status` before \
                 you run it again",
            ),
            "add" if has_option(&args, "--new") => Some(
                "the ticket may have been created all the same. Look in the tracker, where it can \
                 be without being open in taskman, and with `taskman remote run -- status` before \
                 you run it again",
            ),
            "add" => Some(
                "the ticket may have been added all the same. Look with `taskman remote run -- \
                 status` before you run it again",
            ),
            "close" if has_option(&args, "--agent") => Some(
                "the agent may have been closed all the same. Look with `taskman remote run -- \
                 status` before you run it again",
            ),
            "close" => Some(
                "the ticket may have been closed all the same. Look with `taskman remote run -- \
                 status` before you run it again",
            ),
            "wake" => Some(
                "the session may have been woken all the same. Look with `taskman remote run -- \
                 status` before you run it again",
            ),
            _ => None,
        };
        let script = if follows { UNTIL_CLOSED } else { ONCE };
        let line = shell_line(script, &args);
        if line.len() > LONGEST {
            return Err(refused(format!(
                "that's too long to send to your box: {} KB, and {} KB is the most",
                line.len().div_ceil(1000),
                LONGEST / 1000
            )));
        }
        Ok(Self { line, follows, may_have })
    }
}

/// `script`, run on the box with `args` as `$@`: one line for the user's shell there. In a login
/// shell, for the user's PATH.
pub fn shell_line(script: &str, args: &[String]) -> String {
    let mut line = format!("bash -lc {} taskman", quoted(script));
    for a in args {
        line.push(' ');
        line += &quoted(a);
    }
    line
}

fn refused(message: String) -> Failure {
    Failure::new(exit::USAGE, message)
}

/// Whether `add`'s arguments ask for what a session's `add` waits for the user with: a new ticket
/// or an agent. One taken for that wrongly, as another option's value, is one `add` refuses.
fn asks(args: &[String]) -> bool {
    has_option(args, "--new") || has_option(args, "--agent")
}

/// Whether `args` have `option`, with its value after it or after a `=`.
fn has_option(args: &[String], option: &str) -> bool {
    args.iter().any(|a| {
        a.strip_prefix(option).is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
    })
}

/// `arg` as one word for the box's shell, whichever the user has there: in single quotes, but for
/// its quotes and backslashes, each escaped outside them. Other shells take a backslash in single
/// quotes as it is; fish has `\'` and `\\` escape there too, and would end the word early.
fn quoted(arg: &str) -> String {
    let mut word = String::from("'");
    for c in arg.chars() {
        match c {
            '\'' => word += r"'\''",
            '\\' => word += r"'\\'",
            c => word.push(c),
        }
    }
    word + "'"
}

/// Whether an agent runs this command: a session of taskman's, or a CLI's own.
pub fn by_agent() -> bool {
    agent_in(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

/// `by_agent`, with the variables `set` says are set.
fn agent_in(set: impl Fn(&str) -> bool) -> bool {
    crate::app::NESTED_ENV
        .iter()
        // Claude Code's VS Code extension sets it in every terminal there, the user's own too.
        .filter(|name| **name != "CLAUDE_CODE_SSE_PORT")
        // Codex sets these whether or not it has a sandbox.
        .chain(&["TASKMAN_TICKET", "TASKMAN_REPO", "CODEX_THREAD_ID", "CODEX_CI"])
        .any(|name| set(name))
}

/// Runs `command` on the running box: its exit code.
pub fn run(client: &Client, dir: &Path, command: &OnBox) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    let c = left_alone(&session, dir, &RUN)?;
    let config = ssh::write(dir, &Target::read(&c)?, ssh::RUN)?;
    on_box(&config, command)
}

/// A command that asks for a certificate with the deadline left alone, in its words.
pub struct Asks {
    pub needs: Needs,
    /// What it says it hasn't done when it gives up.
    pub undone: &'static str,
}

const RUN: Asks = Asks { needs: attach::RUN, undone: "the command wasn't sent" };

/// The running box's certificate for this PC's key, its deadline left where it was, for `asks`.
pub fn left_alone(session: &Session, dir: &Path, asks: &Asks) -> Result<SshCertificate, Failure> {
    // Where the last answer had moved the deadline to.
    let mut to = None;
    let mut asked = 0;
    loop {
        let ask = || {
            let by = Some(Instant::now() + client::BRIEF);
            let b = running(the_box(session, by)?, &asks.needs)?;
            // Before a call that may move the deadline.
            can_attach(dir)?;
            let c = certificate(session, &b, asks)?;
            Ok((if c.timer_failed { None } else { moved(&b, &c, asks)? }, c))
        };
        let (now, c) = ask().map_err(|f| had_moved(f, to))?;
        asked += 1;
        to = now.or(to);
        match now {
            // A service that leaves the deadline alone has none to fail to move.
            _ if c.timer_failed || now.is_some() && asked == ASKS => return Err(too_old(to, asks)),
            None => return Ok(c),
            // An attach in between moves it too, so it's asked again, with the deadline as it is.
            Some(_) => session.client.wait(APART),
        }
    }
}

/// For a service that doesn't know to leave the deadline alone, which is `to` now if it moved it.
fn too_old(to: Option<i64>, asks: &Asks) -> Failure {
    let did = match to {
        Some(to) => format!("the service moved your box's deadline, to {}", local_at(to)),
        None => "the service tried to move your box's deadline".to_string(),
    };
    Failure::from(format!(
        "{did}, though taskman asked it not to: it's too old for `taskman remote {}`, so {}",
        asks.needs.name, asks.undone
    ))
}

/// `f`, saying that the box's deadline had moved before it, if it had.
fn had_moved(f: Failure, to: Option<i64>) -> Failure {
    let Some(to) = to else { return f };
    let message = format!(
        "{}; your box's deadline has moved meanwhile, to {}",
        f.message.trim_end_matches('.'),
        local_at(to)
    );
    Failure { message, ..f }
}

/// The box `b`'s certificate for this PC's key, its deadline left alone. Over IPv4, as attach's.
fn certificate(session: &Session, b: &RemoteBox, asks: &Asks) -> Result<SshCertificate, Failure> {
    let path = format!("/v1/boxes/{}/ssh-certificate", b.id);
    let keep = serde_json::json!({"extend_deadline": false});
    let answer = session.call(&Request {
        ipv4: true,
        by: Some(Instant::now() + CERTIFICATE_LIMIT),
        body: Body::Json(&keep),
        ..Request::repeatable("POST", &path)
    })?;
    if answer.ok() {
        return answer.read();
    }
    let problem = answer.problem();
    if answer.status == 503 && problem.code == "unavailable" {
        let now = answer.date.unwrap_or_else(util::now);
        let deadline = b.deadline_at.as_deref().and_then(util::parse_ts);
        if deadline.is_some_and(|at| at - now < ABOUT_TO_STOP) {
            // The service's words alone: told when to try again, or how to keep the box, an agent
            // might.
            return Err(Failure::from(untrusted::line(&answer.detail())));
        }
    }
    let mut failure = Failure::from(problem);
    if answer.status == 429 {
        failure.message += &format!("; {}", asks.undone);
    }
    Err(failure)
}

/// Where the box's deadline is now, if `c`'s call moved it from where `b` had it: a service that
/// doesn't know the request to leave it alone moves it, and says nothing.
fn moved(b: &RemoteBox, c: &SshCertificate, asks: &Asks) -> Result<Option<i64>, Failure> {
    let time = |at: &Option<String>| at.as_deref().and_then(util::parse_ts);
    let (Some(before), Some(after)) = (time(&b.deadline_at), time(&c.deadline_at)) else {
        return Err(Failure::from(format!(
            "the service didn't say when your box stops, so taskman can't tell whether this moved \
             it; {}",
            asks.undone
        )));
    };
    Ok((after > before).then_some(after))
}

/// Runs `command` through ssh with `config`, its output and errors straight to this command's, and
/// waits for it: the exit code.
fn on_box(config: &Path, command: &OnBox) -> Result<i32, Failure> {
    let mut ssh = ssh::no_terminal(config, &command.line);
    // A follow's input stays open until this end goes, or lets it go. Nothing is ever sent.
    ssh.stdin(if command.follows { Stdio::piped() } else { Stdio::null() });
    // A signal goes to ssh, which then ends, and is noted here, as ssh's exit code doesn't say.
    proc::forward_signals_soon();
    let signal = Arc::new(AtomicUsize::new(0));
    for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        if let (false, Ok(n)) = (proc::ignored(s), usize::try_from(s)) {
            let _ = signal_hook::flag::register_usize(s, signal.clone(), n);
        }
    }
    let started = ssh.spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            proc::forward_signals(0);
            return Err(ssh::not_started(&e));
        }
    };
    proc::forward_signals(i32::try_from(child.id()).unwrap_or(0));
    let mut unread = false;
    let status = if command.follows {
        loop {
            if let Some(status) = child.try_wait().map_err(|e| lost(&e))? {
                break status;
            }
            if events::reader_gone(libc::STDOUT_FILENO) {
                unread = true;
                break let_go(&mut child).map_err(|e| lost(&e))?;
            }
            std::thread::sleep(READER_EVERY);
        }
    } else {
        child.wait().map_err(|e| lost(&e))?
    };
    proc::forward_signals(0);
    match signal.load(Ordering::SeqCst) {
        0 if unread => Ok(0),
        0 => ended(status.code(), command),
        s => {
            if let Some(may_have) = command.may_have {
                say(&format!("the command may carry on at your box: {may_have}"));
            }
            // As the signal would have ended this, so that a shell's loop over commands stops.
            let s = i32::try_from(s).unwrap_or(0);
            proc::end_by(s);
            Ok(128 + s)
        }
    }
}

fn lost(e: &std::io::Error) -> Failure {
    Failure::new(exit::LOST, format!("lost ssh: {e}"))
}

/// Closes ssh's input, which stops what it runs on the box, and waits for it to end; over a
/// connection that died it wouldn't, so it's killed after a while.
fn let_go(child: &mut std::process::Child) -> std::io::Result<std::process::ExitStatus> {
    drop(child.stdin.take());
    let until = Instant::now() + ENDS_WITHIN;
    while Instant::now() < until {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    child.wait()
}

/// Says `line` on stderr, a terminal that may have gone.
fn say(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "taskman remote: {line}");
}

/// The exit code for an ssh that ended by itself with `code`, or by a signal: the command's own,
/// but for ssh's failures and a follow that didn't end by itself.
fn ended(code: Option<i32>, command: &OnBox) -> Result<i32, Failure> {
    let lost = |message: &str| {
        Err(Failure::new(
            exit::LOST,
            format!("{message}: `taskman remote status` says whether the box stopped, and why"),
        ))
    };
    match code {
        None | Some(exit::LOST) => match command.may_have {
            Some(may_have) => Err(Failure::new(
                exit::LOST,
                format!(
                    "the connection to the box ended, or couldn't be made (ssh says why above), \
                     but {may_have}; `taskman remote status` says whether the box \
                     stopped, and why"
                ),
            )),
            None => lost(
                "the connection to the box ended, or couldn't be made (ssh says why above), so \
                 the command may not have run, or not to its end",
            ),
        },
        Some(exit::NOT_FOUND) => {
            Err(Failure::new(exit::NOT_FOUND, "taskman isn't on your box's PATH"))
        }
        // A box shutting down ends it as if it were done, or by a signal.
        Some(code) if command.follows && (code == 0 || code > 128) => {
            lost("the box stopped following its events")
        }
        Some(code) => {
            // The five commands give 0 or 1 alone: taskman there didn't know the command or didn't
            // get to its end, or a login file ended the shell first.
            if !matches!(code, 0 | 1) {
                say(&ended_with(code, command));
            }
            Ok(code)
        }
    }
}

/// What's said of `code`, one the commands never give: of one that was killed (a panic's 101, or
/// 128 and a signal), what it may have done first too.
fn ended_with(code: i32, command: &OnBox) -> String {
    let line = format!("your box ended the command with code {code}");
    match command.may_have {
        Some(may_have) if code == 101 || code > 128 => format!("{line}, and {may_have}"),
        _ => line,
    }
}

/// `f`, with a code the command's own can't be taken for.
pub fn own(f: Failure) -> Failure {
    let kept = [
        exit::USAGE,
        exit::NOT_LOGGED_IN,
        exit::BOX_STOPPED,
        exit::TIMED_OUT,
        exit::TOO_OLD,
        exit::NOT_FOUND,
        exit::LOST,
    ];
    let code = if kept.contains(&f.code) { f.code } else { exit::NOT_RUN };
    Failure { code, ..f }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::replay::{self, Answer};
    use crate::store;
    use std::path::PathBuf;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(ToString::to_string).collect()
    }

    fn on(a: &[&str], by_agent: bool) -> OnBox {
        OnBox::read(&args(a), by_agent).unwrap()
    }

    fn logged_in(name: &str) -> PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        dir
    }

    const DEADLINE: &str = "2026-12-06T21:40:00Z";
    const LATER: &str = "2026-12-07T05:15:00Z";

    fn boxes(state: &str, deadline: Option<&str>) -> Answer {
        let b = serde_json::json!({"id": "box_a1", "state": state, "deadline_at": deadline});
        Answer::new(200, serde_json::json!({ "boxes": [b] }).to_string())
    }

    fn certificate_text(deadline: &str) -> String {
        signed_text("192.0.2.44", deadline)
    }

    fn signed(address: &str, deadline: &str) -> Answer {
        Answer::new(200, signed_text(address, deadline))
    }

    fn signed_text(address: &str, deadline: &str) -> String {
        serde_json::json!({
            "certificate": format!("ssh-ed25519-cert-v01@openssh.com {}", "A".repeat(60)),
            "certificate_expires_at": deadline, "address": address, "port": 22,
            "ssh_user": "user_a", "deadline_at": deadline, "timer_failed": false,
            "host_keys": [format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}", "k".repeat(43))],
        })
        .to_string()
    }

    fn problem(status: u16, code: &str, detail: &str) -> Answer {
        Answer::new(status, serde_json::json!({"code": code, "detail": detail}).to_string())
    }

    /// `status` run on the box with the service answering `answers`, and how many it was asked.
    fn ran(dir: &Path, answers: Vec<Answer>) -> (Result<i32, Failure>, Vec<replay::Request>) {
        let server = replay::serve_answers(answers);
        let client = Client::without_waits(&server.url);
        let result = run(&client, dir, &on(&["status"], false)).map_err(own);
        (result, server.requests())
    }

    #[test]
    fn runs_only_the_five_commands() {
        for c in COMMANDS {
            assert!(OnBox::read(&args(&[c]), false).is_ok(), "{c}");
        }
        for c in
            ["resume", "update", "remote", "project", "bash", "", "--json", "status;id", "Status"]
        {
            let e = OnBox::read(&args(&[c, "status"]), false).unwrap_err();
            assert_eq!(e.code, exit::USAGE, "{c}");
            assert!(e.message.contains("only status, events, add, close and wake"), "{e:?}");
        }
        assert_eq!(OnBox::read(&[], false).unwrap_err().code, exit::USAGE);
        let long = "x".repeat(LONGEST);
        let e = OnBox::read(&args(&["add", "--new", &long]), false).unwrap_err();
        assert!(e.message.contains("too long to send"), "{}", e.message);
    }

    #[test]
    fn only_a_follow_is_watched() {
        for a in [&["events", "--follow"][..], &["events", "--json", "-f"]] {
            assert!(on(a, false).follows, "{a:?}");
        }
        for a in [&["events"][..], &["events", "-f", "--help"], &["add", "--follow"]] {
            assert!(!on(a, false).follows, "{a:?}");
        }
    }

    #[test]
    fn says_when_an_agent_asks_for_what_the_user_approves() {
        let told = |a: &[&str]| on(a, true).line.contains("'add' '--asked-by-agent' ");
        assert!(told(&["add", "--new", "Fix login"]));
        assert!(told(&["add", "--new=Fix login", "--project", "acme"]));
        assert!(told(&["add", "--project", "acme", "--agent", "tester"]));
        assert!(told(&["add", "--agent=tester"]));
        assert!(!told(&["add", "ENG-52"]) && !told(&["add", "--newer", "x"]));
        assert!(!told(&["close", "--new"]) && !told(&["status"]));
        let user = on(&["add", "--new", "Fix login"], false);
        assert!(!user.line.contains("asked-by-agent"), "{}", user.line);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

        /// No quote or backslash is left for a shell to read inside the quotes, where they differ.
        #[test]
        fn a_quoted_word_is_plain_text_and_escapes(arg in "[ -~\\n'\\\\é]{0,20}") {
            let word = quoted(&arg);
            let parts: Vec<&str> = word.split(r"'\").collect();
            proptest::prop_assert!(parts[0].starts_with('\''));
            let mut read = parts[0][1..].to_string();
            for part in &parts[1..] {
                // The character escaped, then quotes again.
                proptest::prop_assert_eq!(&part[1..2], "'");
                read.push_str(&part[..1]);
                read.push_str(&part[2..]);
            }
            let read = read.strip_suffix('\'').unwrap();
            proptest::prop_assert_eq!(read, arg);
        }

        /// A shell splits the line into the words sent and nothing else, whatever is in them.
        #[test]
        fn every_argument_arrives_as_it_was(
            mut words in proptest::collection::vec("[ -~\\n\\t'\"\\\\$`!*é]{0,12}", 0..5)
        ) {
            words.insert(0, "add".into());
            let line = OnBox::read(&words, false).unwrap().line;
            // What the box's shell does with the line, but for what runs.
            let line = line.strip_prefix("bash -lc 'exec taskman \"$@\"' taskman ").unwrap();
            for shell in [&["sh"][..], &["bash"], &["fish", "--no-config"]] {
                let ran = std::process::Command::new(shell[0])
                    .args(&shell[1..])
                    .args(["-c", &format!("printf '%s\\0' {line}")])
                    .output();
                let Ok(out) = ran else {
                    assert_eq!(shell[0], "fish", "no {}", shell[0]);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| eprintln!("fish isn't installed, so it isn't tried"));
                    continue;
                };
            let got: Vec<String> =
                String::from_utf8(out.stdout).unwrap().split_terminator('\0').map(Into::into).collect();
                proptest::prop_assert_eq!(&got, &words, "{}", shell[0]);
            }
        }
    }

    #[test]
    fn asks_for_the_certificate_with_the_deadline_left_alone() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("run-ok");
        std::fs::write(dir.join("ssh_config"), "attach's").unwrap();
        let (result, got) =
            ran(&dir, vec![boxes("running", Some(DEADLINE)), signed("192.0.2.44", DEADLINE)]);
        assert_eq!(result.unwrap(), 0);
        assert_eq!(got[1].line, "POST /v1/boxes/box_a1/ssh-certificate HTTP/1.1");
        assert_eq!(got[1].json(), serde_json::json!({"extend_deadline": false}));
        let log = std::fs::read_to_string(bin.join("ssh.log")).unwrap();
        let config = dir.join("run_ssh_config");
        assert_eq!(
            log,
            format!(
                "-F\n{}\n-T\n--\ntaskman-box\nbash -lc 'exec taskman \"$@\"' taskman 'status'\n",
                config.display()
            )
        );
        // Files of its own, with nothing asked and no terminal.
        assert_eq!(std::fs::read_to_string(dir.join("ssh_config")).unwrap(), "attach's");
        let text = std::fs::read_to_string(&config).unwrap();
        for line in ["  BatchMode yes", "  RequestTTY no", "  StrictHostKeyChecking yes"] {
            assert!(text.lines().any(|l| l == line), "{line}:\n{text}");
        }
        for name in ["run_certificate.pub", "run_known_hosts"] {
            assert!(text.contains(&format!("{}/{name}\"", dir.display())), "{text}");
        }
        // At another address, the same keys are pinned under the same name.
        let known = std::fs::read_to_string(dir.join("run_known_hosts")).unwrap();
        let (result, _) =
            ran(&dir, vec![boxes("running", Some(DEADLINE)), signed("192.0.2.99", DEADLINE)]);
        assert_eq!(result.unwrap(), 0);
        assert!(std::fs::read_to_string(&config).unwrap().contains("  HostName 192.0.2.99\n"));
        assert_eq!(std::fs::read_to_string(dir.join("run_known_hosts")).unwrap(), known);
        assert!(known.starts_with("taskman-box ssh-ed25519 "), "{known}");
        // And all of them go with the box.
        ssh::forget_box(&dir).unwrap();
        assert!(!config.exists() && !dir.join("run_certificate.pub").exists());
        assert!(!dir.join("run_known_hosts").exists() && ssh::has_key(&dir));
    }

    #[test]
    fn a_service_that_moves_the_deadline_is_asked_again_then_left() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("run-moved");
        // An attach moved it between the two calls.
        let answers = vec![
            boxes("running", Some(DEADLINE)),
            signed("192.0.2.44", LATER),
            boxes("running", Some(LATER)),
            signed("192.0.2.44", LATER),
        ];
        assert_eq!(ran(&dir, answers).0.unwrap(), 0);
        // `up` in another terminal moved it twice.
        let twice = || {
            vec![
                boxes("running", Some(DEADLINE)),
                signed("192.0.2.44", LATER),
                boxes("running", Some(LATER)),
                signed("192.0.2.44", "2026-12-07T05:15:03Z"),
                boxes("running", Some("2026-12-07T05:15:03Z")),
            ]
        };
        let mut answers = twice();
        answers.push(signed("192.0.2.44", "2026-12-07T05:15:03Z"));
        assert_eq!(ran(&dir, answers).0.unwrap(), 0);
        std::fs::remove_file(bin.join("ssh.log")).unwrap();
        // The service does, each time.
        let mut answers = twice();
        answers.push(signed("192.0.2.44", "2026-12-07T05:15:05Z"));
        let (result, got) = ran(&dir, answers);
        let e = result.unwrap_err();
        assert_eq!((e.code, got.len()), (exit::NOT_RUN, 6));
        assert!(e.message.contains("too old for `taskman remote run`"), "{}", e.message);
        assert!(e.message.contains(&local_at(util::parse_ts(LATER).unwrap() + 5)), "{e:?}");
        // It couldn't the second time, or the first, when there's nothing to move it for.
        let failed = |deadline: &str| {
            let mut c: serde_json::Value =
                serde_json::from_str(&certificate_text(deadline)).unwrap();
            c["timer_failed"] = true.into();
            Answer::new(200, c.to_string())
        };
        let to = local_at(util::parse_ts(LATER).unwrap());
        let answers = vec![
            boxes("running", Some(DEADLINE)),
            signed("192.0.2.44", LATER),
            boxes("running", Some(LATER)),
            failed(LATER),
        ];
        let e = ran(&dir, answers).0.unwrap_err();
        assert!(e.message.starts_with(&format!("the service moved your box's deadline, to {to},")));
        let e = ran(&dir, vec![boxes("running", Some(DEADLINE)), failed(DEADLINE)]).0.unwrap_err();
        assert!(e.message.starts_with("the service tried to move your box's deadline, though"));
        // A failure after it moved says so.
        let answers = vec![
            boxes("running", Some(DEADLINE)),
            signed("192.0.2.44", LATER),
            boxes("running", Some(LATER)),
            problem(409, "box_stopped", "The box is stopped."),
        ];
        let e = ran(&dir, answers).0.unwrap_err();
        assert_eq!(e.code, exit::BOX_STOPPED);
        assert_eq!(
            e.message,
            format!("The box is stopped; your box's deadline has moved meanwhile, to {to}")
        );
        // Nor with no deadline to tell by.
        let (result, got) = ran(&dir, vec![boxes("running", None), signed("192.0.2.44", LATER)]);
        assert_eq!((result.unwrap_err().code, got.len()), (exit::NOT_RUN, 2));
        assert!(!bin.join("ssh.log").exists(), "it connected");
    }

    /// Two moves within a second would look like one, so the next ask comes later than that.
    #[test]
    fn waits_before_asking_again_only_after_a_move() {
        thread_local! {
            static WAITS: std::cell::RefCell<Vec<Duration>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let _bin = ssh::stub_ssh();
        let dir = logged_in("run-apart");
        for (first, waits) in [(DEADLINE, vec![]), (LATER, vec![APART])] {
            let mut answers = vec![boxes("running", Some(DEADLINE)), signed("192.0.2.44", first)];
            if first == LATER {
                answers.extend([boxes("running", Some(LATER)), signed("192.0.2.44", LATER)]);
            }
            let server = replay::serve_answers(answers);
            let client = Client::pausing(&server.url, |d| WAITS.with(|w| w.borrow_mut().push(d)));
            assert_eq!(run(&client, &dir, &on(&["status"], false)).unwrap(), 0);
            assert_eq!(WAITS.with(|w| w.borrow_mut().drain(..).collect::<Vec<_>>()), waits);
        }
        assert!(APART > Duration::from_secs(1));
    }

    #[test]
    fn a_box_about_to_stop_gets_the_services_words_alone() {
        let _bin = ssh::stub_ssh();
        let dir = logged_in("run-about-to-stop");
        let refusal = |date: &str| {
            problem(503, "unavailable", "Your box stops in a moment.")
                .header("Retry-After", "60")
                .header("Date", date)
        };
        let (result, got) = ran(
            &dir,
            vec![boxes("running", Some(DEADLINE)), refusal("Sun, 06 Dec 2026 21:39:20 GMT")],
        );
        let e = result.unwrap_err();
        assert_eq!((e.code, got.len()), (exit::NOT_RUN, 2));
        assert_eq!(e.message, "Your box stops in a moment.");
        // With more time left, the service is busy, as for any command.
        let (result, _) = ran(
            &dir,
            vec![boxes("running", Some(DEADLINE)), refusal("Sun, 06 Dec 2026 21:38:00 GMT")],
        );
        let e = result.unwrap_err();
        assert_eq!(e.message, "Your box stops in a moment. (try again in 60s)");
    }

    #[test]
    fn a_limited_caller_waits_a_little_or_hears_when() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("run-limited");
        let limited = |secs: &str| {
            problem(429, "too_many_requests", "Too many calls.").header("Retry-After", secs)
        };
        let answers =
            vec![boxes("running", Some(DEADLINE)), limited("30"), signed("192.0.2.44", DEADLINE)];
        assert_eq!(ran(&dir, answers).0.unwrap(), 0);
        std::fs::remove_file(bin.join("ssh.log")).unwrap();
        let (result, got) = ran(&dir, vec![boxes("running", Some(DEADLINE)), limited("300")]);
        let e = result.unwrap_err();
        assert_eq!((e.code, got.len()), (exit::NOT_RUN, 2));
        assert_eq!(e.message, "Too many calls. (try again in 5 min); the command wasn't sent");
        assert!(!bin.join("ssh.log").exists(), "it connected");
    }

    #[test]
    fn never_starts_the_box() {
        let bin = ssh::stub_ssh();
        let dir = logged_in("run-stopped");
        for (state, code, says) in [
            ("stopped", exit::BOX_STOPPED, "run never starts it"),
            ("stopping", exit::BOX_STOPPED, "once it has stopped"),
            ("starting", exit::NOT_RUN, "on its way up"),
            ("deleting", exit::NOT_RUN, "your box is being deleted"),
        ] {
            let (result, got) = ran(&dir, vec![boxes(state, None)]);
            let e = result.unwrap_err();
            assert_eq!((e.code, got.len()), (code, 1), "{state}");
            assert!(e.message.contains(says), "{state}: {}", e.message);
            assert!(!e.message.contains("attaches"), "{state}: {}", e.message);
        }
        let (result, _) = ran(&dir, vec![Answer::new(200, r#"{"boxes": []}"#)]);
        let e = result.unwrap_err();
        assert_eq!(e.code, exit::BOX_STOPPED);
        assert!(e.message.contains("no box yet"), "{}", e.message);
        // Stopped, on its way out, or gone since the list.
        for (status, problem_code, code) in [
            (409, "box_stopped", exit::BOX_STOPPED),
            (409, "box_deleting", exit::NOT_RUN),
            (404, "not_found", exit::NOT_RUN),
        ] {
            let refusal = problem(status, problem_code, "No.");
            let (result, _) = ran(&dir, vec![boxes("running", Some(DEADLINE)), refusal]);
            let e = result.unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (code, "No."), "{problem_code}");
        }
        assert!(!bin.join("ssh.log").exists(), "it connected");
    }

    #[test]
    fn passes_the_commands_code_on_and_keeps_its_own_apart() {
        let (status, follow) = (on(&["status"], false), on(&["events", "--follow"], false));
        for code in [0, 1, 2, 101, 143] {
            assert_eq!(ended(Some(code), &status).unwrap(), code);
        }
        for code in [None, Some(255)] {
            let e = ended(code, &status).unwrap_err();
            assert_eq!(e.code, exit::LOST);
            assert!(e.message.contains("`taskman remote status`"), "{}", e.message);
            assert!(!e.message.contains("all the same"), "{}", e.message);
        }
        let e = ended(Some(127), &status).unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (127, "taskman isn't on your box's PATH"));
        // A follow ends only when it's stopped, here or by the box going; its refusals pass.
        for code in [0, 143, 255] {
            assert_eq!(ended(Some(code), &follow).unwrap_err().code, exit::LOST, "{code}");
        }
        assert_eq!(ended(Some(1), &follow).unwrap(), 1);
        // `run`'s own failures never read as the command's.
        for (from, to) in [(1, 9), (5, 9), (6, 9), (2, 2), (3, 3), (4, 4), (7, 7), (8, 8)] {
            assert_eq!(own(Failure::new(from, "x")).code, to);
        }
    }

    #[test]
    fn a_lost_connection_says_what_may_have_been_done() {
        for (a, by_agent, says) in [
            (&["add", "--new", "Fix login"][..], false, "the ticket may have been created all the"),
            (&["add", "--new", "Fix login"], false, "Look in the tracker, where it can be without"),
            (
                &["add", "--new=Fix login"],
                true,
                "for a yes in taskman there, which `status` doesn't",
            ),
            (&["add", "--new=Fix login"], true, "Look in the tracker, where it can be without"),
            (
                &["add", "--agent", "tester"],
                false,
                "the agent may have been added all the same, or",
            ),
            (&["add", "ENG-52"], true, "the ticket may have been added all the same. Look"),
            (&["close", "ENG-52"], false, "the ticket may have been closed all the same. Look"),
            (
                &["close", "--agent", "tester"],
                false,
                "the agent may have been closed all the same.",
            ),
            (&["wake", "ENG-52"], false, "the session may have been woken all the same. Look"),
        ] {
            let e = ended(Some(255), &on(a, by_agent)).unwrap_err();
            assert_eq!(e.code, exit::LOST);
            assert!(e.message.contains(says), "{a:?}: {}", e.message);
            assert!(e.message.contains("`taskman remote run -- status` before you run it again"));
        }
        for a in [&["status"][..], &["events"], &["add", "--help"]] {
            assert_eq!(on(a, false).may_have, None, "{a:?}");
        }
        // So does a code of one that was killed, and not one of a refusal or a login file's.
        let close = on(&["close", "ENG-52"], false);
        for code in [101, 137, 143] {
            let line = ended_with(code, &close);
            assert!(line.contains(&format!("code {code}, and the ticket may have been closed")));
        }
        for code in [2, 3, 126] {
            assert_eq!(
                ended_with(code, &close),
                format!("your box ended the command with code {code}")
            );
        }
        assert_eq!(
            ended_with(143, &on(&["status"], false)),
            "your box ended the command with code 143"
        );
    }

    #[test]
    fn a_terminal_of_vs_code_is_no_agent() {
        assert!(!agent_in(|_| false) && !agent_in(|n| n == "CLAUDE_CODE_SSE_PORT"));
        for name in ["CLAUDECODE", "TASKMAN_TICKET", "TASKMAN_REPO", "CODEX_THREAD_ID", "CODEX_CI"]
        {
            assert!(agent_in(|n| n == name), "{name}");
        }
    }

    /// The five commands exit 0 or 1 alone, so any other code is `run`'s: `cli::done_or_failed`
    /// can give no others.
    #[test]
    fn the_commands_it_runs_use_none_of_its_codes() {
        let sources = [
            include_str!("../status.rs"),
            include_str!("../events.rs"),
            include_str!("../add.rs"),
            include_str!("../close.rs"),
            include_str!("../wake.rs"),
        ];
        for (name, source) in COMMANDS.iter().zip(sources) {
            let run = source.split("pub fn run(args: &[String]) -> i32 {\n").nth(1).unwrap();
            let body = run.split("\n}\n").next().unwrap().trim();
            let only = format!("cli::done_or_failed(\"{name}\", ");
            assert!(body.starts_with(&only) && !body.contains(';'), "{name}: {body}");
            assert!(!source.contains("process::exit"), "{name}");
        }
    }
}
