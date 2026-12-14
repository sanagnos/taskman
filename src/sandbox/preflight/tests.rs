use super::*;
use crate::clone::tests::record;

fn snapshot() -> Snapshot {
    let r = record(Stage::Ready);
    Snapshot {
        name: "ENG-52".into(),
        cli: Cli::Claude,
        repo: "/work/acme".into(),
        inside: false,
        cwd: r.path.clone(),
        clone_id: Some(r.id.clone()),
        clones: vec![r.path.clone()],
        record: Some(r),
        readable: Vec::new(),
        hosts: Vec::new(),
        fresh: true,
        accounts: vec!["ACME_TOKEN_SOURCE".into()],
        write: WriteList::new(&[]),
        env: vec![("PATH".into(), "/usr/bin".into()), ("HOME".into(), "/home/tester".into())],
        home: "/home/tester".into(),
        claude_home: "/home/tester/.claude".into(),
        claude_json: "/home/tester/.claude.json".into(),
        own: vec!["/home/tester/.local/state/taskman".into(), "/home/tester/.claude".into()],
        exe: "/usr/bin/taskman".into(),
    }
}

fn folder_look() -> FolderLook {
    FolderLook {
        git_dir: Ok(()),
        resolved: Some("/work/clones/ENG-52".into()),
        found: Some(Found::Ours { token: true, sealed: false }),
    }
}

fn machine_look() -> MachineLook {
    let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
    MachineLook {
        temp: Ok(("/tmp/taskman-1000-0123456789abcdef".into(), "fedcba9876543210".into())),
        shared: Ok(()),
        version: Some("2.1.346".into()),
        writable: vec!["/work/clones/ENG-52".into(), "/tmp/taskman-1000-0123456789abcdef".into()],
        programs: Ok(Programs { git: "/usr/bin/git".into(), bwrap: "/usr/bin/bwrap".into() }),
        socat: Ok("/usr/bin/socat".into()),
        exe: Some("/usr/bin/taskman".into()),
        probe: true,
        drives: Ok(Vec::new()),
        settings: Vec::new(),
        drop_ins: Ok(()),
        claude_json: Ok(None),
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
    let p = judge_machine(&s, &machine_look()).unwrap();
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
}

#[test]
fn each_machine_step_refuses_in_order() {
    let refused = |s: &Snapshot, l: &MachineLook, said: &str| {
        let why = judge_machine(s, l).unwrap_err();
        assert!(why.contains(said), "{why}");
    };
    let s = snapshot();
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
    l.claude_json = Ok(Some(entry.into()));
    refused(&s, &l, "claude mcp remove");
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
