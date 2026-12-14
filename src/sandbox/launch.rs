//! A sandboxed session's launch, built from its preflight's answer (`preflight::Policy`) alone:
//! the settings that hold it in (`apply`), the flags it starts with (`flags`) and what its
//! environment (`env`). What each holds in, and why, is with it here.

use super::preflight::Policy;
use super::settings::PINNED;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;

/// The built-in tools a sandboxed session has (`--tools`): the file tools, the shell, search,
/// subagents, skills, MCP resources, waiting for its own background work and the tools sessions
/// message each other with. A list of what stays, so a tool a later CLI adds is off until it's
/// named here. Left off on purpose: the tools that act on the user's account or beyond this
/// machine (cloud agents, notifications, published pages), scheduling, plan mode and the question
/// dialog, which would wait on the user (a question is refused, not asked); LSP, whose servers
/// run the project's code outside the sandbox; and WebFetch, which fetches from the CLI's own
/// process, not through the sandbox's proxy. Both names of the subagent tool, as the CLI has used
/// each. MCP tools aren't built in: they stay behind permission.
pub const TOOLS: [&str; 22] = [
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "Glob",
    "Grep",
    "Bash",
    "Monitor",
    "TaskStop",
    "Yield",
    "WebSearch",
    "ToolSearch",
    "Task",
    "Agent",
    "Skill",
    "ReportFindings",
    "ListMcpResourcesTool",
    "ReadMcpResourceTool",
    "ReadMcpResourceDirTool",
    "McpTaskCheck",
    "ListAgents",
    "SendMessage",
];

/// Keeps Claude Code from gathering `git status` for the session's context: its own process runs
/// that git on the host, in the clone, whose `.git` the session writes, and `status` is the call
/// that reads files' contents, and so could run a filter the clone's configuration names (the
/// keys git's pins can't name, docs/design.md).
pub const NO_GIT_STATUS: (&str, &str) = ("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1");

/// Sets `value` at `path` in `settings`, making each object on the way, over whatever was there.
fn set(settings: &mut Value, path: &[&str], value: Value) {
    let Some((last, way)) = path.split_last() else { return };
    let mut at = settings;
    for key in way {
        if !at[*key].is_object() {
            at[*key] = json!({});
        }
        at = &mut at[*key];
    }
    at[*last] = value;
}

/// The paths of `ps` as the sandbox's settings take them. The preflight refuses a start with one
/// they can't hold; should one still get here, Err rather than leave it out, which would open a
/// hidden folder.
fn paths<'a>(ps: impl IntoIterator<Item = &'a PathBuf>) -> Result<Vec<&'a str>, String> {
    let mut out = Vec::new();
    for p in ps {
        let plain = super::plain(p).ok_or_else(|| {
            format!(
                "{} has a character the sandbox's settings can't hold (* ? [ ] {{ }} \\ or a line \
                 break)",
                crate::untrusted::path(p)
            )
        })?;
        out.push(plain);
    }
    out.dedup();
    Ok(out)
}

/// Adds to a sandboxed session's `--settings` what holds it in: every pinned value (`PINNED`),
/// what its commands may and may not read, the hosts they may reach and the variables they don't
/// see, and the permissions that hold its file tools to its clone.
pub fn apply(settings: &mut Value, p: &Policy) -> Result<(), String> {
    for (path, value) in PINNED {
        set(settings, path, json!(value));
    }
    // Hidden: the project's checkout, the temporary folders other Claude sessions share, the home
    // folder, the drives and the user's sockets. Opened inside those: its clone and what the
    // project lists as Also readable.
    let hidden = paths(p.checkout.iter().chain(&p.shared).chain(&p.hidden))?;
    set(settings, &["sandbox", "filesystem", "denyRead"], json!(hidden));
    let opened = paths([&p.folder, &p.real].into_iter().chain(&p.readable))?;
    set(settings, &["sandbox", "filesystem", "allowRead"], json!(opened));
    set(settings, &["sandbox", "network", "allowedDomains"], json!(p.hosts));
    let held: Vec<Value> =
        p.held.iter().map(|name| json!({ "name": name, "mode": "deny" })).collect();
    set(settings, &["sandbox", "credentials", "envVars"], json!(held));
    // Over any settings' `env` that sets it otherwise; the environment's alone loses to those.
    set(settings, &["env", NO_GIT_STATUS.0], json!(NO_GIT_STATUS.1));
    // Edits in its clone go through; what would ask is refused (`PINNED`), and it carries on.
    set(settings, &["permissions", "defaultMode"], json!("acceptEdits"));
    Ok(())
}

/// The arguments a sandboxed session starts with besides its settings: only the user's own Claude
/// settings, never the clone's (its hooks, MCP servers, skills and subagents would run outside the
/// sandbox, from files the session writes), and the built-in tools it keeps.
pub fn flags() -> Vec<String> {
    vec!["--setting-sources".into(), "user".into(), "--tools".into(), TOOLS.join(",")]
}

/// What a sandboxed session's environment changes from the TUI's, each set or, with None, taken
/// out: the preflight's (the filtered paths, git's pins), its own temporary folder, and no `git
/// status` in its context.
pub fn env(p: &Policy) -> Vec<(OsString, OsString)> {
    let tmp = p.temp_root.join(&p.temp).into_os_string();
    let mut changes = p.env.clone();
    changes.retain(|(k, _)| k != "TMPDIR" && k != "CLAUDE_CODE_TMPDIR");
    changes.push(("TMPDIR".into(), Some(tmp.clone())));
    changes.push(("CLAUDE_CODE_TMPDIR".into(), Some(tmp)));
    changes.push((NO_GIT_STATUS.0.into(), Some(NO_GIT_STATUS.1.into())));
    // The folder the TUI was in, which may be the project's hidden checkout, is no one's business.
    let mut out = p.base.clone();
    out.retain(|(k, _)| k != "PWD" && k != "OLDPWD");
    for (name, value) in changes {
        out.retain(|(k, _)| *k != name);
        if let Some(value) = value {
            out.push((name, value));
        }
    }
    out
}

/// What a sandboxed session's brief says of it, so it doesn't look for what isn't there or take a
/// refusal for something to work around.
pub fn brief(p: &Policy) -> String {
    let branch = match crate::untrusted::branch(&p.branch) {
        Some(b) => format!("branch {b}"),
        None => format!("its own branch ({})", crate::untrusted::BRANCH_LEFT_OUT),
    };
    format!(
        " This session runs sandboxed, in its own clone of the repository, {}, on {branch}: commit \
         your work there. Its commands and file tools write only this folder; the project's \
         checkout and your home folder are hidden, and hosts outside the sandbox's list are \
         refused. What is refused stays refused: nobody is asked, so don't try another way round, \
         and say at the end what the work still needs. There is no question dialog or plan mode: \
         put a question to the user in your reply. taskman's commands (taskman status and the \
         rest) aren't available here. The repository's CLAUDE.md files and .claude folder aren't \
         loaded for you: read CLAUDE.md, and any it points to, before you start.",
        crate::untrusted::path(&p.folder)
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jail::Programs;

    pub(crate) fn policy() -> Policy {
        Policy {
            folder: "/work/clones/ENG-52".into(),
            real: "/work/clones/ENG-52".into(),
            record: "0123456789abcdef0123456789abcdef".into(),
            branch: "eng-52".into(),
            checkout: vec!["/work/acme".into(), "/srv/acme".into()],
            hidden: vec!["/home/tester".into(), "/run/user/1000".into()],
            temp_root: "/tmp/taskman-1000-0123456789abcdef".into(),
            temp: "fedcba9876543210".into(),
            shared: vec!["/tmp/claude-1000".into()],
            claude: "/usr/bin/claude".into(),
            programs: Programs { git: "/usr/bin/git".into(), bwrap: "/usr/bin/bwrap".into() },
            socat: "/usr/bin/socat".into(),
            base: vec![
                ("PATH".into(), "/usr/bin:/work/clones/ENG-52/bin".into()),
                ("HOME".into(), "/home/tester".into()),
                ("GIT_CONFIG_PARAMETERS".into(), "'core.pager'='less'".into()),
                ("PWD".into(), "/work/acme".into()),
                ("OLDPWD".into(), "/work".into()),
            ],
            env: vec![
                ("PATH".into(), Some("/usr/bin".into())),
                ("GIT_CONFIG_PARAMETERS".into(), None),
                ("TMPDIR".into(), Some("/elsewhere".into())),
            ],
            readable: vec!["/home/tester/notes".into()],
            hosts: vec!["registry.example.com".into()],
            held: vec!["ACME_TOKEN".into()],
        }
    }

    /// Every pinned value is in the settings as pinned, whatever the settings held before.
    #[test]
    fn sets_every_pinned_value() {
        let mut settings =
            json!({ "sandbox": { "enabled": false, "network": [] }, "permissions": 1 });
        apply(&mut settings, &policy()).unwrap();
        for (path, value) in PINNED {
            let at = path.iter().fold(&settings, |v, k| &v[*k]);
            assert_eq!(at, &json!(value), "{}", path.join("."));
        }
    }

    #[test]
    fn hides_what_the_policy_hides_and_opens_its_clone_and_readable_folders() {
        let mut settings = json!({ "hooks": { "Stop": [] } });
        apply(&mut settings, &policy()).unwrap();
        let fs = &settings["sandbox"]["filesystem"];
        let hidden = json!([
            "/work/acme",
            "/srv/acme",
            "/tmp/claude-1000",
            "/home/tester",
            "/run/user/1000"
        ]);
        assert_eq!(fs["denyRead"], hidden);
        assert_eq!(fs["allowRead"], json!(["/work/clones/ENG-52", "/home/tester/notes"]));
        assert_eq!(
            settings["sandbox"]["network"]["allowedDomains"],
            json!(["registry.example.com"])
        );
        let held = json!([{ "name": "ACME_TOKEN", "mode": "deny" }]);
        assert_eq!(settings["sandbox"]["credentials"]["envVars"], held);
        assert_eq!(settings["permissions"]["defaultMode"], "acceptEdits");
        assert_eq!(settings["hooks"], json!({ "Stop": [] }), "the rest is left as it was");
        // A path the settings can't hold is never left out, which would open what it hides.
        for odd in ["/tmp/build[1]/claude-1000", "relative/claude-1000"] {
            let mut p = policy();
            p.shared = vec![odd.into()];
            let why = apply(&mut json!({}), &p).unwrap_err();
            assert!(why.contains("can't hold"), "{why}");
        }
        let mut p = policy();
        p.folder = "/work/clones/ENG-*".into();
        assert!(apply(&mut json!({}), &p).is_err(), "the clone's folder");
    }

    #[test]
    fn gives_the_session_its_own_temporary_folder_and_the_filtered_environment() {
        let env = env(&policy());
        let got = |k: &str| {
            env.iter().filter(|(n, _)| n == k).map(|(_, v)| v.clone()).collect::<Vec<_>>()
        };
        let tmp = OsString::from("/tmp/taskman-1000-0123456789abcdef/fedcba9876543210");
        assert_eq!(got("TMPDIR"), std::slice::from_ref(&tmp), "once, the session's own");
        assert_eq!(got("CLAUDE_CODE_TMPDIR"), [tmp]);
        assert_eq!(got("PATH"), ["/usr/bin"], "the policy's, over what it was");
        assert_eq!(got("HOME"), ["/home/tester"], "the rest of the judged environment");
        assert!(got("GIT_CONFIG_PARAMETERS").is_empty(), "taken out");
        assert_eq!(got(NO_GIT_STATUS.0), [NO_GIT_STATUS.1]);
        let flags = flags();
        assert_eq!(flags[..2], ["--setting-sources", "user"]);
        assert!(!flags[3].split(',').any(|t| t == "WebFetch" || t == "AskUserQuestion"));
    }
}
