//! `taskman send KEY TEXT`: leaves a message for another session of the same project with the
//! running taskman, which tells that session it's waiting (`app::messages`). For the sessions no
//! CLI of theirs can message: a Codex session's. Like `taskman add` it only leaves a request in
//! the inbox. It's sent in the name of the session its environment says it runs in, which a session
//! allowed to run any command can change: a name to go by, not proof.

use crate::add::{self, Item, Line, Request};
use crate::cli::{self, Arg, Lexer};
use crate::status::{self, Here};
use crate::store::{self, Cli, Saved, Ticket};
use crate::{message, untrusted};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str = "Usage: taskman send KEY TEXT [--project NAME]
       taskman send KEY - [--project NAME]

Leaves a message for a Codex session of the same project: a ticket's or an agent's. taskman
tells the session that it's waiting, starting it first if it isn't running, and the session reads
it at its next turn. Answers once it has been read, or says what it's waiting for. Needs taskman
running. A Claude session is messaged from another Claude session, with SendMessage.

  KEY             a ticket number (52), key (ENG-52) or link, or an agent's name
  TEXT            the message, 16 KB at most, as one argument; - reads it from standard input
  --project NAME  the project, when the folder or session doesn't say which. In a session
                  taskman started, only the session's own";

/// How long the command waits for the message to be read: Codex looks for a waiting message every
/// 10 seconds, and then its turn starts. Short of the 60 s Codex gives an MCP tool.
pub const WAIT: Duration = Duration::from_secs(35);

pub fn run(args: &[String]) -> i32 {
    cli::done_or_failed("send", USAGE, args, send)
}

/// Prints the TUI's reply; returns whether the message was taken.
fn send(args: &[String]) -> Result<bool, String> {
    let a = parse_args(args)?;
    let text = match a.text {
        Some(text) => text,
        None => {
            let mut text = String::new();
            // One byte past the most, so a longer one is refused rather than cut.
            let most = message::MAX_TEXT as u64 + 1;
            std::io::stdin()
                .take(most)
                .read_to_string(&mut text)
                .map_err(|e| format!("couldn't read the message from standard input: {e}"))?;
            text
        }
    };
    let saved = store::load()?;
    let (session, session_repo) = store::session_env();
    let me = session
        .as_deref()
        .and_then(|s| store::session_ticket(&saved.tickets, s, session_repo.as_deref()));
    // From a session whose ticket has closed it would be a message from nobody.
    if session.is_some() && me.is_none() {
        return Err("this session's ticket is no longer in taskman, so nothing is sent".into());
    }
    let own = cli::session_project(&saved, session_repo.as_deref())?;
    let here = Here::current(&saved.projects);
    let (repo, to) = target(&a.to, a.project.as_deref(), &saved, me, own, here.as_ref())?;
    let codex = std::env::var(status::CODEX_NO_NETWORK).is_ok_and(|v| v == "1");
    let lines = submit(repo, to, text, me, codex)?;
    let mut all_ok = true;
    for line in lines {
        all_ok &= line.ok;
        show(&line);
    }
    Ok(all_ok)
}

/// Leaves the message with the running taskman, from the session of ticket `me`, and waits for
/// its answer.
pub fn submit(
    repo: PathBuf,
    to: String,
    text: String,
    me: Option<&Ticket>,
    codex: bool,
) -> Result<Vec<Line>, String> {
    check(&text)?;
    // Queued, it would reach a session at taskman's next start, long after it was meant.
    if !add::tui_running() {
        return Err("taskman isn't running, so nothing is sent; start taskman first".into());
    }
    let req = Request {
        repo,
        from: me.map(|t| add::from(&t.key, me)),
        items: vec![Item::Send { to, text, from: me.map(|t| t.key.clone()) }],
        cli: Cli::Claude,
        worktree: None,
        base: None,
        reply_by: 0,
        close: None,
    };
    add::submit(req, WAIT, codex)
}

/// Whether `text` can be sent: something to read, and no more than a session should be sent.
pub fn check(text: &str) -> Result<(), String> {
    if untrusted::clean(text).trim().is_empty() {
        return Err("the message is empty".into());
    }
    if text.len() > message::MAX_TEXT {
        return Err(format!(
            "the message is over {} KB; put the long part in a file or the ticket, and send where \
             it is",
            message::MAX_TEXT / 1024
        ));
    }
    Ok(())
}

/// The project's main checkout and the key of the ticket or agent `input` names, open in taskman,
/// in the session's own project when run in one (`own`).
pub fn target(
    input: &str,
    project: Option<&str>,
    saved: &Saved,
    me: Option<&Ticket>,
    own: Option<usize>,
    here: Option<&Here>,
) -> Result<(PathBuf, String), String> {
    let named = project.map(|n| cli::own_named(saved, n, own)).transpose()?;
    // An agent by its name, or its key, which the briefs and `taskman status` call it by.
    let name = input.trim().trim_start_matches('✦').trim();
    if let Some(p) = named.or(own).or_else(|| cli::context(me, saved, here)) {
        let repo = &saved.projects[p].repo;
        let agents = || saved.tickets.iter().filter(|t| t.repo == *repo && t.agent.is_some());
        if let Some(t) = store::find_agent(&saved.tickets, repo, name)
            .or_else(|| agents().find(|t| t.key == name))
        {
            cli::confine(p, own, saved)?;
            return Ok((repo.clone(), t.key.clone()));
        }
    }
    let (key, (t, project)) = cli::locate_ticket(input, named, me, saved, here, own)?;
    let p = (saved.projects.iter().position(|q| q.repo == project.repo))
        .ok_or_else(|| format!("{key}'s project is no longer in taskman"))?;
    cli::confine(p, own, saved)?;
    let t = t.ok_or_else(|| format!("{key} isn't open in {}", untrusted::line(&project.name)))?;
    Ok((project.repo.clone(), t.key.clone()))
}

fn show(line: &Line) {
    let text = untrusted::clean(&line.text);
    if line.ok {
        cli::out!("{text}");
    } else {
        eprintln!("taskman send: {text}");
    }
}

#[derive(Debug, Default, PartialEq)]
struct Args {
    to: String,
    /// None reads it from standard input.
    text: Option<String>,
    project: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut words = Vec::new();
    let mut lex = Lexer::new(args, USAGE);
    while let Some(arg) = lex.next()? {
        match arg {
            Arg::Option("--project") => a.project = Some(lex.value()?.to_string()),
            // `-` alone is the usual name for standard input.
            Arg::Option("-") => words.push(None),
            Arg::Option(_) => return Err(lex.unknown()),
            Arg::Word(w) => words.push(Some(w.to_string())),
        }
    }
    match <[Option<String>; 2]>::try_from(words) {
        Ok([Some(to), text]) => (a.to, a.text) = (to, text),
        Err(words) if words.len() > 2 => {
            return Err("pass the message as one argument, in quotes, or - to read it from \
                        standard input"
                .into());
        }
        _ => {
            return Err(format!(
                "name the session and the message, like taskman send ENG-52 \"The API is \
                 merged\"\n\n{USAGE}"
            ));
        }
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::saved;

    fn args(v: &[&str]) -> Result<Args, String> {
        parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn takes_a_session_and_one_message() {
        let a = |text: Option<&str>, project: Option<&str>| Args {
            to: "ENG-52".into(),
            text: text.map(String::from),
            project: project.map(String::from),
        };
        assert_eq!(args(&["ENG-52", "it's merged"]), Ok(a(Some("it's merged"), None)));
        assert_eq!(args(&["ENG-52", "-", "--project", "acme"]), Ok(a(None, Some("acme"))));
        assert_eq!(
            args(&["ENG-52", "--", "--force is wrong"]),
            Ok(a(Some("--force is wrong"), None))
        );
        assert!(args(&["ENG-52"]).unwrap_err().starts_with("name the session"));
        assert!(args(&["-", "text"]).unwrap_err().starts_with("name the session"));
        assert!(args(&["ENG-52", "it's", "merged"]).unwrap_err().contains("in quotes"));
        assert!(args(&["ENG-52", "text", "--from", "lead"]).is_err(), "nobody says who sent it");
    }

    #[test]
    fn an_empty_or_huge_message_is_refused() {
        assert!(check("The API is merged").is_ok());
        for empty in ["", " \n\t", "\u{200b}\u{7}"] {
            assert!(check(empty).unwrap_err().contains("empty"), "{empty:?}");
        }
        assert!(check(&"a".repeat(message::MAX_TEXT)).is_ok());
        assert!(check(&"a".repeat(message::MAX_TEXT + 1)).unwrap_err().contains("over 16 KB"));
    }

    /// Tickets and agents, by name or key; in a session only its own project's, and no answer
    /// names another.
    #[test]
    fn a_session_messages_only_its_own_project() {
        let mut s = saved();
        let mut lead = s.tickets[0].clone();
        (lead.repo, lead.cwd) = ("/src/acme-web".into(), "/src/acme-web".into());
        (lead.key, lead.agent) = ("acme-web-lead".into(), Some("lead".into()));
        s.tickets.push(lead);
        let to =
            |input: &str, project: Option<&str>, own| target(input, project, &s, None, own, None);
        let web = Some(0);
        let agent = (PathBuf::from("/src/acme-web"), "acme-web-lead".to_string());
        for name in ["lead", "✦ lead", "acme-web-lead"] {
            assert_eq!(to(name, None, web), Ok(agent.clone()), "{name}");
        }
        assert_eq!(to("52", None, web).unwrap().1, "ENG-52");
        assert_eq!(to("lead", Some("acme-web"), None), Ok(agent));
        let api = Some(1);
        for (input, project) in [("lead", None), ("ENG-52", None), ("lead", Some("acme-web"))] {
            let e = to(input, project, api).unwrap_err();
            assert!(!e.contains("acme-web"), "{e}");
        }
    }
}
