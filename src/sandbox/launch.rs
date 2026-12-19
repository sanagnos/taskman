//! A sandboxed session's launch, built from its preflight's answer (`preflight::Policy`) alone:
//! the settings that hold it in (`apply`), the flags it starts with (`flags`) and what its
//! environment (`env`). What each holds in, and why, is with it here.

use super::preflight::Policy;
use super::settings::PINNED;
use serde_json::{Value, json};
use std::path::PathBuf;

/// The built-in tools a sandboxed session has (`--tools`): the file tools, the shell, search,
/// subagents, skills, MCP resources and waiting for its own background work. A list of what
/// stays, so a tool a later CLI adds is off until it's named here. Left off on purpose: the tools
/// that act on the user's account or beyond this machine (cloud agents, notifications, published
/// pages), scheduling, plan mode and the question dialog, which would wait on the user (a
/// question is refused, not asked); LSP, whose servers run the project's code outside the
/// sandbox; WebFetch, which fetches from the CLI's own process, not through the sandbox's proxy;
/// and ListAgents, as the cage keeps the session's registry and socket its own, so no other
/// session is there to list (SendMessage stays, for its own subagents, and reaches no other
/// session). Both names of the subagent tool, as the CLI has used each. MCP tools aren't built in:
/// they stay behind permission.
pub const TOOLS: [&str; 21] = [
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

/// What a sandboxed session's commands and file tools don't read in its cage, though the CLI does:
/// Claude Code's folder (the login, and the clone's own entries), its seeded `.claude.json` and
/// the outbox its hooks write. Each as given and resolved (`hook::forms`), as a rule matches
/// either.
fn kept_from_tools(p: &Policy) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let c = &p.cage;
    let roots = [c.cfg.clone(), c.places.outbox()];
    let folders = roots.iter().flat_map(|f| crate::hook::forms(f)).collect();
    (folders, crate::hook::forms(&c.home.join(".claude.json")))
}

/// Adds to a sandboxed session's `--settings` what holds it in, inside its cage: every pinned
/// value (`PINNED`); what its commands don't read and the only folders they write (its clone, its
/// caches and its `/tmp`), the hosts they may reach and the variables they don't see; the
/// permissions that keep its file tools off what the CLI keeps (`kept_from_tools`), with
/// `Read` and `Edit` rules alone, as an `Edit` rule covers every tool that writes files; no mode
/// that bypasses them; and every plugin the user's settings name turned off.
pub fn apply(settings: &mut Value, p: &Policy) -> Result<(), String> {
    for (path, value) in PINNED {
        set(settings, path, value.json());
    }
    // Over any of the user's settings' `env` that sets one otherwise; the environment's alone
    // loses to those.
    for (name, value) in super::settings::ENV_PINNED {
        set(settings, &["env", name], json!(value));
    }
    let (folders, files) = kept_from_tools(p);
    let hidden = paths(folders.iter().chain(&files))?;
    set(settings, &["sandbox", "filesystem", "denyRead"], json!(hidden));
    let (cache, tmp) = (p.cage.places.cache(), PathBuf::from("/tmp"));
    let written = paths([&p.folder, &cache, &tmp])?;
    set(settings, &["sandbox", "filesystem", "allowWrite"], json!(written));
    set(settings, &["sandbox", "network", "allowedDomains"], json!(p.hosts));
    let folders = folders.iter().filter_map(|f| crate::hook::pattern(f, true));
    let files = files.iter().filter_map(|f| crate::hook::pattern(f, false));
    let deny: Vec<String> =
        (folders.chain(files)).flat_map(|r| [format!("Read({r})"), format!("Edit({r})")]).collect();
    set(settings, &["permissions", "deny"], json!(deny));
    let off: serde_json::Map<String, Value> =
        p.plugins.iter().map(|name| (name.clone(), json!(false))).collect();
    set(settings, &["enabledPlugins"], Value::Object(off));
    let held: Vec<Value> =
        p.held.iter().map(|name| json!({ "name": name, "mode": "deny" })).collect();
    set(settings, &["sandbox", "credentials", "envVars"], json!(held));
    Ok(())
}

/// The arguments a sandboxed session starts with besides its settings: only the user's own Claude
/// settings, never the clone's (its hooks, MCP servers, skills and subagents would run outside the
/// sandbox, from files the session writes), and the built-in tools it keeps.
pub fn flags() -> Vec<String> {
    let mut flags = vec!["--setting-sources".into(), "user".into(), "--tools".into()];
    flags.push(TOOLS.join(","));
    // No MCP server but the ones given, and none is: not the clone's `.mcp.json`.
    flags.extend(["--strict-mcp-config".into(), "--mcp-config".into()]);
    flags.push(r#"{"mcpServers":{}}"#.into());
    flags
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
         your work there, and taskman brings it to the user's repository. It can't push: the user \
         pushes from their own checkout. Its commands and file tools write only this folder, the \
         session's own /tmp and its tool caches; the project's checkout and most of your home \
         folder are hidden, and hosts outside the sandbox's list are refused. What is refused \
         stays refused: nobody is asked, so don't try another way round, and say at the end what \
         the work still needs. There is no question dialog or plan mode: put a question to the \
         user in your reply. taskman's commands (taskman status and the rest) aren't available \
         here, and this session can't message other sessions, nor they it. The repository's \
         CLAUDE.md files and .claude folder aren't loaded for you: read CLAUDE.md, and any it \
         points to, before you start.",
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
            toolchains: Vec::new(),
            left_out: Vec::new(),
            absent: Vec::new(),
            hosts: vec!["registry.example.com".into()],
            held: vec!["ACME_TOKEN".into()],
            plugins: vec!["lint@acme".into()],
            cage: crate::sandbox::cage::CageInputs {
                taskman: "/usr/bin/taskman".into(),
                bwrap: "/usr/bin/bwrap".into(),
                home: "/home/tester".into(),
                places: crate::sandbox::cage::Places {
                    root: "/state/taskman/clones/0123456789abcdef0123456789abcdef".into(),
                },
                cfg: "/home/tester/.claude".into(),
                config: vec![crate::sandbox::cage::Mount::Bind {
                    from: "/home/tester/.claude".into(),
                    to: "/home/tester/.claude".into(),
                }],
                clone: "/work/clones/ENG-52".into(),
                programs: vec!["/usr/bin/claude".into(), "/usr/bin/taskman".into()],
                cli: vec!["/usr/bin/claude".into()],
                look: crate::sandbox::cage::Look::default(),
                env: vec![
                    ("PATH".into(), "/usr/bin".into()),
                    ("HOME".into(), "/home/tester".into()),
                    ("TERM".into(), "xterm".into()),
                ],
            },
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
            assert_eq!(at, &value.json(), "{}", path.join("."));
        }
        for (name, value) in crate::sandbox::settings::ENV_PINNED {
            assert_eq!(settings["env"][name], json!(value), "env.{name}");
        }
    }

    /// The cage shows what the CLI keeps (its folder, its seeded file and the outbox), so its
    /// commands and file tools are kept from them; its commands write only the clone, its caches
    /// and `/tmp`; and the plugins the user's settings name are turned off.
    #[test]
    fn keeps_its_tools_off_what_the_cli_keeps_and_writes_only_its_own() {
        let mut settings = json!({ "hooks": { "Stop": [] } });
        apply(&mut settings, &policy()).unwrap();
        let fs = &settings["sandbox"]["filesystem"];
        let outbox = "/state/taskman/clones/0123456789abcdef0123456789abcdef/outbox";
        let kept = json!(["/home/tester/.claude", outbox, "/home/tester/.claude.json"]);
        assert_eq!(fs["denyRead"], kept);
        assert!(fs["allowRead"].is_null(), "the cage shows only what it may read");
        let cache = "/state/taskman/clones/0123456789abcdef0123456789abcdef/cache";
        assert_eq!(fs["allowWrite"], json!(["/work/clones/ENG-52", cache, "/tmp"]));
        let rules = |p: &str| [format!("Read({p})"), format!("Edit({p})")];
        let deny: Vec<String> = [
            rules("//home/tester/.claude/**"),
            rules(&format!("/{outbox}/**")),
            rules("//home/tester/.claude.json"),
        ]
        .concat();
        assert_eq!(settings["permissions"]["deny"], json!(deny));
        assert_eq!(settings["permissions"]["disableBypassPermissionsMode"], "disable");
        assert_eq!(settings["enabledPlugins"], json!({ "lint@acme": false }));
        assert_eq!(
            settings["sandbox"]["network"]["allowedDomains"],
            json!(["registry.example.com"])
        );
        let held = json!([{ "name": "ACME_TOKEN", "mode": "deny" }]);
        assert_eq!(settings["sandbox"]["credentials"]["envVars"], held);
        assert_eq!(settings["permissions"]["defaultMode"], "acceptEdits");
        assert_eq!(settings["hooks"], json!({ "Stop": [] }), "the rest is left as it was");
        // A path the settings can't hold is never left out, which would open what it hides.
        // (One that isn't a full path never gets here: the cage refuses it, `cage::build`.)
        for odd in ["/home/build[1]/.claude", "/home/a*/.claude"] {
            let mut p = policy();
            p.cage.cfg = odd.into();
            let why = apply(&mut json!({}), &p).unwrap_err();
            assert!(why.contains("can't hold"), "{why}");
        }
        let mut p = policy();
        p.folder = "/work/clones/ENG-*".into();
        assert!(apply(&mut json!({}), &p).is_err(), "the clone's folder");
    }

    #[test]
    fn starts_with_the_users_settings_alone_and_no_mcp_server() {
        let flags = flags();
        assert_eq!(flags[..2], ["--setting-sources", "user"]);
        assert!(!flags[3].split(',').any(|t| t == "WebFetch" || t == "AskUserQuestion"));
        assert_eq!(flags[4..], ["--strict-mcp-config", "--mcp-config", r#"{"mcpServers":{}}"#]);
    }
}
