use super::*;
use crate::clone::tests::record;

fn snapshot() -> Snapshot {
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
        record: Some(r),
        readable: Vec::new(),
        hosts: Vec::new(),
        fresh: true,
        accounts: vec!["ACME_TOKEN_SOURCE".into()],
        write: WriteList::new(&[]),
        env: vec![("PATH".into(), "/usr/bin".into()), ("HOME".into(), "/home/tester".into())],
        tmux: None,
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

fn machine_look() -> MachineLook {
    let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
    MachineLook {
        temp: Ok(("/tmp/taskman-1000-0123456789abcdef".into(), "fedcba9876543210".into())),
        shared: Ok(()),
        claude: Ok("/usr/bin/claude".into()),
        version: Some("2.1.346".into()),
        writable: vec!["/work/clones/ENG-52".into(), "/tmp/taskman-1000-0123456789abcdef".into()],
        programs: Ok(Programs { git: "/usr/bin/git".into(), bwrap: "/usr/bin/bwrap".into() }),
        socat: Ok("/usr/bin/socat".into()),
        exe: Some("/usr/bin/taskman".into()),
        probe: true,
        drives: Ok(Vec::new()),
        settings: Vec::new(),
        drop_ins: Ok(()),
        claude_json: vec![Ok(None)],
        author: ("Eng".into(), "eng@example.com".into()),
        temps: vec!["/tmp/taskman-1000-0123456789abcdef".into(), "/tmp/claude-1000".into()],
        seen: Seen::from([
            there("/usr/bin"),
            there("/work/acme"),
            there("/home/tester"),
            there("/home/tester/notes"),
            there("/work/clones/ENG-52"),
            there("/tmp/claude-1000/x"),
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
    refused(&s, &folder_look(), "no clone yet");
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
    s.record.as_mut().unwrap().identity = Some(crate::clone::Identity { ino: 2, birth: None });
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
    assert_eq!(p.checkout, [PathBuf::from("/work/acme")]);
    assert_eq!(p.temp, "fedcba9876543210");
    assert_eq!(p.readable, [PathBuf::from("/home/tester/notes")]);
    assert_eq!(p.hosts, ["example.com:8443"]);
    assert_eq!(p.held, ["ACME_TOKEN_SOURCE", "ACME_API_KEY"]);
    let set = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(set("GIT_CONFIG_KEY_0"), Some(Some("core.fsmonitor".into())));
    assert_eq!(set("GIT_CONFIG_PARAMETERS"), Some(None));
    assert_eq!(set("PATH"), None, "a PATH that's all safe is left as it is");
    assert_eq!(p.claude, PathBuf::from("/usr/bin/claude"), "not the CLI the version came from");
    assert_eq!(p.real, PathBuf::from("/work/clones/ENG-52"));
    assert_eq!(p.hidden, [PathBuf::from("/home/tester")]);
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
    let own = crate::clone::own_folder(&s.write.places().state, "0123456789abcdef");
    assert_eq!(c.places.root, own);
    assert_eq!(c.env, p.base);
    assert!(c.cli.is_empty() && c.programs.is_empty() && c.config.is_empty());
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
    let look = machine_look();
    let p = ready(&s, &look, p).unwrap();
    let left: Vec<_> =
        std::fs::read_dir(&outbox).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["stop"]);
    let c = &p.cage;
    let real = |path: PathBuf| std::fs::canonicalize(path).unwrap();
    assert_eq!(c.cli, [real(package.join("cli.js")).into_os_string()]);
    assert_eq!(c.programs, [real(package.clone()), PathBuf::from("/usr/bin/taskman")]);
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
    let q = ready(&s, &look, q).unwrap();
    assert_eq!(q.cage.programs[0], real(binary));
    // A config folder that isn't there refuses the start.
    let mut q = p.clone();
    q.cage.cfg = root.join("none");
    assert!(ready(&s, &look, q).unwrap_err().contains("couldn't list"));
}

/// What's hidden from a session: the home as written and as it resolves, the Windows drives, and
/// each place a host socket lives (tmux's, the desktop's, ssh-agent's) that's there, but never
/// one that holds the clone or a folder it may read, nor `/tmp` itself. Claude's own folder,
/// taskman's and the project's other work are hidden wherever they are: the login's tokens and
/// transcripts, taskman's state and tokens, and other tickets' files. One that holds the
/// session's own temporary folders refuses the start.
#[test]
fn the_clis_and_taskmans_folders_and_other_work_are_hidden_outside_the_home_folder() {
    let mut s = snapshot();
    s.claude_home = "/srv/me/claude".into();
    s.own.push("/srv/me/taskman".into());
    s.own.push("/srv/me/codex".into());
    s.others = vec!["/work/acme-ENG-9".into()];
    s.clones.push("/work/clones/ENG-9".into());
    s.clones.push("/work/clones/ENG-10".into());
    let mut l = machine_look();
    let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
    for (p, real) in [
        there("/srv/me/claude"),
        (PathBuf::from("/srv/me/taskman"), Some(PathBuf::from("/data/taskman"))),
        there("/work/acme-ENG-9"),
        there("/work/clones/ENG-9"),
        there("/home/tester/.local/state/taskman"),
        // Its own clone is never hidden; nor is another's that isn't there (ENG-10). A CLI's own
        // folder that isn't there is hidden by its path (`/srv/me/codex`).
        there("/work/clones/ENG-52"),
    ] {
        l.seen.insert(p, real);
    }
    let p = judge_machine(&s, &l).unwrap();
    let want: Vec<PathBuf> = [
        "/home/tester",
        "/srv/me/taskman",
        "/data/taskman",
        "/srv/me/codex",
        "/srv/me/claude",
        "/work/acme-ENG-9",
        "/work/clones/ENG-9",
    ]
    .map(PathBuf::from)
    .to_vec();
    assert_eq!(p.hidden, want);
    // So is Claude's, which the CLI makes as it starts.
    let mut missing = s.clone();
    missing.claude_home = "/srv/new/claude".into();
    let p = judge_machine(&missing, &l).unwrap();
    assert!(p.hidden.contains(&PathBuf::from("/srv/new/claude")), "{:?}", p.hidden);
    // Nor can "Also readable" open one of them again: what it names is read past what's hidden.
    s.readable = vec!["/work/acme-ENG-9".into()];
    let why = judge_machine(&s, &l).unwrap_err();
    assert!(why.contains("another ticket's worktree"), "{why}");
    s.readable.clear();
    // One that holds a shared temporary folder is hidden all the same, the shared folder with it.
    let mut l2 = machine_look();
    l2.seen.insert("/srv/me/claude", Some("/srv/me/claude".into()));
    l2.temps.push("/srv/me/claude/tmp/claude-1000".into());
    s.own.clear();
    s.others.clear();
    let p = judge_machine(&s, &l2).unwrap();
    assert!(p.hidden.contains(&PathBuf::from("/srv/me/claude")), "{:?}", p.hidden);
    // One that holds the session's own temporary folders refuses: hiding it would hide them.
    l2.temp = Ok(("/srv/me/claude/taskman-1000-0123".into(), "fedcba9876543210".into()));
    let why = judge_machine(&s, &l2).unwrap_err();
    assert!(why.contains("holds the temporary folders"), "{why}");
    l2.temp = machine_look().temp;
    // One the sandbox's settings can't hold refuses the start, never left out.
    let mut l3 = machine_look();
    l3.seen.insert("/srv/me/cl[a]ude", Some("/srv/me/cl[a]ude".into()));
    s.claude_home = "/srv/me/cl[a]ude".into();
    let why = judge_machine(&s, &l3).unwrap_err();
    assert!(why.contains("can't hold"), "{why}");
}

#[test]
fn the_home_drives_and_host_sockets_are_hidden() {
    let mut s = snapshot();
    s.env.push(("XDG_RUNTIME_DIR".into(), "/run/user/1000".into()));
    s.env.push(("SSH_AUTH_SOCK".into(), "/tmp/ssh-abc/agent.1".into()));
    s.env.push(("TMUX_TMPDIR".into(), "/work/sockets".into()));
    s.tmux = Some("/dev/shm/tmux-1000/default,42,0".into());
    let uid = super::uid();
    let mut l = machine_look();
    l.drives = Ok(vec!["/mnt/c".into()]);
    let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
    let tmux = format!("/tmp/tmux-{uid}");
    for (p, real) in [
        there("/run/user/1000"),
        there("/tmp/ssh-abc"),
        there(&tmux),
        there(&format!("/dev/shm/tmux-{uid}")),
        (PathBuf::from("/home/tester"), Some(PathBuf::from("/data/home/tester"))),
    ] {
        l.seen.insert(p, real);
    }
    let p = judge_machine(&s, &l).unwrap();
    let want: Vec<PathBuf> = [
        "/home/tester",
        "/data/home/tester",
        "/mnt/c",
        &tmux,
        &format!("/dev/shm/tmux-{uid}"),
        "/run/user/1000",
        "/tmp/ssh-abc",
    ]
    .map(PathBuf::from)
    .to_vec();
    assert_eq!(p.hidden, want);
    // One that holds a shared temporary folder (TMPDIR in the runtime folder) is hidden all the
    // same; one that holds the session's own refuses.
    l.temps.push("/run/user/1000/claude-1000".into());
    assert_eq!(judge_machine(&s, &l).unwrap().hidden, want);
    l.temp = Ok(("/run/user/1000/taskman-1000-0123".into(), "fedcba9876543210".into()));
    let why = judge_machine(&s, &l).unwrap_err();
    assert!(
        why.contains("holds the temporary folders") && why.contains("/run/user/1000 "),
        "{why}"
    );
    let places = socket_places(&s.env, s.tmux.as_deref(), 1000);
    assert!(places.contains(&PathBuf::from("/work/sockets/tmux-1000")), "{places:?}");
    // The user bus, where its address says and where the runtime folder is by default.
    let env =
        [("DBUS_SESSION_BUS_ADDRESS".into(), "unix:guid=1,path=/srv/bus/socket;tcp:x".into())];
    let places = socket_places(&env, None, 1000);
    assert!(places.contains(&PathBuf::from("/srv/bus")), "{places:?}");
    assert!(places.contains(&PathBuf::from("/run/user/1000")), "{places:?}");
    // A socket straight in /tmp names the socket, never /tmp; a relative one is dropped.
    let env = [("SSH_AUTH_SOCK".into(), "/tmp/agent.1".into())];
    let places = socket_places(&env, Some(OsStr::new("relative,1,0")), 1000);
    assert!(places.contains(&PathBuf::from("/tmp/agent.1")), "{places:?}");
    assert!(!places.iter().any(|p| p == Path::new("/tmp") || p.is_relative()), "{places:?}");
    let mut l = machine_look();
    l.seen.insert("/run/user/1000", Some("/run/user/1000".into()));
    let mut held = snapshot();
    held.env.push(("XDG_RUNTIME_DIR".into(), "/run/user/1000".into()));
    held.readable = vec!["/run/user/1000/docs".into()];
    l.seen.insert("/run/user/1000/docs", Some("/run/user/1000/docs".into()));
    let p = judge_machine(&held, &l).unwrap();
    assert_eq!(p.hidden, [PathBuf::from("/home/tester")], "a folder it may read was hidden");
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

/// At its launch, a session's clone is judged again as it is then, and its temporary folder must
/// still be private: either changed since the preflight stops the start.
#[test]
fn a_launch_checks_the_clone_and_temporary_folder_again() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::store::scratch::dir().join("at-launch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let root = temp::ready_root(&dir.join("state"), &dir).unwrap();
    let name = temp::session(&root, None, true).unwrap();
    let mut r = record(Stage::Ready);
    (r.path, r.real) = (dir.join("clone"), dir.join("clone"));
    let mut p = judge_machine(&snapshot(), &machine_look()).unwrap();
    (p.temp_root, p.temp) = (root.clone(), name.clone());
    // A policy judged for another record, or another folder, is never started from.
    let why = at_launch(&r, &p).unwrap_err();
    assert!(why.contains("its clone changed"), "{why}");
    (p.folder, p.record) = (r.path.clone(), r.id.clone());
    let why = at_launch(&r, &p).unwrap_err();
    assert!(!why.contains("temporary folder"), "the clone is judged first: {why}");
    // The record's clone, its token in its `.git`.
    std::fs::create_dir_all(r.path.join(".git")).unwrap();
    std::fs::write(r.path.join(".git").join(crate::clone::TOKEN_FILE), &r.token).unwrap();
    let folder =
        crate::jail::open_at(None, r.path.as_os_str(), libc::O_RDONLY | libc::O_DIRECTORY).unwrap();
    r.identity = Some(crate::clone::identity(&folder).unwrap());
    assert_eq!(at_launch(&r, &p), Ok(()));
    // Its temporary folder opened to others since it was checked.
    let session = root.join(&name);
    std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o755)).unwrap();
    let why = at_launch(&r, &p).unwrap_err();
    assert!(why.contains("temporary folder changed"), "{why}");
    std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(at_launch(&r, &p), Ok(()));
    std::fs::remove_dir(&session).unwrap();
    assert!(at_launch(&r, &p).unwrap_err().contains("temporary folder"), "a folder that's gone");
    assert!(!temp::still_private(&root, "../x"), "a name that isn't one of taskman's");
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
    l.temp = Err("couldn't make a folder in /tmp".into());
    refused(&s, &l, "couldn't make a folder");
    let mut l = machine_look();
    l.shared = Err("/tmp/claude-1000 isn't a folder of yours".into());
    refused(&s, &l, "isn't a folder of yours");
    for (version, said) in [(None, "didn't say its version"), (Some("2.1.345"), "is older than")] {
        let mut l = machine_look();
        l.version = version.map(String::from);
        refused(&s, &l, said);
    }
    let mut c = snapshot();
    c.cli = Cli::Codex;
    refused(&c, &machine_look(), "run Claude Code, not Codex");
    let mut l = machine_look();
    l.programs = Err("bubblewrap isn't installed".into());
    refused(&s, &l, "bubblewrap isn't installed");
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
    l.probe = false;
    refused(&s, &l, "GIT_CONFIG_COUNT");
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
    ] {
        let mut e = snapshot();
        e.env.retain(|(k, _)| k != name);
        e.env.push((name.into(), value.into()));
        refused(&e, &machine_look(), said);
    }
    let mut r = snapshot();
    r.readable = vec!["/work/acme/docs".into()];
    refused(&r, &machine_look(), "Also readable");
    let mut r = snapshot();
    r.readable = vec!["/tmp/claude-1000/x".into()];
    refused(&r, &machine_look(), "Also readable");
    let mut h = snapshot();
    h.hosts = vec!["localhost".into()];
    refused(&h, &machine_look(), "Also reachable");
    let mut d = snapshot();
    d.repo = "/work/a[b]".into();
    d.record.as_mut().unwrap().owner.repo = d.repo.clone();
    refused(&d, &machine_look(), "can't be hidden from the session");
    // A clone the settings can't name would not be opened, as a shared folder would not be
    // hidden: both refuse.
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
    assert!(git_dir(&dir).unwrap_err().contains("isn't a git repository"));
    let mut git = crate::clone::tests::isolated_git();
    assert!(git.args(["init", "-q"]).current_dir(&dir).status().unwrap().success());
    assert_eq!(git_dir(&dir), Ok(()));
    assert!(git_dir(&dir.join("gone")).unwrap_err().contains("couldn't tell"));
}

#[test]
fn a_real_git_answers_the_probe() {
    let git = crate::sandbox::resolve("git", &std::env::var_os("PATH").unwrap()).unwrap();
    let dir = crate::store::scratch::dir();
    std::fs::create_dir_all(&dir).unwrap();
    assert!(probe(&git, &dir));
    assert!(!probe(Path::new("/bin/false"), &dir));
    assert!(!probe(Path::new("/bin/echo"), &dir), "an answer that isn't the probe's");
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
    ]);
    let p = judge_machine(&s, &l).unwrap();
    let set = |k: &str| p.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(set("PATH"), Some(Some("/usr/bin".into())), "the session would get the clone's bin");
    assert_eq!(set("SHELL"), None, "a bare shell is kept as it is");
}

/// The folder is judged before the machine is looked at: a ticket whose clone isn't its own gets
/// no temporary folder, and its root isn't made.
#[test]
fn check_looks_at_the_machine_only_once_the_folder_passes() {
    let mut s = snapshot();
    s.clone_id = None;
    let checked = check(&s);
    assert!(checked.verdict.is_err() && checked.temp.is_none());
    let places = s.write.places();
    assert!(temp::noted_roots(&places.state).is_empty(), "a root was made");
    assert!(!places.parent.exists(), "its parent was made");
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
