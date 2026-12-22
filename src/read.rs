//! `taskman read N`: prints message N to the session it's run in (`message`), as another agent's
//! words (`mcp::Reader`), and marks it read. For a Claude session, which runs taskman's commands
//! itself; a Codex session has the `read_message` tool. Which session it is comes from the
//! environment taskman gave it, as for `taskman send`.

use crate::cli::{self, Arg, Lexer};
use crate::{mcp, store};
use serde_json::json;
use std::io::Write;

const USAGE: &str = "Usage: taskman read N

Prints message N, which another session of the project sent this one with `taskman send`, and
marks it read. Run in a session that taskman started, when taskman says that a message is
waiting: each session reads its own messages only.";

pub fn run(args: &[String]) -> i32 {
    cli::done_or_failed("read", USAGE, args, read)
}

/// Whether there was nothing wrong; a message read before is no failure.
fn read(args: &[String]) -> Result<bool, String> {
    let id = parse_args(args)?;
    let (Some(key), repo) = store::session_env() else {
        return Err("messages are read in a session that taskman started".into());
    };
    let saved = store::load()?;
    let t = store::session_ticket(&saved.tickets, &key, repo.as_deref())
        .ok_or("this session's ticket is no longer in taskman, and its messages went with it")?;
    let reader = mcp::Reader { key: t.key.clone(), repo: t.repo.clone(), cli: t.cli };
    let (text, reading) = reader.read(&json!(id));
    let text = text?;
    let mut out = std::io::stdout().lock();
    // Marked only once it's out: one that was never printed is still waiting to be read.
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|e| format!("couldn't print message {id}, which still waits: {e}"))?;
    if reading.is_some_and(|r| !reader.finish(r)) {
        return Err(format!(
            "message {id} is above, but couldn't be marked read, so taskman may tell you of it \
             again: do what it asks once only"
        ));
    }
    Ok(true)
}

fn parse_args(args: &[String]) -> Result<u64, String> {
    let mut lex = Lexer::new(args, USAGE);
    let mut id = None;
    while let Some(arg) = lex.next()? {
        match arg {
            Arg::Word(w) if id.is_none() => {
                id = Some(w.parse().map_err(|_| format!("{w} isn't a message's number"))?);
            }
            Arg::Word(_) => return Err("one message at a time".into()),
            Arg::Option(_) => return Err(lex.unknown()),
        }
    }
    id.ok_or_else(|| format!("give the message's number, like taskman read 12\n\n{USAGE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_one_number() {
        let parse = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(parse(&["12"]), Ok(12));
        assert!(parse(&[]).unwrap_err().starts_with("give the message's number"));
        assert!(parse(&["twelve"]).unwrap_err().contains("isn't a message's number"));
        assert!(parse(&["12", "13"]).is_err() && parse(&["--all"]).is_err());
    }
}
