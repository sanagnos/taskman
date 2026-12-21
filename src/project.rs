//! `taskman project add PATH`: asks the running taskman to add a folder as a project, with its
//! first agent if one is named. Like `taskman add` it only leaves a request in the inbox; the TUI
//! checks it as the project form does, asks the user when a session asks or there's an agent to
//! start, and answers once they have (`app::project_ask`). The folder is resolved here, against
//! the folder the command runs in, and what it resolves to is what's asked for.

use crate::add::{self, Item, Line, Request};
use crate::cli::{self, Arg, Lexer};
use crate::store::{self, Cli};
use crate::{app, status, untrusted};
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str =
    "Usage: taskman project add PATH [--name NAME] [--agent NAME [--role TEXT] [--codex]]

Adds a folder to taskman as a project, as the project form does with only a path: no tracker,
which is set in taskman's Settings. A path in a repository means its main checkout. In a session
taskman started, and whenever there's an agent to start, the user approves it in taskman first:
the command waits up to a minute for the answer. If taskman isn't running, it's added, or asked
about, when it starts. A session keeps to its own project, so its other taskman commands don't
reach the new one.

  PATH          the folder: a repository, or any folder
  --name NAME   the project's name (default: the folder's)
  --agent NAME  add the project's first agent too; its session starts at once
  --role TEXT   with --agent: a standing instruction added to the agent's startup brief
  --codex       with --agent: run its session in Codex (default: Claude)";

/// How long the command waits when nobody has to be asked: past `app::LOOK_LIMIT`, so it hears
/// that the folder didn't answer.
const WAIT: Duration = Duration::from_secs(15);

pub fn run(args: &[String]) -> i32 {
    cli::run("project", USAGE, args, |args| {
        let Some((word, rest)) = args.split_first() else {
            return Err(format!("say what to do, like taskman project add PATH\n\n{USAGE}"));
        };
        match word.as_str() {
            "add" => project_add(rest).map(|ok| i32::from(!ok)),
            _ => Err(format!("unknown command {word}\n\n{USAGE}")),
        }
    })
}

/// Prints the TUI's reply; returns whether the project was added, or waits to be.
fn project_add(args: &[String]) -> Result<bool, String> {
    let a = parse_args(args)?;
    let saved = store::load()?;
    let (session, session_repo) = store::session_env();
    let me = session
        .as_deref()
        .and_then(|s| store::session_ticket(&saved.tickets, s, session_repo.as_deref()));
    let own = cli::session_project(&saved, session_repo.as_deref())?;
    let from = asker(
        session.as_deref().map(|s| add::from(s, me)),
        session_repo.is_some(),
        own.map(|p| saved.projects[p].name.as_str()),
    );
    let folder = app::look_within(&a.path, app::LOOK_LIMIT)?;
    // A taskman that runs says it, by what it has open; closed, it would only as it next starts.
    if !add::tui_running() {
        app::check_project(&saved.projects, &folder, a.name.as_deref(), from.is_some())?;
    }
    let repo = folder.repo;
    let req = Request {
        repo,
        from,
        items: vec![Item::Project { name: a.name, agent: a.agent, role: a.role }],
        cli: a.cli.unwrap_or_default(),
        worktree: None,
        base: None,
        reply_by: 0,
        close: None,
    };
    let codex = std::env::var(status::CODEX_NO_NETWORK).is_ok_and(|v| v == "1");
    let wait = if req.asks_for_project() { add::ASK_WAIT } else { WAIT };
    let mut all_ok = true;
    for line in add::submit(req, wait, codex)? {
        all_ok &= line.ok;
        show(&line);
    }
    Ok(all_ok)
}

/// Who asks, for the dialog: the session, and its project, as the request names only the new one.
/// None from the user's own shell. Either of a session's two variables makes it one (`in_repo`:
/// `TASKMAN_REPO` is set), so leaving out one of them doesn't pass for the user.
fn asker(session: Option<String>, in_repo: bool, project: Option<&str>) -> Option<String> {
    let who = session.or_else(|| in_repo.then(|| "a session".to_string()))?;
    Some(match project {
        Some(p) => format!("{who} ({})", untrusted::line(p)),
        None => who,
    })
}

fn show(line: &Line) {
    let text = untrusted::clean(&line.text);
    if line.ok {
        cli::out!("{text}");
    } else {
        eprintln!("taskman project: {text}");
    }
}

#[derive(Debug, Default, PartialEq)]
struct Args {
    path: PathBuf,
    name: Option<String>,
    agent: Option<String>,
    role: Option<String>,
    cli: Option<Cli>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut words = Vec::new();
    let mut lex = Lexer::new(args, USAGE);
    while let Some(arg) = lex.next()? {
        match arg {
            Arg::Option("--name") => a.name = Some(lex.value()?.trim().to_string()),
            Arg::Option("--agent") => a.agent = Some(lex.value()?.to_string()),
            Arg::Option("--role") => {
                a.role = Some(lex.value()?.trim().to_string()).filter(|r| !r.is_empty());
            }
            Arg::Option("--codex") => a.cli = Some(Cli::Codex),
            Arg::Option("--claude") => a.cli = Some(Cli::Claude),
            Arg::Option(_) => return Err(lex.unknown()),
            Arg::Word(w) => words.push(w),
        }
    }
    match words[..] {
        // A `~` in quotes, which the shell left as it is; `~name` is another user's home to it.
        [path] if path == "~" || path.starts_with("~/") => a.path = app::expand_tilde(path),
        [path] if !path.is_empty() => a.path = PathBuf::from(path),
        [] | [_] => {
            return Err(format!("name the folder, like taskman project add ~/src/web\n\n{USAGE}"));
        }
        _ => return Err("add one project at a time, its path in quotes if it has spaces".into()),
    }
    if let Some(name) = &a.name {
        app::check_project_name(name)?;
    }
    if let Some(agent) = &a.agent
        && store::slug(agent).is_empty()
    {
        return Err("use letters or digits in the agent's name".into());
    }
    if a.role.is_some() && a.agent.is_none() {
        return Err(
            "--role is for the agent: taskman project add PATH --agent NAME --role TEXT".into()
        );
    }
    if a.cli.is_some() && a.agent.is_none() {
        return Err(
            "--codex is for the agent: taskman project add PATH --agent NAME --codex".into()
        );
    }
    a.role.as_deref().map_or(Ok(()), app::check_role)?;
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn args(v: &[&str]) -> Result<Args, String> {
        parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn takes_a_path_a_name_and_a_first_agent() {
        assert_eq!(args(&["web"]), Ok(Args { path: "web".into(), ..Args::default() }));
        assert_eq!(
            args(&["/src/web", "--name=Web", "--agent", "lead", "--role", " Plan the work "]),
            Ok(Args {
                path: "/src/web".into(),
                name: Some("Web".into()),
                agent: Some("lead".into()),
                role: Some("Plan the work".into()),
                cli: None,
            })
        );
        // A folder whose name starts with a dash, after `--`.
        assert_eq!(args(&["--", "-web"]).unwrap().path, Path::new("-web"));
        assert!(args(&[]).unwrap_err().starts_with("name the folder"));
        assert!(args(&[""]).unwrap_err().starts_with("name the folder"));
        assert!(args(&["a", "b"]).unwrap_err().contains("one project at a time"));
        assert!(args(&["web", "--role", "Plan"]).unwrap_err().starts_with("--role is for"));
        assert!(args(&["web", "--agent", "!!"]).unwrap_err().contains("letters or digits"));
        let codex = args(&["web", "--agent", "lead", "--codex"]).unwrap();
        assert_eq!(codex.cli, Some(Cli::Codex));
        assert!(args(&["web", "--codex"]).unwrap_err().starts_with("--codex is for"));
        assert!(args(&["web", "--agent", "a", "--role", &"x".repeat(20_001)]).is_err());
        // Quoted, so the shell left it.
        assert_eq!(args(&["~/src/acme web"]).unwrap().path, store::home().join("src/acme web"));
        assert_eq!(args(&["~"]).unwrap().path, store::home().join(""));
        assert_eq!(args(&["~ada/web"]).unwrap().path, Path::new("~ada/web"));
        assert!(args(&["web", "--tracker", "x"]).unwrap_err().starts_with("unknown option"));
    }

    /// A name is shown to the user as it will be saved, so one that would show as another is
    /// refused rather than cleaned.
    #[test]
    fn refuses_a_name_that_shows_as_another() {
        for name in
            ["we\nb", "we\u{200b}b", "\u{202e}bew", "a  b", " ", "web\u{200e}", "web\u{11a8}"]
        {
            let e = args(&["web", "--name", name]).unwrap_err();
            assert!(e.contains("name"), "{name:?}: {e}");
        }
        assert!(args(&["web", "--name", "Ünï web"]).is_ok());
    }

    /// Only a shell with neither of a session's variables is the user's own.
    #[test]
    fn says_which_session_asks() {
        assert_eq!(asker(None, false, None), None);
        let lead = Some("✦ lead".to_string());
        assert_eq!(asker(lead.clone(), true, Some("acme")).as_deref(), Some("✦ lead (acme)"));
        assert_eq!(asker(lead, false, None).as_deref(), Some("✦ lead"));
        assert_eq!(asker(None, true, Some("acme")).as_deref(), Some("a session (acme)"));
    }
}
