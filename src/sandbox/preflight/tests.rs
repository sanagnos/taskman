use super::*;
use crate::clone::tests::record;

pub(crate) fn snapshot() -> Snapshot {
    let r = record(Stage::Ready);
    Snapshot {
        name: "ENG-52".into(),
        cli: Cli::Claude,
        program: "claude".into(),
        repo: "/work/acme".into(),
        inside: false,
        cwd: r.path.clone(),
        clone_id: Some(r.id.clone()),
        clones: vec![r.path.clone()],
        others: Vec::new(),
        projects: Vec::new(),
        record: Some(r),
        held: None,
        readable: Vec::new(),
        hosts: Vec::new(),
        links: Vec::new(),
        accounts: vec!["ACME_TOKEN_SOURCE".into()],
        write: WriteList::new(&[]),
        env: vec![("PATH".into(), "/usr/bin".into()), ("HOME".into(), "/home/tester".into())],
        home: "/home/tester".into(),
        claude_home: "/home/tester/.claude".into(),
        claude_json: vec!["/home/tester/.claude.json".into()],
        own: vec!["/home/tester/.local/state/taskman".into(), "/home/tester/.claude".into()],
        exe: "/usr/bin/taskman".into(),
    }
}

fn folder_look() -> FolderLook {
    FolderLook {
        git_dir: Ok(()),
        resolved: Some("/work/clones/ENG-52".into()),
        found: Some(Found::Ours { token: true, sealed: false }),
        dot_git: true,
    }
}

pub(crate) fn machine_look() -> MachineLook {
    let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
    MachineLook {
        claude: Ok("/usr/bin/claude".into()),
        kind: Ok(None),
        version: Some("2.1.346".into()),
        writable: vec![
            "/work/clones/ENG-52".into(),
            "/home/tester/.local/state/taskman/clones".into(),
        ],
        programs: Ok(Programs { git: "/usr/bin/git".into(), bwrap: "/usr/bin/bwrap".into() }),
        socat: Ok("/usr/bin/socat".into()),
        exe: Some("/usr/bin/taskman".into()),
        probe: Ok(true),
        jail: None,
        userns: None,
        layout: None,
        drives: Ok(Vec::new()),
        settings: Vec::new(),
        drop_ins: Ok(()),
        managed_mcp: Vec::new(),
        claude_json: vec![Ok(None)],
        author: ("Eng".into(), "eng@example.com".into()),
        gits: Ok(Vec::new()),
        seen: Seen::from([
            there("/usr/bin"),
            there("/work/acme"),
            there("/home/tester"),
            there("/home/tester/notes"),
            there("/work/clones/ENG-52"),
        ]),
    }
}

#[test]
fn a_ready_clone_of_its_own_passes_the_folder_steps() {
    assert_eq!(judge_folder(&snapshot(), &folder_look()), Ok(()));
}

#[test]
fn each_folder_step_refuses_what_it_cant_tell_or_isnt_so() {
    let refused = |s: &Snapshot, l: &FolderLook, said: &str| {
        let why = judge_folder(s, l).unwrap_err();
        assert!(why.contains(said), "{why}");
    };
    let (s, mut l) = (snapshot(), folder_look());
    l.git_dir = Err("couldn't tell; press Enter to try again".into());
    refused(&s, &l, "press Enter to try again");
    let mut s = snapshot();
    s.inside = true;
    refused(&s, &folder_look(), "Folder is Inside");
    let mut s = snapshot();
    s.clone_id = None;
    refused(&s, &folder_look(), "added before Sandbox was on");
    // Its record gone, or held as one taskman can't use: never said to be from before.
    let mut s = snapshot();
    s.record = None;
    refused(&s, &folder_look(), "its clone's record is gone from tickets.json");
    s.held = Some("its clone's record in tickets.json can't be used (no path)".into());
    let why = judge_folder(&s, &folder_look()).unwrap_err();
    assert!(why.contains("can't be used (no path)") && !why.contains("before"), "{why}");
    let mut s = snapshot();
    s.clone_id = Some("ffffffffffffffff".into());
    refused(&s, &folder_look(), "isn't its own");
    for stage in [Stage::Reserved, Stage::Cloning, Stage::Closing, Stage::Kept, Stage::Abandoned] {
        let mut s = snapshot();
        s.record.as_mut().unwrap().stage = stage;
        refused(&s, &folder_look(), "isn't ready");
    }
    let mut s = snapshot();
    s.cwd = "/work/acme".into();
    refused(&s, &folder_look(), "outside its clone");
    let mut l = folder_look();
    l.resolved = Some("/elsewhere".into());
    refused(&snapshot(), &l, "leads somewhere other");
    l.resolved = None;
    refused(&snapshot(), &l, "leads somewhere other");
    let mut l = folder_look();
    l.dot_git = false;
    refused(&snapshot(), &l, "isn't a folder");
    // A clone whose path, as written or where it leads, a rule would read as a pattern.
    for c in ["*", "?", "[", "]", "{", "}"] {
        let mut s = snapshot();
        let r = s.record.as_mut().unwrap();
        r.path = format!("/work/clones/ENG{c}52").into();
        s.cwd = r.path.clone();
        refused(&s, &folder_look(), "read as a pattern");
        let mut s = snapshot();
        let r = s.record.as_mut().unwrap();
        r.real = format!("/work/real{c}/ENG-52").into();
        let mut l = folder_look();
        l.resolved = Some(r.real.clone());
        refused(&s, &l, "read as a pattern");
    }
    for (found, said) in [
        (Found::Other, "can't tell is its own"),
        (Found::Absent, "is gone"),
        (Found::Ours { token: true, sealed: true }, "is sealed"),
        (Found::Unknown("is its drive mounted?".into()), "drive mounted"),
    ] {
        let mut l = folder_look();
        l.found = Some(found);
        refused(&snapshot(), &l, said);
    }
    // Without a birth time, the identity alone can't tell: the token must be there too.
    let mut s = snapshot();
    s.record.as_mut().unwrap().identity =
        Some(crate::clone::Identity { ino: 2, birth: None, device: None });
    let mut l = folder_look();
    l.found = Some(Found::Ours { token: false, sealed: false });
    refused(&s, &l, "can't tell is its own");
    l.found = Some(Found::Ours { token: true, sealed: false });
    assert_eq!(judge_folder(&s, &l), Ok(()));
}

#[test]
fn a_machine_that_holds_the_session_in_gives_its_policy() {
    let mut s = snapshot();
    s.readable = vec!["~/notes".into()];
    s.hosts = vec!["Example.com:8443".into()];
    s.env.push(("ACME_API_KEY".into(), "x".into()));
    s.env.push(("GIT_AUTHOR_NAME".into(), "x".into()));
    s.env.push(("TASKMAN_TICKET".into(), "ENG-9".into()));
    let p = judge_machine(&s, &machine_look()).unwrap();
    // It starts from what was judged, with nothing of taskman's.
    let names: Vec<_> = p.base.iter().map(|(k, _)| k.to_str().unwrap()).collect();
    assert_eq!(names, ["PATH", "HOME", "ACME_API_KEY", "GIT_AUTHOR_NAME"]);
    assert_eq!(p.folder, PathBuf::from("/work/clones/ENG-52"));
    assert_eq!((p.record.as_str(), p.branch.as_str()), ("0123456789abcdef", "eng-52"));
    assert_eq!(p.readable, [PathBuf::from("/home/tester/notes")]);
    assert_eq!(p.hosts, ["example.com:8443"]);
    assert_eq!(p.held, ["ACME_TOKEN_SOURCE", "ACME_API_KEY"]);
    let set = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(set("GIT_CONFIG_KEY_0"), Some(Some("core.fsmonitor".into())));
    assert_eq!(set("GIT_CONFIG_PARAMETERS"), Some(None));
    assert_eq!(set("PATH"), None, "a PATH that's all safe is left as it is");
    assert_eq!(p.claude, PathBuf::from("/usr/bin/claude"), "not the CLI the version came from");
    assert_eq!(p.real, PathBuf::from("/work/clones/ENG-52"));
    // Its cage, from the same: made ready later (`ready`), on what the CLI reads.
    let c = &p.cage;
    assert_eq!(
        (c.taskman.to_str(), c.bwrap.to_str()),
        (Some("/usr/bin/taskman"), Some("/usr/bin/bwrap"))
    );
    assert_eq!(
        (c.home.to_str(), c.cfg.to_str()),
        (Some("/home/tester"), Some("/home/tester/.claude"))
    );
    assert_eq!(c.clone, p.folder);
    let own = crate::clone::own_folder(s.write.state(), "0123456789abcdef");
    assert_eq!(c.places.root, own);
    assert_eq!(c.env, p.base);
    assert!(c.cli.is_empty() && c.programs.is_empty() && c.config.is_empty());
}

/// The toolchain folders are judged as "Also readable" is: one that holds another ticket's
/// worktree, or a CLI's own files, is left out, saying why, and never refuses the start, as the
/// user didn't name it; one that passes is shown where it leads; one that isn't there, neither.
#[test]
fn a_toolchain_folder_that_holds_what_no_session_is_given_is_left_out() {
    let p = |s: &str| PathBuf::from(s);
    let there = |s: &str| (p(s), Some(p(s)));
    let mut s = snapshot();
    s.others = vec![p("/opt/worktrees/acme-ENG-9")];
    s.own.push(p("/snap/codex"));
    let mut l = machine_look();
    for (path, real) in [
        there("/opt"),
        there("/snap"),
        there("/home/tester/.rustup"),
        (p("/home/tester/.cargo/bin"), Some(p("/srv/cargo/bin"))),
        there("/srv/cargo/bin"),
        (p("/nix/store"), None),
    ] {
        l.seen.insert(path, real);
    }
    let policy = judge_machine(&s, &l).unwrap();
    assert_eq!(policy.toolchains, [p("/srv/cargo/bin"), p("/home/tester/.rustup")]);
    let why = |s: &str| s.to_string();
    assert_eq!(
        policy.left_out,
        [
            (p("/opt"), why("it holds a project's checkout, a worktree or a clone")),
            (p("/snap"), why("it holds taskman's or a CLI's own files")),
        ]
    );
}

/// The last step makes the cage ready on the machine: the clone's own folders and home files,
/// git's author as the user set it, the config folder's mounts as it is now, and the CLI where
/// its link leads, a script with its package's folder, which it loads files from.
#[test]
fn the_cage_is_made_ready_for_the_cli_found() {
    use crate::sandbox::cage::Mount;
    let root = crate::store::scratch::dir().join("ready-cage");
    let cfg = root.join("home/.claude");
    std::fs::create_dir_all(cfg.join("agents")).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    std::fs::create_dir_all(root.join("clone")).unwrap();
    // An npm install's CLI: a script in its package, linked from a bin folder.
    let package = root.join("lib/node_modules/claude-code");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("cli.js"), "#!/usr/bin/env node\n").unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::os::unix::fs::symlink(package.join("cli.js"), root.join("bin/claude")).unwrap();
    let mut s = snapshot();
    (s.home, s.claude_home) = (root.join("home"), cfg.clone());
    s.claude_json = vec![root.join("home/.claude.json")];
    let mut p = crate::sandbox::launch::tests::policy();
    p.claude = root.join("bin/claude");
    p.readable = Vec::new();
    p.cage.places.root = root.join("own");
    (p.cage.home, p.cage.cfg, p.cage.clone) = (root.join("home"), cfg.clone(), root.join("clone"));
    // What the last start's session left in its outbox, but its Stop counter, goes.
    let outbox = p.cage.places.outbox();
    std::fs::create_dir_all(&outbox).unwrap();
    for name in ["stop", "state", "cost.x", "junk"] {
        std::fs::write(outbox.join(name), "1").unwrap();
    }
    // The node the preflight judged, elsewhere than any folder the cage's PATH would show.
    let node = root.join("node-judged/node");
    std::fs::create_dir_all(node.parent().unwrap()).unwrap();
    std::fs::write(&node, b"\x7fELF").unwrap();
    let mut look = machine_look();
    look.kind = Ok(Some(node.clone()));
    // Judged a program, it's changed into a script since: refused.
    let why = ready(&s, &machine_look(), p.clone()).unwrap_err();
    assert!(why.contains("changed while it was checked"), "{why}");
    let p = ready(&s, &look, p).unwrap();
    let left: Vec<_> =
        std::fs::read_dir(&outbox).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["stop"]);
    let c = &p.cage;
    let real = |path: PathBuf| std::fs::canonicalize(path).unwrap();
    // Node runs cli.js: its `#!` line, which would look for node on the cage's PATH, never does.
    assert_eq!(
        c.cli,
        [node.clone().into_os_string(), real(package.join("cli.js")).into_os_string()]
    );
    assert_eq!(
        c.programs,
        [real(package.clone()), node.clone(), PathBuf::from("/usr/bin/taskman")]
    );
    let git = std::fs::read_to_string(c.places.gitconfig()).unwrap();
    assert_eq!(git, "[user]\n\tname = \"Eng\"\n\temail = \"eng@example.com\"\n");
    assert!(c.places.outbox().is_dir() && c.places.cache().is_dir());
    assert!(
        c.config.contains(&Mount::ReadOnly { from: cfg.join("agents"), to: cfg.join("agents") })
    );
    assert!(c.config.contains(&Mount::ReadOnly {
        from: cfg.join("settings.json"),
        to: cfg.join("settings.json")
    }));
    // A program of its own is shown as it is, where its link leads.
    let binary = root.join("bin/claude-native");
    std::fs::write(&binary, b"\x7fELF").unwrap();
    let mut q = p.clone();
    q.claude = binary.clone();
    let q = ready(&s, &machine_look(), q).unwrap();
    assert_eq!(q.cage.programs[0], real(binary.clone()));
    assert_eq!(q.cage.cli, [real(binary.clone()).into_os_string()]);
    // Judged a script run by node, it's changed into a program since: refused.
    let mut q = p.clone();
    q.claude = binary;
    assert!(ready(&s, &look, q).unwrap_err().contains("changed while it was checked"));
    // A config folder that isn't there refuses the start.
    let mut q = p.clone();
    q.cage.cfg = root.join("none");
    assert!(ready(&s, &look, q).unwrap_err().contains("couldn't list"));
}

/// The CLI is a program (ELF), or Claude Code's `cli.js` with node, a program found apart from
/// what sessions write; a script, such as a version manager's shim, refuses, as does `cli.js` run
/// by a node that's a script or isn't found.
#[test]
fn the_cli_is_a_program_or_node_with_claude_codes_cli_js() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::store::scratch::dir();
    let (bin, pkg) = (dir.join("bin"), dir.join("lib/node_modules/@anthropic-ai/claude-code"));
    for d in [&bin, &pkg] {
        std::fs::create_dir_all(d).unwrap();
    }
    let elf = b"\x7fELF\x02\x01\x01\0rest of a program";
    let path = bin.as_os_str();
    let kind = |claude: &Path| cli_kind(claude, path, &[]);
    std::fs::write(bin.join("claude"), elf).unwrap();
    assert_eq!(kind(&bin.join("claude")), Ok(None));
    // A version manager's shim, or any other script.
    std::fs::write(bin.join("shim"), "#!/bin/sh\nexec mise x -- claude \"$@\"\n").unwrap();
    let why = kind(&bin.join("shim")).unwrap_err();
    assert!(why.contains("isn't Claude Code's program but a script"), "{why}");
    assert!(why.contains("install Claude Code's native build"), "{why}");
    // An npm install: a link to its package's cli.js, which node runs.
    std::fs::write(pkg.join("cli.js"), "#!/usr/bin/env node\nimport './x.js'\n").unwrap();
    std::os::unix::fs::symlink(pkg.join("cli.js"), bin.join("npm-claude")).unwrap();
    // Only Claude Code's package's: its package.json names it.
    for named in [None, Some(r#"{"name":"left-pad"}"#), Some("{")] {
        let _ = std::fs::remove_file(pkg.join("package.json"));
        if let Some(text) = named {
            std::fs::write(pkg.join("package.json"), text).unwrap();
        }
        let why = kind(&bin.join("npm-claude")).unwrap_err();
        assert!(why.contains("isn't Claude Code's program but a script"), "{named:?}: {why}");
    }
    std::fs::write(pkg.join("package.json"), r#"{"name":"@anthropic-ai/claude-code"}"#).unwrap();
    let why = kind(&bin.join("npm-claude")).unwrap_err();
    assert!(why.contains("needs node"), "{why}");
    std::fs::write(bin.join("node"), "#!/bin/sh\nexec node22 \"$@\"\n").unwrap();
    std::fs::set_permissions(bin.join("node"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let why = kind(&bin.join("npm-claude")).unwrap_err();
    assert!(why.contains("runs node for Claude Code"), "{why}");
    // A version manager's shim: a link to its own program, which picks what to run by its name.
    let tools = dir.join("tools");
    std::fs::create_dir_all(tools.join("node-22/bin")).unwrap();
    let program = |p: &Path| {
        std::fs::write(p, elf).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    program(&tools.join("mise"));
    std::fs::remove_file(bin.join("node")).unwrap();
    std::os::unix::fs::symlink(tools.join("mise"), bin.join("node")).unwrap();
    let why = kind(&bin.join("npm-claude")).unwrap_err();
    assert!(why.contains("which isn't node but another program"), "{why}");
    // The node judged, where it leads, is what the cage runs: named node or nodejs.
    for name in ["node", "nodejs"] {
        let real = tools.join("node-22/bin").join(name);
        program(&real);
        std::fs::remove_file(bin.join("node")).unwrap();
        std::os::unix::fs::symlink(&real, bin.join("node")).unwrap();
        let real = std::fs::canonicalize(real).unwrap();
        assert_eq!(kind(&bin.join("npm-claude")), Ok(Some(real)), "{name}");
    }
    // A script run by node that isn't Claude Code's cli.js.
    std::fs::write(pkg.join("other.js"), "#!/usr/bin/env node\n").unwrap();
    assert!(kind(&pkg.join("other.js")).is_err());
}

/// The CLI is found apart from the folders a session can write, and that's the one launched: a
/// bare name on `PATH` skips a folder in the clone, a full path is taken as it is unless a session
/// can write it, and a relative one refuses.
#[test]
fn the_cli_is_found_apart_from_what_a_session_can_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::store::scratch::dir().join("find-cli");
    let _ = std::fs::remove_dir_all(&dir);
    let (clone, safe) = (dir.join("clone/bin"), dir.join("bin"));
    for d in [&clone, &safe] {
        std::fs::create_dir_all(d).unwrap();
        let exe = d.join("claude");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let writable = [dir.join("clone")];
    let path = std::env::join_paths([&clone, &safe]).unwrap();
    let found = std::fs::canonicalize(safe.join("claude")).unwrap();
    assert_eq!(find_cli("claude", &path, &writable).as_ref(), Ok(&found));
    let full = found.to_str().unwrap();
    assert_eq!(find_cli(full, OsStr::new(""), &writable).as_ref(), Ok(&found));
    let inside = clone.join("claude");
    let why = find_cli(inside.to_str().unwrap(), &path, &writable).unwrap_err();
    assert!(why.contains("a sandboxed session can write"), "{why}");
    let why = find_cli("bin/claude", &path, &writable).unwrap_err();
    assert!(why.contains("isn't a full path or a bare name"), "{why}");
    let why = find_cli("claude", clone.as_os_str(), &writable).unwrap_err();
    assert!(why.contains("isn't installed where taskman can find it"), "{why}");
}

/// At its launch, a session's clone is judged again as it is then: changed since the preflight,
/// it stops the start.
#[test]
fn a_launch_checks_the_clone_again() {
    let dir = crate::store::scratch::dir().join("at-launch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let mut r = record(Stage::Ready);
    (r.path, r.real) = (dir.join("clone"), dir.join("clone"));
    let mut p = judge_machine(&snapshot(), &machine_look()).unwrap();
    // A policy judged for another record, or another folder, is never started from.
    let why = at_launch(&r, &p).unwrap_err();
    assert!(why.contains("its clone changed"), "{why}");
    (p.folder, p.record) = (r.path.clone(), r.id.clone());
    assert!(at_launch(&r, &p).is_err(), "a clone with no folder");
    // The record's clone, its token in its `.git`.
    std::fs::create_dir_all(r.path.join(".git")).unwrap();
    std::fs::write(r.path.join(".git").join(crate::clone::TOKEN_FILE), &r.token).unwrap();
    let folder =
        crate::jail::open_at(None, r.path.as_os_str(), libc::O_RDONLY | libc::O_DIRECTORY).unwrap();
    r.identity = Some(crate::clone::identity(&folder).unwrap());
    assert_eq!(at_launch(&r, &p), Ok(()));
    let mut other = r.clone();
    other.id = "fedcba9876543210".into();
    assert!(at_launch(&other, &p).unwrap_err().contains("its clone changed"));
    // Its `.git` replaced by a file: with its token gone, the clone is told by its birth time.
    // Where the file system keeps none (tmpfs on some kernels), it can't be told at all, which
    // refuses before `.git` is looked at, so that part isn't tested there.
    std::fs::remove_dir_all(r.path.join(".git")).unwrap();
    std::fs::write(r.path.join(".git"), "gitdir: /elsewhere").unwrap();
    let why = at_launch(&r, &p).unwrap_err();
    if crate::clone::has_birth(&r) {
        assert!(why.contains("isn't a folder"), "{why}");
    } else {
        assert!(why.contains("can't tell"), "{why}");
    }
}

#[test]
fn each_machine_step_refuses_in_order() {
    let refused = |s: &Snapshot, l: &MachineLook, said: &str| {
        let why = judge_machine(s, l).unwrap_err();
        assert!(why.contains(said), "{why}");
    };
    let s = snapshot();
    let mut l = machine_look();
    l.claude =
        Err("/work/clones/ENG-52/claude is in a folder a sandboxed session can write".into());
    refused(&s, &l, "a sandboxed session can write");
    let mut l = machine_look();
    l.kind = Err("/usr/bin/claude isn't Claude Code's program but a script".into());
    refused(&s, &l, "isn't Claude Code's program but a script");
    for (version, said) in [(None, "didn't say its version"), (Some("2.1.345"), "is older than")] {
        let mut l = machine_look();
        l.version = version.map(String::from);
        refused(&s, &l, said);
    }
    let mut c = snapshot();
    c.cli = Cli::Codex;
    refused(
        &c,
        &machine_look(),
        "run Claude Code, not Codex: choose Claude Code for this project, or turn Sandbox off",
    );
    let mut l = machine_look();
    l.programs = Err("bubblewrap isn't installed: install a bubblewrap with --ro-bind-fd".into());
    refused(&s, &l, "bubblewrap isn't installed: install a bubblewrap with --ro-bind-fd");
    refused(&s, &l, "or turn Sandbox off for this project");
    // The project's layout, as `layout::refusal` judged it, said as it is.
    let mut l = machine_look();
    l.layout = Some("/src/acme is a submodule of another repository: add the outer one".into());
    refused(&s, &l, "/src/acme is a submodule of another repository: add the outer one");
    // The jail itself, as its own check found it, with what to do.
    let mut l = machine_look();
    l.jail = Some("bubblewrap here lacks --ro-bind-fd, which taskman's jail needs".into());
    refused(&s, &l, "taskman's jail, which doesn't run here: bubblewrap here lacks --ro-bind-fd");
    refused(&s, &l, "or turn Sandbox off for this project");
    l.jail = Some(
        "bubblewrap couldn't start a jail: setting up uid map: Permission denied; no \
                   permission to create a new namespace"
            .into(),
    );
    // What's off is said, and never a switch to turn: that's for whoever runs the machine.
    let said = |l: &MachineLook| judge_machine(&s, l).unwrap_err();
    let why = said(&l);
    assert!(why.contains("users can't make namespaces here") && !why.contains("sysctl"), "{why}");
    l.userns = Some(UsernsOff::Debian);
    let why = said(&l);
    assert!(why.contains("unprivileged user namespaces are off here"), "{why}");
    assert!(why.contains("(kernel.unprivileged_userns_clone=0)"), "{why}");
    assert!(why.contains("for whoever turned them off") && !why.contains("sysctl"), "{why}");
    // Where Ubuntu's AppArmor is why, the guide's profile, never its machine-wide switch.
    l.userns = Some(UsernsOff::AppArmor);
    let why = said(&l);
    assert!(why.contains("give bubblewrap a profile") && why.contains("guide"), "{why}");
    assert!(!why.contains("sysctl") && !why.contains("apparmor_restrict"), "{why}");
    l.userns = None;
    l.jail = Some(
        "bubblewrap ran a command without isolating it: shares taskman's net namespace".into(),
    );
    let why = judge_machine(&s, &l).unwrap_err();
    assert!(!why.contains("sysctl"), "{why}");
    let mut l = machine_look();
    l.managed_mcp = vec!["/etc/claude-code/managed-mcp.json".into()];
    refused(&s, &l, "/etc/claude-code/managed-mcp.json gives every Claude session MCP servers");
    refused(&s, &l, "ask your administrator, or turn Sandbox off");
    for name in settings::LOGIN_VARS {
        let mut k = snapshot();
        k.env.push((name.into(), "mock".into()));
        refused(&k, &machine_look(), &format!("{name} is set where taskman starts"));
        refused(&k, &machine_look(), "run /login with a Claude account");
    }
    assert!(settings::LOGIN_VARS.contains(&"CLAUDE_CODE_USE_FOUNDRY"));
    assert!(settings::LOGIN_VARS.contains(&"ANTHROPIC_BASE_URL"));
    assert!(settings::LOGIN_VARS.contains(&"CLAUDE_CODE_OAUTH_TOKEN"));
    let mut k = snapshot();
    k.env.push(("ANTHROPIC_API_KEY".into(), "".into()));
    assert!(judge_machine(&k, &machine_look()).is_ok(), "an empty one is no login");
    let mut l = machine_look();
    l.socat = Err("socat isn't installed".into());
    refused(&s, &l, "socat");
    let mut l = machine_look();
    l.exe = Some("/work/clones/ENG-52/taskman".into());
    refused(&s, &l, "taskman itself");
    let mut e = snapshot();
    e.env.push(("LD_PRELOAD".into(), "./x.so".into()));
    refused(&e, &machine_look(), "LD_PRELOAD names ./x.so");
    refused(&e, &machine_look(), "; change it where taskman starts, or turn Sandbox off");
    let mut l = machine_look();
    l.probe = Ok(false);
    refused(&s, &l, "GIT_CONFIG_COUNT");
    refused(&s, &l, "install a newer git");
    // One that couldn't be asked says so, and nothing of its version.
    l.probe = Err("timed out".into());
    refused(&s, &l, "couldn't ask /usr/bin/git whether it takes settings from its environment");
    refused(&s, &l, "(timed out): try again");
    assert!(!judge_machine(&s, &l).unwrap_err().contains("newer"));
    let mut l = machine_look();
    l.drives = Err("the mounts aren't in the format taskman knows".into());
    refused(&s, &l, "mounts");
    let mut l = machine_look();
    l.drop_ins = Err("/etc/claude-code/managed-settings.d can't be listed".into());
    refused(&s, &l, "can't be listed");
    let mut l = machine_look();
    l.settings = vec![settings::File {
        path: "/home/tester/.claude/settings.json".into(),
        managed: false,
        text: Ok(Some(r#"{"sandbox":{"filesystem":{"allowWrite":["~"]}}}"#.into())),
    }];
    refused(&s, &l, "sandbox.filesystem.allowWrite");
    let mut l = machine_look();
    let entry = r#"{"projects":{"/work/clones/ENG-52":{"mcpServers":{"db":{}}}}}"#;
    l.claude_json = vec![Ok(Some(entry.into()))];
    refused(&s, &l, "claude mcp remove");
    // Each of its files: one with a custom login URL, say.
    let mut two = snapshot();
    two.claude_json.push("/home/tester/.claude-custom-oauth.json".into());
    l.claude_json = vec![Ok(None), Ok(Some(entry.into()))];
    refused(&two, &l, "~/.claude-custom-oauth.json gives");
    for (name, value, said) in [
        ("HOME", "", "HOME isn't a full path"),
        ("HOME", "home", "HOME isn't a full path"),
        ("CLAUDE_CONFIG_DIR", "", "CLAUDE_CONFIG_DIR isn't a full path"),
        ("CLAUDE_CONFIG_DIR", "/work/clones/ENG-52/c", "CLAUDE_CONFIG_DIR is in a folder"),
        ("CLAUDE_CONFIG_DIR", "/home/tester/gone", "CLAUDE_CONFIG_DIR isn't a folder taskman can"),
        ("HOME", "/home/tester/link-to-clone", "HOME is in a folder"),
        ("CLAUDE_CONFIG_DIR", "/home/tester/link-to-clone/c", "CLAUDE_CONFIG_DIR is in a folder"),
        ("CLAUDE_CONFIG_DIR", "/home/tester/to-state", "CLAUDE_CONFIG_DIR is in a folder"),
    ] {
        let mut e = snapshot();
        e.env.retain(|(k, _)| k != name);
        e.env.push((name.into(), value.into()));
        // Links that lead into a clone and into its own folders, as the look follows them.
        let mut l = machine_look();
        l.seen.insert("/home/tester/link-to-clone", Some("/work/clones/ENG-52".into()));
        l.seen.insert("/home/tester/link-to-clone/c", Some("/work/clones/ENG-52/c".into()));
        let own = "/home/tester/.local/state/taskman/clones/x/config";
        l.seen.insert("/home/tester/to-state", Some(own.into()));
        refused(&e, &l, said);
    }
    // One of the user's own that leads outside them is fine.
    let mut e = snapshot();
    e.env.push(("CLAUDE_CONFIG_DIR".into(), "/home/tester/cfg".into()));
    let mut l = machine_look();
    l.seen.insert("/home/tester/cfg", Some("/data/tester/claude".into()));
    assert!(judge_machine(&e, &l).is_ok());
    let mut r = snapshot();
    r.readable = vec!["/work/acme/docs".into()];
    refused(&r, &machine_look(), "Also readable");
    // The folder Claude sessions share, which holds unsandboxed sessions' files.
    let mut r = snapshot();
    let shared = format!("/tmp/claude-{}/x", super::uid());
    r.readable = vec![shared.clone()];
    let mut l = machine_look();
    l.seen.insert(PathBuf::from(&shared), Some(PathBuf::from(&shared)));
    refused(&r, &l, "Also readable");
    let mut h = snapshot();
    h.hosts = vec!["localhost".into()];
    refused(&h, &machine_look(), "Also reachable");
    // A clone the settings can't name would not be opened: it refuses.
    let mut c = snapshot();
    c.record.as_mut().unwrap().path = "/work/clones/ENG-[52]".into();
    refused(&c, &machine_look(), "can't hold");
}

#[test]
fn names_that_read_as_secrets() {
    for name in [
        "BORG_PASSPHRASE",
        "DOCKER_AUTH_CONFIG",
        "AUTH_HEADER",
        "REGISTRY_AUTH",
        "SLACK_WEBHOOK_URL",
        "AZURE_CONNECTION_STRING",
        "MONGODB_URI",
        "SESSION_COOKIE",
        "X_PRIVATE_KEY",
        "AWS_CREDS",
    ] {
        assert!(secret(name), "{name}");
    }
    for name in ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "AUTHOR", "PATH", "EDITOR"] {
        assert!(!secret(name), "{name}");
    }
}

#[test]
fn held_names_are_the_accounts_and_what_reads_as_a_secret() {
    let env: Vec<(OsString, OsString)> = [
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "SENTRY_DSN",
        "X_PAT",
        "DATABASE_URL",
        "GIT_AUTHOR_NAME",
        "PATH",
        "bad-name_TOKEN",
    ]
    .iter()
    .map(|k| (k.into(), "v".into()))
    .collect();
    let files = [settings::File {
        path: "/s.json".into(),
        managed: false,
        text: Ok(Some(r#"{"env":{"NPM_TOKEN":"x","EDITOR":"vi"}}"#.into())),
    }];
    let got = held(&["ACME".into(), "GITHUB_TOKEN".into()], &env, &files);
    assert_eq!(
        got,
        [
            "ACME",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "SENTRY_DSN",
            "X_PAT",
            "DATABASE_URL",
            "NPM_TOKEN"
        ]
    );
}

#[test]
fn the_repository_check_says_what_it_found() {
    let dir = crate::store::scratch::dir().join("preflight-git-dir");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let why = git_dir(&dir).unwrap_err();
    assert!(
        why.ends_with(
            "isn't a git repository: turn Sandbox off for this project; it needs a git repository"
        ),
        "{why}"
    );
    let mut git = crate::clone::tests::isolated_git();
    assert!(git.args(["init", "-q"]).current_dir(&dir).status().unwrap().success());
    assert_eq!(git_dir(&dir), Ok(()));
    assert!(git_dir(&dir.join("gone")).unwrap_err().ends_with("the folder is gone"));
    // A repository that isn't one as git and taskman read it alike says what to check.
    std::fs::remove_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git"), "gitdir: elsewhere\n").unwrap();
    assert!(git_dir(&dir).unwrap_err().contains("names a folder that isn't there"));
}

/// Where `the_repository_check_runs_no_program` runs the folder step again, in a process of its
/// own: the repository and the marker its stub git writes.
const FOLDER_STEP_ALONE: &str = "TASKMAN_PREFLIGHT_FOLDER_STEP";

/// The preflight's folder step runs nothing from the TUI's environment, which can name what a
/// session wrote: its `PATH` naming a clone's `bin`, whose `git` leaves a marker, and an
/// `LD_PRELOAD` naming a library there. Run again in a process of its own with that environment,
/// as a test can't change its own process's.
#[test]
fn the_repository_check_runs_no_program() {
    if let Some(dir) = std::env::var_os(FOLDER_STEP_ALONE).map(PathBuf::from) {
        let repo = dir.join("acme");
        let snapshot = Snapshot { repo: repo.clone(), ..snapshot() };
        let look = look_folder(&snapshot);
        println!("looked: {:?}", look.git_dir);
        return;
    }
    let dir = crate::store::scratch::dir().join("preflight-runs-nothing");
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("clones/acme-ENG-52/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = dir.join("ran");
    let stub = format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 0\n", marker.display());
    std::fs::write(bin.join("git"), stub).unwrap();
    std::fs::set_permissions(bin.join("git"), std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    let repo = dir.join("acme");
    std::fs::create_dir_all(&repo).unwrap();
    let mut git = crate::clone::tests::isolated_git();
    assert!(git.args(["init", "-q"]).current_dir(&repo).status().unwrap().success());
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sandbox::preflight::tests::the_repository_check_runs_no_program"])
        .args(["--nocapture", "--test-threads=1"])
        .env(FOLDER_STEP_ALONE, &dir)
        .env("PATH", path)
        .env("LD_PRELOAD", bin.join("x.so"))
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && printed.contains("looked: Ok(())"), "{printed}");
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(ran, "", "the clone's git ran");
}

#[test]
fn a_real_git_answers_the_probe() {
    let git = crate::sandbox::resolve("git", &std::env::var_os("PATH").unwrap()).unwrap();
    let dir = crate::store::scratch::dir();
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(probe(&git, &dir), Ok(true));
    assert_eq!(probe(Path::new("/bin/false"), &dir), Ok(false));
    assert_eq!(probe(Path::new("/bin/echo"), &dir), Ok(false), "an answer that isn't the probe's");
    // One that doesn't start, or is stopped by a signal, isn't an old git.
    assert!(probe(&dir.join("no-git"), &dir).is_err());
    let killed = dir.join("killed");
    std::fs::write(&killed, "#!/bin/sh\nkill -9 $$\n").unwrap();
    std::fs::set_permissions(&killed, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert!(probe(&killed, &dir).unwrap_err().contains("stopped"));
}

/// A bare shell name passes (`env::SHELLS`) because it's found through `PATH`: the policy hands the
/// session the filtered one, without the entry the session could write.
#[test]
fn a_bare_shell_is_found_on_the_filtered_path() {
    let mut s = snapshot();
    let path = "/work/clones/ENG-52/bin:/usr/bin";
    s.env.retain(|(k, _)| k != "PATH");
    s.env.push(("PATH".into(), path.into()));
    s.env.push(("SHELL".into(), "bash".into()));
    let mut l = machine_look();
    l.seen = Seen::from([
        (PathBuf::from("/usr/bin"), Some(PathBuf::from("/usr/bin"))),
        (PathBuf::from("/work/clones/ENG-52/bin"), Some(PathBuf::from("/work/clones/ENG-52/bin"))),
        (PathBuf::from("/work/acme"), Some(PathBuf::from("/work/acme"))),
        (PathBuf::from("/home/tester"), Some(PathBuf::from("/home/tester"))),
    ]);
    let p = judge_machine(&s, &l).unwrap();
    let set = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(set("PATH"), Some(Some("/usr/bin".into())), "the session would get the clone's bin");
    assert_eq!(set("SHELL"), None, "a bare shell is kept as it is");
}

/// The folder is judged before the machine is looked at: a ticket whose clone isn't its own gets
/// no folder of the clone's made.
#[test]
fn check_looks_at_the_machine_only_once_the_folder_passes() {
    let mut s = snapshot();
    s.clone_id = None;
    assert!(check(&s).is_err());
    let own = crate::clone::own_folders(s.write.state());
    assert!(!own.exists(), "a clone's own folder was made");
}

/// `claude --version` runs before anything of the environment is judged: only where things are,
/// and a `PATH` without the folders a session writes, where an interpreter its script names could
/// be one the session put there.
#[test]
fn the_clis_version_is_asked_with_little_of_the_environment() {
    let env: Vec<(OsString, OsString)> = [
        ("PATH", "/work/clones/ENG-52/bin:/usr/bin"),
        ("HOME", "/home/tester"),
        ("LD_PRELOAD", "/work/clones/ENG-52/x.so"),
        ("NODE_OPTIONS", "--require /work/clones/ENG-52/x.js"),
        ("LANG", "C.UTF-8"),
    ]
    .map(|(k, v)| (k.into(), v.into()))
    .to_vec();
    let writable = [PathBuf::from("/work/clones")];
    let path = crate::sandbox::path_apart(&env[0].1, &writable).unwrap();
    assert_eq!(path, "/usr/bin");
    let mut got = version_env(&env, &path);
    got.sort();
    let want: Vec<(OsString, OsString)> =
        [("HOME", "/home/tester"), ("LANG", "C.UTF-8"), ("PATH", "/usr/bin")]
            .map(|(k, v)| (k.into(), v.into()))
            .to_vec();
    assert_eq!(got, want);
}

/// Every project's git folders are found on the worker, as a linked worktree's `.git` file says:
/// its own folder in the common repository and that repository, wherever they are. A folder-only
/// project has none, and one whose git folders can't be found refuses, as they could be anywhere.
#[test]
fn every_projects_git_folders_are_found_wherever_they_are() {
    let dir = crate::store::scratch::dir().join("split-layout");
    let (bare, linked, plain) =
        (dir.join("repos/ops.git"), dir.join("work/ops"), dir.join("notes"));
    std::fs::create_dir_all(&plain).unwrap();
    let git = |args: &[&str]| {
        let ok = crate::clone::tests::isolated_git().args(args).output().unwrap();
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    };
    git(&["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
    let at = bare.to_str().unwrap();
    let tip = crate::clone::tests::isolated_git()
        .args(["-C", at, "-c", "user.name=t", "-c", "user.email=t@example.com", "commit-tree"])
        .args(["-m", "a", "4b825dc642cb6eb9a060e54bf8d69288fbee4904"])
        .output()
        .unwrap();
    let tip = String::from_utf8(tip.stdout).unwrap();
    git(&["-C", at, "update-ref", "refs/heads/main", tip.trim()]);
    git(&["-C", at, "worktree", "add", "-q", linked.to_str().unwrap(), "main"]);
    let mut s = snapshot();
    s.repo = plain.clone();
    s.projects = vec![("ops".into(), linked.clone())];
    let found = git_folders(&s).unwrap();
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    let names: Vec<(String, PathBuf)> = found.iter().map(|(n, g)| (n.clone(), real(g))).collect();
    assert!(names.contains(&("ops".into(), real(&bare))), "{found:?}");
    assert!(names.contains(&("ops".into(), real(&bare.join("worktrees/ops")))), "{found:?}");
    assert_eq!(found.len(), 2, "a folder-only project has none: {found:?}");
    s.projects.push(("gone".into(), dir.join("gone")));
    let why = git_folders(&s).unwrap_err();
    assert!(why.contains("couldn't find the git folders") && why.contains("gone"), "{why}");
}
