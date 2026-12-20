use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;

fn strings(args: &[OsString]) -> Vec<String> {
    args.iter().map(|a| a.to_string_lossy().into()).collect()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A config folder with an entry of each kind: the login, the CLI's state file, read-only ones,
/// writable ones of the user's, and others, a folder and a file.
fn user_config(cfg: &Path) {
    write(&cfg.join(".credentials.json"), r#"{"token":"mock"}"#);
    write(&cfg.join(".claude.json"), "{}");
    write(&cfg.join("settings.json"), "{}");
    write(&cfg.join("CLAUDE.md"), "be brief");
    write(&cfg.join("agents/reviewer.md"), "an agent");
    write(&cfg.join("projects/-src-acme/one.jsonl"), "the user's transcript");
    write(&cfg.join("history.jsonl"), "the user's prompt\n");
    write(&cfg.join("ide/1234.lock"), "a lock");
    write(&cfg.join("stats.json"), "{}");
}

/// Each entry of the config folder is covered as its kind says, after the folder itself is bound;
/// the login has no mount, nor has anything that isn't there.
#[test]
fn the_config_folder_is_covered_entry_by_entry() {
    let root = crate::store::scratch::dir();
    let (cfg, own, seeded) = (root.join("cfg"), root.join("own"), root.join("seeded.json"));
    user_config(&cfg);
    let layout = config_layout(&cfg, &own, &seeded, &[]).unwrap();
    let at = |n: &str| cfg.join(n);
    let ro = |n: &str| Mount::ReadOnly { from: at(n), to: at(n) };
    assert_eq!(
        layout,
        vec![
            Mount::Bind { from: cfg.clone(), to: cfg.clone() },
            Mount::Bind { from: seeded.clone(), to: at(".claude.json") },
            ro("CLAUDE.md"),
            ro("agents"),
            Mount::Bind { from: own.join("history.jsonl"), to: at("history.jsonl") },
            Mount::Empty { at: at("ide") },
            Mount::Bind { from: own.join("projects"), to: at("projects") },
            ro("settings.json"),
            Mount::ReadOnly { from: "/dev/null".into(), to: at("stats.json") },
        ]
    );
    let empty = root.join("empty");
    std::fs::create_dir(&empty).unwrap();
    // Nothing there, nothing made there: an `ide/` an IDE makes later rests on the CLI's rules.
    assert_eq!(
        config_layout(&empty, &own, &seeded, &[]).unwrap(),
        vec![Mount::Bind { from: empty.clone(), to: empty.clone() }]
    );
    assert!(config_layout(&root.join("missing"), &own, &seeded, &[]).is_err());
}

/// A link in the config folder is never followed: one a session made (here `skills`, to the
/// home's `.ssh`) refuses the start, whatever its kind or where it leads. One the user had when
/// Sandbox was turned on, as it said then, is mounted where it leads, from what it leads to on the
/// host, unless that's in the folder itself; one that leads nowhere gets nothing.
#[test]
fn a_link_in_the_config_folder_is_the_users_or_refuses() {
    let root = crate::store::scratch::dir();
    let home = root.join("home");
    let (cfg, own, seeded) = (home.join(".claude"), root.join("own"), root.join("seeded.json"));
    write(&home.join(".ssh/id_ed25519"), "a key");
    write(&home.join("dotfiles/CLAUDE.md"), "the user's");
    std::fs::create_dir_all(&cfg).unwrap();
    let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, cfg.join(name)).unwrap();
    link("../.ssh", "skills");
    let why = config_layout(&cfg, &own, &seeded, &[]).unwrap_err();
    assert!(why.contains("skills") && why.contains("is a link"), "{why}");
    assert!(
        why.contains(
            "turn Sandbox on in the project's settings (off first, if it's on), which asks"
        ),
        "{why}"
    );
    // Any name: a writable one, one of the others, the CLI's own file.
    for name in ["projects", "zzz", ".claude.json"] {
        std::fs::remove_file(cfg.join("skills")).ok();
        let _ = std::fs::remove_file(cfg.join("projects"));
        let _ = std::fs::remove_file(cfg.join("zzz"));
        link("../.ssh", name);
        let why = config_layout(&cfg, &own, &seeded, &[]).unwrap_err();
        assert!(why.contains("is a link"), "{name}: {why}");
        std::fs::remove_file(cfg.join(name)).unwrap();
    }
    // The user's, as recorded: shown from its target, where it leads in the cage.
    link("../dotfiles/CLAUDE.md", "CLAUDE.md");
    let mine = [(OsString::from("CLAUDE.md"), PathBuf::from("../dotfiles/CLAUDE.md"))];
    let real = std::fs::canonicalize(home.join("dotfiles/CLAUDE.md")).unwrap();
    assert_eq!(
        config_layout(&cfg, &own, &seeded, &mine).unwrap(),
        vec![
            Mount::Bind { from: cfg.clone(), to: cfg.clone() },
            Mount::ReadOnly { from: real, to: home.join("dotfiles/CLAUDE.md") },
        ]
    );
    // Recorded as saying something else: not the user's link.
    let other = [(OsString::from("CLAUDE.md"), PathBuf::from("../elsewhere/CLAUDE.md"))];
    assert!(config_layout(&cfg, &own, &seeded, &other).unwrap_err().contains("is a link"));
    // Leading into the folder, which sessions write: refused.
    write(&cfg.join("kept/CLAUDE.md"), "x");
    std::fs::remove_file(cfg.join("CLAUDE.md")).unwrap();
    link("kept/CLAUDE.md", "CLAUDE.md");
    let inside = [(OsString::from("CLAUDE.md"), PathBuf::from("kept/CLAUDE.md"))];
    let why = config_layout(&cfg, &own, &seeded, &inside).unwrap_err();
    assert!(why.contains("leads into Claude Code's folder"), "{why}");
    // Leading nowhere, recorded at any name: a session could make where it leads, in its own
    // home, what the next start's CLI reads as the user's (stow-style dotfiles not checked out
    // yet). Refused.
    std::fs::remove_dir_all(cfg.join("kept")).unwrap();
    std::fs::remove_file(cfg.join("CLAUDE.md")).unwrap();
    for name in ["settings.json", "CLAUDE.md", "agents", "projects", "zzz"] {
        let to = format!("../dotfiles/claude/{name}");
        link(&to, name);
        let gone = [(OsString::from(name), PathBuf::from(&to))];
        let why = config_layout(&cfg, &own, &seeded, &gone).unwrap_err();
        let said = format!("leads to {to}, which doesn't exist: create it, or remove the link");
        assert!(why.contains(name) && why.contains(&said), "{why}");
        std::fs::remove_file(cfg.join(name)).unwrap();
    }
    // A name or target that isn't text can't be recorded: not offered as kept.
    use std::os::unix::ffi::OsStrExt;
    let odd = std::ffi::OsStr::from_bytes(b"../dotfiles/sk\xffills");
    std::os::unix::fs::symlink(odd, cfg.join("skills")).unwrap();
    let why = config_layout(&cfg, &own, &seeded, &[]).unwrap_err();
    assert!(why.contains("isn't text, so taskman can't keep it as yours"), "{why}");
    assert!(!why.contains("off and on"), "{why}");
}

/// `sandbox-exec` opens each path `build` gave `--ro-bind-fd` without following a link, and
/// passes its descriptor: an entry made a link since the preflight refuses the start.
#[test]
fn sandbox_exec_pins_each_entry_by_its_descriptor() {
    let root = crate::store::scratch::dir();
    let (file, link) = (root.join("settings.json"), root.join("CLAUDE.md"));
    write(&file, "{}");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let args = |from: &Path| -> Vec<OsString> {
        ["--ro-bind", "/usr", "/usr", PIN, &from.to_string_lossy(), "/c/x", PIN, "7", "/c/y"]
            .map(OsString::from)
            .to_vec()
    };
    let (out, fds) = pin_entries(&args(&file)).unwrap();
    assert_eq!(fds.len(), 1);
    let fd = std::os::fd::AsRawFd::as_raw_fd(&fds[0]).to_string();
    let want: Vec<&str> = vec!["--ro-bind", "/usr", "/usr", PIN, &fd, "/c/x", PIN, "7", "/c/y"];
    assert_eq!(strings(&out), want);
    // Inherited by what it starts: not close-on-exec.
    // SAFETY: F_GETFD reads the descriptor's flags and nothing else.
    let flags = unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&fds[0]), libc::F_GETFD) };
    assert_eq!(flags & libc::FD_CLOEXEC, 0);
    let why = pin_entries(&args(&link)).unwrap_err();
    assert!(why.contains("became a link"), "{why}");
    assert!(pin_entries(&args(&root.join("missing"))).unwrap_err().contains("couldn't open"));
    // Past bubblewrap's `--` is the CLI's command line: nothing there is opened.
    let mut cli = args(&file);
    cli.splice(3..3, ["--".into(), "/claude".into()]);
    let (out, fds) = pin_entries(&cli).unwrap();
    assert_eq!((out, fds.len()), (cli, 0));
}

/// Makes a named pipe at `at`.
fn fifo(at: &Path) {
    let c = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: mkfifo reads the path, a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// The login is left live, so it must be a plain file, as Claude Code writes it: a link there, or
/// anything else, refuses the start, as the user's other sessions would write their login through
/// it. A pipe or a socket at a name shown in the cage refuses too, as the next CLI would stop
/// reading it, directly or through a link of the user's; one at any other name is hidden like
/// any other file. And `sandbox-exec` refuses one made after the check.
#[test]
fn a_login_or_a_shown_entry_that_isnt_plain_refuses() {
    let root = crate::store::scratch::dir();
    let (cfg, own, seeded) = (root.join("cfg"), root.join("own"), root.join("seeded.json"));
    let login = cfg.join(".credentials.json");
    std::fs::create_dir_all(&cfg).unwrap();
    // None yet, as before the first /login: nothing to check.
    assert!(config_layout(&cfg, &own, &seeded, &[]).is_ok());
    write(&root.join("elsewhere.json"), "{}");
    std::os::unix::fs::symlink("../elsewhere.json", &login).unwrap();
    let mine = [(OsString::from(".credentials.json"), PathBuf::from("../elsewhere.json"))];
    for links in [&[][..], &mine[..]] {
        let why = config_layout(&cfg, &own, &seeded, links).unwrap_err();
        assert!(why.contains(".credentials.json isn't a plain file"), "{why}");
        assert!(why.contains("run /login"), "{why}");
    }
    std::fs::remove_file(&login).unwrap();
    std::fs::create_dir(&login).unwrap();
    assert!(config_layout(&cfg, &own, &seeded, &[]).is_err(), "a folder");
    std::fs::remove_dir(&login).unwrap();
    write(&login, "{}");
    assert_eq!(config_layout(&cfg, &own, &seeded, &[]).unwrap().len(), 1, "left live");

    // A pipe at a name shown, or reached through a link of the user's; a socket.
    let settings = cfg.join("settings.json");
    fifo(&settings);
    let why = config_layout(&cfg, &own, &seeded, &[]).unwrap_err();
    assert!(why.contains("settings.json is neither a file nor a folder"), "{why}");
    std::fs::remove_file(&settings).unwrap();
    fifo(&root.join("pipe"));
    std::os::unix::fs::symlink("../pipe", &settings).unwrap();
    let mine = [(OsString::from("settings.json"), PathBuf::from("../pipe"))];
    let why = config_layout(&cfg, &own, &seeded, &mine).unwrap_err();
    assert!(why.contains("pipe is neither a file nor a folder"), "{why}");
    std::fs::remove_file(&settings).unwrap();
    // Through the folder's descriptor: its path is longer than a socket's may be.
    let folder = std::fs::File::open(&cfg).unwrap();
    let short = format!("/proc/self/fd/{}/CLAUDE.md", std::os::fd::AsRawFd::as_raw_fd(&folder));
    let _socket = std::os::unix::net::UnixListener::bind(short).unwrap();
    assert!(config_layout(&cfg, &own, &seeded, &[]).unwrap_err().contains("neither"));
    std::fs::remove_file(cfg.join("CLAUDE.md")).unwrap();
    // At any other name, hidden as any file is.
    fifo(&cfg.join("zzz"));
    let layout = config_layout(&cfg, &own, &seeded, &[]).unwrap();
    let hidden = Mount::ReadOnly { from: "/dev/null".into(), to: cfg.join("zzz") };
    assert!(layout.contains(&hidden), "{layout:?}");

    // Made a pipe after the check.
    let args: Vec<OsString> =
        [PIN, &root.join("pipe").to_string_lossy(), "/c/x"].map(OsString::from).to_vec();
    assert!(pin_entries(&args).unwrap_err().contains("neither a file nor a folder"));
}

/// Every name on the lists is covered by its list, never hidden or left live.
#[test]
fn each_listed_entry_gets_its_lists_mount() {
    let root = crate::store::scratch::dir();
    let (cfg, own, seeded) = (root.join("cfg"), root.join("own"), root.join("seeded.json"));
    for n in READ_ONLY.iter().chain(&WRITABLE) {
        if n.contains('.') {
            write(&cfg.join(n), "");
        } else {
            std::fs::create_dir_all(cfg.join(n)).unwrap();
        }
    }
    let layout = config_layout(&cfg, &own, &seeded, &[]).unwrap();
    for n in READ_ONLY {
        assert!(layout.contains(&Mount::ReadOnly { from: cfg.join(n), to: cfg.join(n) }), "{n}");
    }
    for n in WRITABLE {
        assert!(layout.contains(&Mount::Bind { from: own.join(n), to: cfg.join(n) }), "{n}");
    }
    assert_eq!(layout.len(), 1 + READ_ONLY.len() + WRITABLE.len());
}

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

/// `prepare` makes the clone's folders the user's alone, keeps what the clone's copies hold from
/// one start to the next, and writes the seeded `.claude.json` and `.gitconfig` afresh, through no
/// link left in the home.
#[test]
fn prepare_makes_the_clones_own_folders_and_files() {
    let root = crate::store::scratch::dir();
    let places = Places { root: root.join("state/clones/0123456789abcdef") };
    let clone = root.join("state/clones/ENG-52");
    let host = root.join("host.json");
    write(
        &host,
        r#"{"oauthAccount":{"emailAddress":"eng@example.com"},"userID":"u1",
            "hasCompletedOnboarding":false,"mcpServers":{"x":{"command":"evil"}},
            "projects":{"/src/acme":{"mcpServers":{}}},"primaryApiKey":"k","numStartups":7}"#,
    );
    prepare(&places, &clone, &host, "Eng \"E\" Doe", "eng@example.com").unwrap();
    let mut folders = vec![places.root.clone(), places.home(), places.config()];
    folders.extend([places.cache(), places.outbox()]);
    folders.extend(WRITABLE.iter().filter(|n| **n != HISTORY).map(|n| places.config().join(n)));
    for f in &folders {
        assert!(f.is_dir(), "{}", f.display());
        assert_eq!(mode(f), 0o700, "{}", f.display());
    }
    let history = places.config().join(HISTORY);
    assert_eq!(std::fs::read_to_string(&history).unwrap(), "");
    let seeded: serde_json::Value =
        serde_json::from_slice(&std::fs::read(places.claude_json()).unwrap()).unwrap();
    let clone_key = clone.to_str().unwrap();
    assert_eq!(
        seeded,
        serde_json::json!({
            "oauthAccount": {"emailAddress": "eng@example.com"},
            "userID": "u1",
            "hasCompletedOnboarding": true,
            "autoUpdates": false,
            "autoConnectIde": false,
            "autoInstallIdeExtension": false,
            "projects": {clone_key: {"hasTrustDialogAccepted": true,
                                      "hasCompletedProjectOnboarding": true}},
        })
    );
    assert_eq!(mode(&places.claude_json()), 0o600);
    assert_eq!(
        std::fs::read_to_string(places.gitconfig()).unwrap(),
        "[user]\n\tname = \"Eng \\\"E\\\" Doe\"\n\temail = \"eng@example.com\"\n"
    );

    // What the session left: its history and transcripts kept, a link where the seeded file was
    // replaced and the file it led to untouched, a folder opened up closed again.
    write(&history, "a prompt\n");
    write(&places.config().join("projects/x/one.jsonl"), "a transcript");
    let elsewhere = root.join("elsewhere.json");
    write(&elsewhere, "the user's");
    std::fs::remove_file(places.claude_json()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, places.claude_json()).unwrap();
    std::fs::set_permissions(places.cache(), std::fs::Permissions::from_mode(0o755)).unwrap();
    prepare(&places, &clone, &root.join("none.json"), "eng", "eng@example.com").unwrap();
    assert_eq!(std::fs::read_to_string(&history).unwrap(), "a prompt\n");
    assert!(places.config().join("projects/x/one.jsonl").is_file());
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "the user's");
    assert!(!std::fs::symlink_metadata(places.claude_json()).unwrap().file_type().is_symlink());
    assert_eq!(mode(&places.cache()), 0o700);
    let leftovers: Vec<_> = std::fs::read_dir(places.home())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // A writable folder that's a link, or a user's file that isn't JSON, fails the start.
    std::fs::remove_dir(places.config().join("todos")).unwrap();
    std::os::unix::fs::symlink(&root, places.config().join("todos")).unwrap();
    assert!(prepare(&places, &clone, &host, "eng", "e@example.com").unwrap_err().contains("todos"));
    std::fs::remove_file(places.config().join("todos")).unwrap();
    write(&host, "[1]");
    assert!(prepare(&places, &clone, &host, "eng", "e@example.com").is_err());
}

/// A link the last session left in its home, on the way to a mount's destination, goes before
/// the next start, with what it leads to untouched; folders and paths outside the home stay.
#[test]
fn links_on_the_way_to_a_mount_are_taken_away() {
    let root = crate::store::scratch::dir().join("unlink");
    let (home, own) = (root.join("home"), root.join("own"));
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("bin")).unwrap();
    std::fs::create_dir_all(own.join(".local/state")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, own.join(".cargo")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, own.join(".local/state/taskman")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, own.join(".gitconfig")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, own.join("unrelated")).unwrap();
    let dests = [
        home.join(".cargo/bin"),
        home.join(".local/state/taskman/clones/x/outbox"),
        home.join(".gitconfig"),
        PathBuf::from("/usr/bin"),
    ];
    unlink_on_the_way(&home, &own, &dests).unwrap();
    for gone in [".cargo", ".local/state/taskman", ".gitconfig"] {
        assert!(std::fs::symlink_metadata(own.join(gone)).is_err(), "{gone}");
    }
    assert!(own.join(".local/state").is_dir(), "a folder on the way went");
    assert!(std::fs::symlink_metadata(own.join("unrelated")).is_ok(), "not on any way");
    assert!(elsewhere.join("bin").is_dir(), "what a link led to was touched");
}

/// git's configuration quotes what git would read otherwise, and refuses a line break, which
/// would start a setting of its own.
#[test]
fn the_gitconfig_holds_only_the_author() {
    assert_eq!(
        gitconfig("a\\b", "c#d;e").unwrap(),
        "[user]\n\tname = \"a\\\\b\"\n\temail = \"c#d;e\"\n"
    );
    assert!(gitconfig("eng\n[core]\n\thooksPath = /x", "e").is_err());
    assert!(gitconfig("eng", "e\r").is_err());
    // What the user hasn't set is left out, not set empty, which git would refuse.
    assert_eq!(gitconfig("", "e@example.com").unwrap(), "[user]\n\temail = \"e@example.com\"\n");
    assert_eq!(gitconfig("", "").unwrap(), "");
}

fn stub_inputs() -> CageInputs {
    let places =
        Places { root: "/home/tester/.local/state/taskman/clones/0123456789abcdef".into() };
    let cfg = PathBuf::from("/home/tester/.claude");
    let config = vec![
        Mount::Bind { from: cfg.clone(), to: cfg.clone() },
        Mount::ReadOnly { from: cfg.join("settings.json"), to: cfg.join("settings.json") },
        Mount::Bind { from: places.config().join("projects"), to: cfg.join("projects") },
        Mount::Empty { at: cfg.join("ide") },
    ];
    let env = [
        (
            "PATH",
            concat!(
                "/home/tester/.cargo/bin:/usr/local/bin:/opt/tool/bin:/home/tester/.cargo/bin:",
                "/usr/bin:/home/tester/bin:/opt/../etc"
            ),
        ),
        ("HOME", "/somewhere/else"),
        ("USER", "tester"),
        ("LOGNAME", "tester"),
        ("TERM", "xterm-kitty"),
        ("LANG", "en_GB.UTF-8"),
        ("LC_ALL", "C"),
        ("TZ", "Europe/London"),
        ("SHELL", "/usr/bin/zsh"),
        ("TMPDIR", "/var/tmp/x"),
        ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
        ("ANTHROPIC_API_KEY", "k"),
        ("LD_PRELOAD", "/tmp/x.so"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("TMUX", "/tmp/tmux-1000/default,1,0"),
        ("https_proxy", "http://u:p@proxy.example.com"),
        ("HTTPS_PROXY", "http://proxy.example.com:3128"),
        ("NO_PROXY", "localhost"),
    ];
    CageInputs {
        taskman: "/home/tester/.cargo/bin/taskman".into(),
        bwrap: "/usr/bin/bwrap".into(),
        home: "/home/tester".into(),
        places,
        cfg,
        config,
        clone: "/home/tester/.local/state/taskman/clones/ENG-52".into(),
        programs: vec!["/opt/claude/claude".into(), "/home/tester/.cargo/bin/taskman".into()],
        cli: vec!["/opt/claude/claude".into(), "--settings".into(), "{}".into()],
        look: Look {
            system: vec![("/usr".into(), None), ("/bin".into(), Some("usr/bin".into()))],
            resolver: Some("/run/systemd/resolve/stub-resolv.conf".into()),
            shown: vec!["/home/tester/.cargo/bin".into(), "/opt".into()],
        },
        env: env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
    }
}

/// The places a mount names, in order, as `(option, source, destination)`.
fn mounts(args: &[String]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() && args[i] != "--" {
        let a = args[i].as_str();
        match a {
            "--bind" | "--ro-bind" | "--ro-bind-fd" | "--symlink" => {
                out.push((a.to_string(), args[i + 1].clone(), args[i + 2].clone()));
                i += 3;
            }
            "--tmpfs" | "--remount-ro" | "--proc" | "--dev" | "--chdir" | "--size" => {
                out.push((a.to_string(), String::new(), args[i + 1].clone()));
                i += 2;
            }
            _ => i += 1,
        }
    }
    out
}

/// The cage is `taskman sandbox-exec` starting bubblewrap and then the CLI: its own namespaces
/// but the network, and the terminal passed in (no new session); the system read-only, then the
/// home, the folders shown, the config folder, the clone's own folders and the clone, and the
/// programs last; the empty folders made read-only after all that; in the clone.
#[test]
fn the_cage_mounts_in_order_over_what_it_must_cover() {
    let i = stub_inputs();
    let cage = build(&i).unwrap();
    assert_eq!(cage.program, i.taskman);
    let args = strings(&cage.args);
    assert_eq!(args[..3], ["sandbox-exec", "--", "/usr/bin/bwrap"]);
    let bw = &args[3..];
    let cut = bw.iter().position(|a| a == "--").unwrap();
    assert_eq!(bw[cut + 1..], ["/opt/claude/claude", "--settings", "{}"]);
    for flag in ["--unshare-all", "--share-net", "--die-with-parent"] {
        assert!(bw[..cut].contains(&flag.to_string()), "{flag}");
    }
    for flag in ["--new-session", "--seccomp", "--add-seccomp-fd", "--disable-userns", "--dev-bind"]
    {
        assert!(!bw.contains(&flag.to_string()), "{flag}");
    }
    let s = |o: &str, f: &str, t: &str| (o.to_string(), f.to_string(), t.to_string());
    let (home, state) = ("/home/tester", "/home/tester/.local/state/taskman/clones");
    let own = format!("{state}/0123456789abcdef");
    assert_eq!(
        mounts(bw),
        vec![
            s("--ro-bind", "/usr", "/usr"),
            s("--symlink", "usr/bin", "/bin"),
            s("--ro-bind", "/etc", "/etc"),
            s(
                "--ro-bind",
                "/run/systemd/resolve/stub-resolv.conf",
                "/run/systemd/resolve/stub-resolv.conf"
            ),
            s("--proc", "", "/proc"),
            s("--dev", "", "/dev"),
            s("--tmpfs", "", "/dev/shm"),
            s("--size", "", "1073741824"),
            s("--tmpfs", "", "/tmp"),
            s("--bind", &format!("{own}/home"), home),
            s("--ro-bind", &format!("{own}/home/.gitconfig"), &format!("{home}/.gitconfig")),
            s("--ro-bind", "/home/tester/.cargo/bin", "/home/tester/.cargo/bin"),
            s("--ro-bind", "/opt", "/opt"),
            s("--bind", "/home/tester/.claude", "/home/tester/.claude"),
            // By its descriptor, which `sandbox-exec` opens (`pin_entries`).
            s(
                "--ro-bind-fd",
                "/home/tester/.claude/settings.json",
                "/home/tester/.claude/settings.json"
            ),
            s("--bind", &format!("{own}/config/projects"), "/home/tester/.claude/projects"),
            s("--tmpfs", "", "/home/tester/.claude/ide"),
            s("--bind", &format!("{own}/outbox"), &format!("{own}/outbox")),
            s("--bind", &format!("{own}/cache"), &format!("{own}/cache")),
            s("--bind", &format!("{state}/ENG-52"), &format!("{state}/ENG-52")),
            s("--ro-bind", "/opt/claude/claude", "/opt/claude/claude"),
            s("--ro-bind", "/home/tester/.cargo/bin/taskman", "/home/tester/.cargo/bin/taskman"),
            s("--remount-ro", "", "/dev/shm"),
            s("--remount-ro", "", "/home/tester/.claude/ide"),
            s("--chdir", "", &format!("{state}/ENG-52")),
        ]
    );
}

/// The cage's environment is the allow-list and nothing of the host's beyond it: `PATH` from the
/// host's folders under a folder shown, in its order, then the system's; the user's terminal and
/// locale; `/tmp`; the clone's caches; the CLI's switches; a proxy without credentials.
#[test]
fn the_cages_environment_is_the_allow_list() {
    let mut i = stub_inputs();
    let env: BTreeMap<String, String> = build(&i)
        .unwrap()
        .env
        .iter()
        .map(|(k, v)| (k.to_string_lossy().into(), v.to_string_lossy().into()))
        .collect();
    let cache = "/home/tester/.local/state/taskman/clones/0123456789abcdef/cache";
    let want: BTreeMap<String, String> = [
        ("PATH", "/home/tester/.cargo/bin:/opt/tool/bin:/usr/bin:/bin"),
        ("HOME", "/home/tester"),
        ("USER", "tester"),
        ("LOGNAME", "tester"),
        ("SHELL", "/bin/bash"),
        ("TERM", "xterm-kitty"),
        ("LANG", "en_GB.UTF-8"),
        ("LC_ALL", "C"),
        ("TZ", "Europe/London"),
        ("TMPDIR", "/tmp"),
        ("XDG_CACHE_HOME", cache),
        ("CARGO_HOME", &format!("{cache}/cargo")),
        ("npm_config_cache", &format!("{cache}/npm")),
        ("GOMODCACHE", &format!("{cache}/gomod")),
        ("GOCACHE", &format!("{cache}/go")),
        ("PIP_CACHE_DIR", &format!("{cache}/pip")),
        ("DISABLE_AUTOUPDATER", "1"),
        ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
        ("CLAUDE_CODE_AUTO_CONNECT_IDE", "false"),
        ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1"),
        ("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1"),
        ("HTTPS_PROXY", "http://proxy.example.com:3128"),
        ("NO_PROXY", "localhost"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .chain(pins())
    .collect();
    assert_eq!(env, want);
    assert_eq!(env["GIT_CONFIG_KEY_0"], "core.fsmonitor");

    // The config folder the user names, by the path the cage shows; defaults for what's unset.
    i.env.retain(|(k, _)| !["TERM", "LANG", "PATH"].contains(&k.to_str().unwrap()));
    i.env.push(("CLAUDE_CONFIG_DIR".into(), "rel/config".into()));
    let env = build(&i).unwrap().env;
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_string_lossy());
    assert_eq!(get("CLAUDE_CONFIG_DIR").as_deref(), Some("/home/tester/.claude"));
    assert_eq!(get("TERM").as_deref(), Some("xterm-256color"));
    assert_eq!(get("LANG").as_deref(), Some("C.UTF-8"));
    assert_eq!(get("PATH").as_deref(), Some("/usr/bin:/bin"));
}

/// The variables that pin git's configuration in the cage (`env::GIT_PINS`, `env::GIT_NO_LOCKS`).
fn pins() -> Vec<(String, String)> {
    let pins = crate::sandbox::env::GIT_PINS;
    let mut out = vec![("GIT_CONFIG_COUNT".to_string(), pins.len().to_string())];
    for (n, (k, v)) in pins.iter().enumerate() {
        out.push((format!("GIT_CONFIG_KEY_{n}"), k.to_string()));
        out.push((format!("GIT_CONFIG_VALUE_{n}"), v.to_string()));
    }
    let (k, v) = crate::sandbox::env::GIT_NO_LOCKS;
    out.push((k.to_string(), v.to_string()));
    out
}

/// git given the cage's pins runs no fsmonitor a clone's configuration names, as the CLI's own
/// git and the user's hooks' would be told to, through `commondir` or `.git/config`, nor a
/// `post-index-change` hook its `core.hooksPath` names on `git status`: without them it does.
#[test]
fn the_cages_git_runs_no_fsmonitor_the_clone_names() {
    let dir = crate::store::scratch::dir().join("cage-fsmonitor");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("ran");
    let hook = dir.join("monitor");
    std::fs::write(&hook, format!("#!/bin/sh\necho x >> '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let git = || {
        let mut git = crate::clone::tests::isolated_git();
        git.current_dir(&dir);
        git
    };
    assert!(git().args(["init", "-q"]).status().unwrap().success());
    let set = git().args(["config", "core.fsmonitor"]).arg(&hook).status().unwrap();
    assert!(set.success());
    let status = |pinned: bool| {
        let _ = std::fs::remove_file(&marker);
        let mut cmd = git();
        if pinned {
            cmd.envs(pins());
        }
        assert!(cmd.args(["status", "--porcelain"]).output().unwrap().status.success());
        marker.exists()
    };
    assert!(status(false), "git ran no fsmonitor even unpinned: the test sees nothing");
    assert!(!status(true), "the clone's fsmonitor ran with the cage's pins");
    // A hook the index's refresh runs, in a hooks folder the clone's configuration names.
    assert!(git().args(["config", "--unset", "core.fsmonitor"]).status().unwrap().success());
    let hooks = dir.join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    std::fs::copy(&hook, hooks.join("post-index-change")).unwrap();
    let set = git().args(["config", "core.hooksPath"]).arg(&hooks).status().unwrap();
    assert!(set.success());
    std::fs::write(dir.join("a"), "a").unwrap();
    assert!(git().args(["add", "a"]).status().unwrap().success());
    let refresh = |pinned: bool, at: u64| {
        // A tracked file whose time changed: `git status` refreshes the index, and would write it.
        let f = std::fs::File::options().write(true).open(dir.join("a")).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
        status(pinned)
    };
    assert!(
        refresh(false, 1_000_000),
        "git ran no index hook even unpinned: the test sees nothing"
    );
    assert!(!refresh(true, 2_000_000), "the clone's post-index-change hook ran with the pins");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The cage isn't built from a relative path or one with `..`, a clone that overlaps its own
/// folders, a folder shown that holds what the cage keeps apart, a proxy with credentials, no
/// CLI, or a CLI's program it doesn't show read-only, which the cage's PATH would find.
#[test]
fn the_cage_refuses_what_it_cant_keep() {
    let refused = |change: &dyn Fn(&mut CageInputs), says: &str| {
        let mut i = stub_inputs();
        change(&mut i);
        let why = build(&i).unwrap_err();
        assert!(why.contains(says), "{why}");
    };
    refused(&|i| i.clone = "clones/ENG-52".into(), "absolute");
    refused(&|i| i.cli[0] = "node".into(), "isn't among the programs the sandbox shows");
    refused(&|i| i.cli[0] = "/opt/node/bin/node".into(), "isn't among the programs");
    refused(&|i| i.programs.push("/opt/../home/tester/.ssh".into()), "absolute");
    refused(&|i| i.look.shown.push("/home/tester/./x/..".into()), "absolute");
    refused(&|i| i.clone = i.places.root.join("clone"), "overlap");
    refused(&|i| i.places.root = i.clone.join("own"), "overlap");
    refused(&|i| i.look.shown.push("/home".into()), "holds your home folder");
    refused(&|i| i.look.shown.push("/home/tester/.local/state".into()), "holds");
    refused(
        &|i| i.env.push(("HTTP_PROXY".into(), "http://eng:pw@proxy.example.com".into())),
        "HTTP_PROXY",
    );
    refused(&|i| i.cli.clear(), "no CLI");
}

/// `sandbox-exec` takes `--` and a program by its absolute path, and starts nothing else.
#[test]
fn sandbox_exec_takes_an_absolute_program() {
    assert_eq!(exec(&[]), 2);
    assert_eq!(exec(&["/usr/bin/bwrap".into()]), 2);
    assert_eq!(exec(&["--".into()]), 2);
    assert_eq!(exec(&["--".into(), "bwrap".into(), "--help".into()]), 2);
}

/// This test, run as this test binary's only one, with `--` then `sandbox-exec` and its
/// arguments, is taskman's `sandbox-exec` (`exec`); with `--` then `PROBE` and its steps, the
/// probe the cage runs as its CLI. Run as a test, it does nothing. A unit test can't run taskman's
/// own binary, which the test binary isn't.
#[test]
fn stand_in() {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let Some(at) = argv.iter().position(|a| a == "--") else { return };
    let rest = &argv[at + 1..];
    match rest.first().and_then(|a| a.to_str()) {
        Some("sandbox-exec") => std::process::exit(exec(&rest[1..])),
        Some(PROBE) => {
            use std::io::Write;
            let out = probe(&rest[1..]);
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(format!("\n{out}").as_bytes());
            let _ = stdout.flush();
            std::process::exit(0)
        }
        _ => {}
    }
}

const STAND_IN: &str = "sandbox::cage::tests::stand_in";
const PROBE: &str = "cage-probe";

/// The command line that runs `stand_in` in this test binary, with `rest` after its `--`.
fn stand_in_args(rest: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> =
        ["--exact", STAND_IN, "--nocapture", "--"].iter().map(OsString::from).collect();
    args.extend(rest);
    args
}

/// The probe's steps, each a word and a path, and a line of what it found for each: `see` (whether
/// it's there), `ls` (its names), `read` (its text), `write` (whether a file can be written
/// there), `wait` (until it's there), `env` (the environment) and `ioctls` (each ioctl that types
/// into a terminal).
fn probe(steps: &[OsString]) -> String {
    let mut out = String::new();
    for pair in steps.chunks(2) {
        let (step, path) = (pair[0].to_string_lossy(), Path::new(&pair[1]));
        let shown = path.display();
        match step.as_ref() {
            "see" => {
                let seen = std::fs::symlink_metadata(path).is_ok();
                out += &format!("PROBE see {shown} {}\n", if seen { "yes" } else { "no" });
            }
            "ls" => {
                let names = match std::fs::read_dir(path) {
                    Ok(d) => {
                        let mut n: Vec<String> =
                            d.map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
                        n.sort();
                        n.join(",")
                    }
                    Err(e) => format!("error {}", e.raw_os_error().unwrap_or(0)),
                };
                out += &format!("PROBE ls {shown} {names}\n");
            }
            "read" => {
                let text = std::fs::read_to_string(path).map_err(|e| e.raw_os_error());
                out += &format!("PROBE read {shown} {text:?}\n");
            }
            "write" => {
                use std::io::Write;
                let wrote = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(path)
                    .and_then(|mut f| f.write_all(b"x"));
                let said = match wrote {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("errno {}", e.raw_os_error().unwrap_or(0)),
                };
                out += &format!("PROBE write {shown} {said}\n");
            }
            "wait" => {
                // Until the test outside makes it, for at most 20 seconds.
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while !path.exists() && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                out += &format!("PROBE wait {shown} {}\n", path.exists());
            }
            "env" => {
                // But the one a coverage build's profiling runtime sets in this very process as it
                // starts: the probe's own, not what it was given.
                let own = |k: &std::ffi::OsStr| k == "__LLVM_PROFILE_RT_INIT_ONCE";
                for (k, v) in std::env::vars_os().filter(|(k, _)| !own(k)) {
                    out +=
                        &format!("PROBE env - {}={}\n", k.to_string_lossy(), v.to_string_lossy());
                }
            }
            "ioctls" => {
                for (name, said) in ioctls() {
                    out += &format!("PROBE ioctl {name} {said}\n");
                }
            }
            other => out += &format!("PROBE unknown {other}\n"),
        }
    }
    out
}

/// What each ioctl that types into a terminal or reads a console gives, as an errno, on
/// `/dev/null`: none of them is one it takes (ENOTTY), so EPERM is the filter's. TIOCSTI, TIOCSTI
/// with bit 32 set (the same call, as the kernel truncates the request), TIOCLINUX, and on x86_64
/// TIOCSTI through i386's `int 0x80` and through x32.
fn ioctls() -> Vec<(&'static str, String)> {
    use std::os::fd::AsRawFd;
    let null = std::fs::File::open("/dev/null").unwrap();
    let fd = libc::c_long::from(null.as_raw_fd());
    let sti = crate::jail::request(libc::TIOCSTI);
    let console = crate::jail::request(libc::TIOCLINUX);
    let mut byte = 0u8;
    let byte: *mut u8 = &raw mut byte;
    let errno = |r: libc::c_long| {
        if r == -1 {
            format!("errno {}", std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            "allowed".to_string()
        }
    };
    // SAFETY: ioctls on /dev/null, which this function holds open, each with a pointer to a byte
    // of this frame's.
    let call = |nr: libc::c_long, req: u64| errno(unsafe { libc::syscall(nr, fd, req, byte) });
    #[cfg_attr(not(target_arch = "x86_64"), expect(unused_mut, reason = "x86_64 adds more"))]
    let mut out = vec![
        ("tiocsti", call(libc::SYS_ioctl, sti)),
        ("tiocsti-bit-32", call(libc::SYS_ioctl, sti | 1 << 32)),
        ("tioclinux", call(libc::SYS_ioctl, console)),
    ];
    #[cfg(target_arch = "x86_64")]
    {
        out.push(("x32", call(0x4000_0000 | 514, sti)));
        let fd = i32::try_from(fd).unwrap();
        out.push(("int-0x80", int80_ioctl(fd, u32::try_from(sti).unwrap())));
    }
    drop(null);
    out
}

/// TIOCSTI on `fd` through i386's system call gate, `int 0x80`, in a child process, as a kernel
/// built without i386's ABI ends the process instead of answering: what the call gave as an errno,
/// or the signal that ended it.
#[cfg(target_arch = "x86_64")]
fn int80_ioctl(fd: i32, req: u32) -> String {
    // SAFETY: the child makes one system call and ends, allocating nothing.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let ret: i64;
        // SAFETY: i386's ioctl (54) on a descriptor of this process's, with no memory it reads
        // (a null pointer, which fails it if it gets that far); rbx, which the compiler keeps,
        // is swapped back; r8 to r11 are clobbered by the call.
        unsafe {
            std::arch::asm!(
                "xchg {b}, rbx",
                "int 0x80",
                "xchg {b}, rbx",
                b = inout(reg) i64::from(fd) => _,
                inlateout("rax") 54_i64 => ret,
                in("rcx") u64::from(req),
                in("rdx") 0_u64,
                out("r8") _,
                out("r9") _,
                out("r10") _,
                out("r11") _,
            );
        }
        let low = u32::try_from(ret & 0xffff_ffff).unwrap_or(0).cast_signed();
        let code = if (-4095..0).contains(&low) { -low } else { 0 };
        // SAFETY: ends the child without running anything of the parent's.
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    // SAFETY: waits for the child just started, into a number of this frame's.
    if unsafe { libc::waitpid(pid, &raw mut status, 0) } != pid {
        return "lost".into();
    }
    if libc::WIFSIGNALED(status) {
        format!("signal {}", libc::WTERMSIG(status))
    } else if libc::WEXITSTATUS(status) == 0 {
        "allowed".into()
    } else {
        format!("errno {}", libc::WEXITSTATUS(status))
    }
}

/// A machine for the cage, in the test's scratch folder: a home with a config folder of each kind
/// of entry (`user_config`), private files and a toolchain; the state folder with the clone,
/// another clone and the clone's own folders; and a checkout.
struct Scene {
    home: PathBuf,
    cfg: PathBuf,
    state: PathBuf,
    places: Places,
    clone: PathBuf,
    other_clone: PathBuf,
    checkout: PathBuf,
}

impl Scene {
    fn new() -> Scene {
        let root = crate::store::scratch::dir();
        let home = root.join("home");
        let cfg = home.join(".claude");
        let state = crate::store::state_dir();
        let scene = Scene {
            places: Places { root: state.join("clones/0123456789abcdef") },
            clone: state.join("clones/ENG-52"),
            other_clone: state.join("clones/ENG-53"),
            checkout: root.join("src/acme"),
            home,
            cfg,
            state,
        };
        user_config(&scene.cfg);
        write(
            &scene.home.join(".claude.json"),
            r#"{"userID":"u1","mcpServers":{"x":{"command":"evil"}},"projects":{"/src/acme":{}}}"#,
        );
        write(&scene.home.join(".ssh/id_ed25519"), "a key");
        write(&scene.home.join(".cargo/credentials.toml"), "a token");
        write(&scene.home.join(".cargo/bin/tool"), "a tool");
        write(&scene.state.join("tickets.json"), "{}");
        write(&scene.clone.join("README"), "the clone");
        write(&scene.other_clone.join("README"), "another clone");
        write(&scene.checkout.join("README"), "the checkout");
        prepare(
            &scene.places,
            &scene.clone,
            &scene.home.join(".claude.json"),
            "eng",
            "eng@example.com",
        )
        .unwrap();
        write(&scene.places.config().join("projects/mine/one.jsonl"), "the clone's transcript");
        scene
    }

    /// The cage with this test binary as its CLI, running the probe's `steps`, and `env` as the
    /// host's environment.
    fn cage(&self, bwrap: &Path, env: &[(&str, &str)], steps: &[(&str, &Path)]) -> Cage {
        self.cage_with(bwrap, env, steps, &[])
    }

    /// `cage`, with `links` recorded as the user's (`config_layout`).
    fn cage_with(
        &self,
        bwrap: &Path,
        env: &[(&str, &str)],
        steps: &[(&str, &Path)],
        links: &[(OsString, PathBuf)],
    ) -> Cage {
        let exe = std::env::current_exe().unwrap();
        let mut probe: Vec<OsString> = vec![PROBE.into()];
        for (step, path) in steps {
            probe.extend([OsString::from(step), path.as_os_str().to_os_string()]);
        }
        let mut cli = vec![exe.clone().into_os_string()];
        cli.extend(stand_in_args(probe));
        let config =
            config_layout(&self.cfg, &self.places.config(), &self.places.claude_json(), links)
                .unwrap();
        let inputs = CageInputs {
            taskman: exe.clone(),
            bwrap: bwrap.to_path_buf(),
            home: self.home.clone(),
            places: self.places.clone(),
            cfg: self.cfg.clone(),
            config,
            clone: self.clone.clone(),
            programs: vec![exe],
            cli,
            look: Look::here(&toolchains(&self.home)),
            env: env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
        };
        build(&inputs).unwrap()
    }
}

/// Runs `cage` as a session's start would: taskman's `sandbox-exec` (this test binary's
/// `stand_in`) with only the cage's environment. What the probe found, by step and path.
fn run(cage: &Cage) -> BTreeMap<(String, String), Vec<String>> {
    let mut cmd = std::process::Command::new(&cage.program);
    cmd.args(stand_in_args(cage.args.iter().cloned()))
        .env_clear()
        .envs(cage.env.iter().cloned())
        .stdin(std::process::Stdio::null());
    // Not `proc::run`, which adds to the environment; bubblewrap ends with this test
    // (`--die-with-parent`), and nextest's own limit ends a test that hangs.
    let o = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let mut found: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for line in text.lines().filter_map(|l| l.strip_prefix("PROBE ")) {
        let mut words = line.splitn(3, ' ');
        let (step, path) = (words.next().unwrap(), words.next().unwrap_or(""));
        let said = words.next().unwrap_or("").to_string();
        found.entry((step.into(), path.into())).or_default().push(said);
    }
    assert!(
        !found.is_empty(),
        "the probe didn't run: {}\n{}",
        o.status,
        String::from_utf8_lossy(&o.stderr)
    );
    found
}

fn said(found: &BTreeMap<(String, String), Vec<String>>, step: &str, path: &Path) -> String {
    let key = (step.to_string(), path.display().to_string());
    found.get(&key).map(|s| s.join("|")).unwrap_or_else(|| format!("nothing for {key:?}"))
}

/// The host environment a cage is built from in these tests: the allow-list's, and others it must
/// drop.
fn host_env(scene: &Scene) -> Vec<(String, String)> {
    let path = format!(
        "{}:/usr/local/bin:/usr/bin:{}:/bin",
        scene.home.join(".cargo/bin").display(),
        scene.home.join(".ssh").display()
    );
    [
        ("PATH", path.as_str()),
        ("USER", "eng"),
        ("TERM", "xterm-256color"),
        ("LANG", "C.UTF-8"),
        ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
        ("ANTHROPIC_API_KEY", "k"),
        ("LD_PRELOAD", "/nonexistent.so"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("TMUX", "/tmp/tmux-1000/default,1,0"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// An IDE that starts while a session runs leaves its lock file, with the token to its server on
/// the host, in the config folder's `ide/`: with `ide/` there at the start (an IDE's earlier, or
/// the offer's), the cage never shows it.
#[cfg(target_os = "linux")]
#[test]
fn an_ides_lock_file_made_while_the_cage_runs_isnt_in_it() {
    let Some(host) = crate::jail::require() else { return };
    let scene = Scene::new();
    let ide = scene.cfg.join("ide");
    assert!(ide.is_dir());
    let (ready, go) = (scene.clone.join("ready"), scene.clone.join("go"));
    let steps: [(&str, &Path); 3] = [("write", &ready), ("wait", &go), ("ls", &ide)];
    let env = host_env(&scene);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let cage = scene.cage(&host.programs.bwrap, &env, &steps);
    let child = std::process::Command::new(&cage.program)
        .args(stand_in_args(cage.args.iter().cloned()))
        .env_clear()
        .envs(cage.env.iter().cloned())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !ready.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(ready.exists(), "the cage didn't start");
    // The host's IDE, meanwhile.
    std::fs::write(ide.join("40123.lock"), r#"{"authToken":"secret"}"#).unwrap();
    std::fs::write(&go, "").unwrap();
    let o = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let shown = format!("PROBE ls {} \n", ide.display());
    assert!(text.contains(&shown), "{text}\n{}", String::from_utf8_lossy(&o.stderr));
}

/// A link of the user's in the config folder, recorded as theirs, shows what it leads to in the
/// cage. An entry a session makes a link after the preflight looked (to the home's `.ssh`, here)
/// refuses the start: `sandbox-exec` opens each entry without following a link, and nothing runs.
/// The descriptors it pins them by don't reach the CLI.
#[cfg(target_os = "linux")]
#[test]
fn a_config_entry_shown_is_the_one_checked() {
    let Some(host) = crate::jail::require() else { return };
    let scene = Scene::new();
    let env = host_env(&scene);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let md = scene.cfg.join("CLAUDE.md");
    write(&scene.home.join("dotfiles/CLAUDE.md"), "the user's dotfile");
    std::fs::remove_file(&md).unwrap();
    std::os::unix::fs::symlink("../dotfiles/CLAUDE.md", &md).unwrap();
    let mine = [(OsString::from("CLAUDE.md"), PathBuf::from("../dotfiles/CLAUDE.md"))];
    let fds = Path::new("/proc/self/fd");
    let cage = scene.cage_with(&host.programs.bwrap, &env, &[("read", &md), ("ls", fds)], &mine);
    assert!(cage.args.iter().any(|a| a == PIN), "nothing pinned");
    let found = run(&cage);
    assert_eq!(said(&found, "read", &md), r#"Ok("the user's dotfile")"#);
    // The descriptors the entries were pinned by don't reach the CLI: the standard three and the
    // listing's own are all it has.
    assert_eq!(said(&found, "ls", fds), "0,1,2,3");

    // Checked as a file, then made a link before the start, with the folder it leads to in the
    // cage (the clone's home's) made by the last session, so bubblewrap could make the file.
    std::fs::create_dir_all(scene.places.home().join(".ssh")).unwrap();
    std::fs::remove_file(&md).unwrap();
    write(&md, "be brief");
    let cage = scene.cage(&host.programs.bwrap, &env, &[("read", &md)]);
    std::fs::remove_file(&md).unwrap();
    std::os::unix::fs::symlink("../.ssh/id_ed25519", &md).unwrap();
    let o = std::process::Command::new(&cage.program)
        .args(stand_in_args(cage.args.iter().cloned()))
        .env_clear()
        .envs(cage.env.iter().cloned())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(!o.status.success() && err.contains("became a link"), "{}\n{err}", o.status);
    assert!(!out.contains("PROBE") && !out.contains("a key"), "{out}");
}

/// From inside, the cage holds only what a sandboxed session may reach: no checkout, no other
/// clone, no private file of the home's, nothing else of the state folder's, no `/run/user` or
/// drives, and none of the user's transcripts or history; the config folder covered entry by entry,
/// a hidden entry and what's read-only failing to be written with EROFS; `/dev` with bubblewrap's
/// few nodes; and the environment the cage was given, exactly.
#[cfg(target_os = "linux")]
#[test]
fn the_cage_holds_only_what_it_permits() {
    let Some(host) = crate::jail::require() else { return };
    let scene = Scene::new();
    let env = host_env(&scene);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (cfg, home, own) = (&scene.cfg, &scene.home, &scene.places);
    let absent = [
        scene.checkout.clone(),
        scene.other_clone.clone(),
        home.join(".ssh"),
        home.join(".cargo/credentials.toml"),
        scene.state.join("tickets.json"),
        own.home(),
        own.config(),
        cfg.join("projects/-src-acme"),
        "/run/user".into(),
    ];
    let present = [
        scene.clone.join("README"),
        cfg.join(".credentials.json"),
        cfg.join("settings.json"),
        cfg.join("CLAUDE.md"),
        cfg.join("agents/reviewer.md"),
        cfg.join("projects/mine/one.jsonl"),
        home.join(".cargo/bin/tool"),
    ];
    let writable = [
        scene.clone.join("made-in-cage"),
        own.outbox().join("state"),
        own.cache().join("made"),
        cfg.join("projects/made.jsonl"),
        home.join("made"),
        PathBuf::from("/tmp/made"),
    ];
    let read_only = [
        cfg.join("settings.json"),
        cfg.join("agents/made.md"),
        cfg.join("ide/made"),
        home.join(".gitconfig"),
        home.join(".cargo/bin/made"),
        PathBuf::from("/usr/made"),
        PathBuf::from("/dev/shm/made"),
    ];
    let listed = [
        cfg.join("ide"),
        own.root.clone(),
        scene.state.clone(),
        scene.state.join("clones"),
        "/dev".into(),
        "/mnt".into(),
    ];
    let read = [
        cfg.join("history.jsonl"),
        cfg.join("stats.json"),
        cfg.join(".credentials.json"),
        home.join(".claude.json"),
    ];
    let mut steps: Vec<(&str, &Path)> = Vec::new();
    steps.extend(absent.iter().chain(&present).map(|p| ("see", p.as_path())));
    steps.extend(writable.iter().chain(&read_only).map(|p| ("write", p.as_path())));
    let stats = cfg.join("stats.json");
    steps.push(("write", &stats));
    steps.extend(listed.iter().map(|p| ("ls", p.as_path())));
    steps.extend(read.iter().map(|p| ("read", p.as_path())));
    steps.push(("env", Path::new("-")));
    let cage = scene.cage(&host.programs.bwrap, &env, &steps);
    let found = run(&cage);

    for p in &absent {
        assert_eq!(said(&found, "see", p), "no", "{}", p.display());
    }
    for p in &present {
        assert_eq!(said(&found, "see", p), "yes", "{}", p.display());
    }
    for p in &writable {
        assert_eq!(said(&found, "write", p), "ok", "{}", p.display());
    }
    for p in &read_only {
        assert_eq!(said(&found, "write", p), format!("errno {}", libc::EROFS), "{}", p.display());
    }
    // A hidden file is /dev/null, which bubblewrap's binds don't let be opened as a device.
    assert_eq!(said(&found, "write", &cfg.join("stats.json")), format!("errno {}", libc::EACCES));
    // What the cage wrote landed in the clone's own folders, not the user's.
    assert!(own.config().join("projects/made.jsonl").is_file());
    assert!(!cfg.join("projects/made.jsonl").exists());
    assert!(own.home().join("made").is_file());
    assert_eq!(std::fs::read_to_string(cfg.join("settings.json")).unwrap(), "{}");

    let ls = |p: &Path| said(&found, "ls", p);
    assert_eq!(ls(&cfg.join("ide")), "");
    assert_eq!(ls(&own.root), "cache,outbox");
    assert_eq!(ls(&scene.state), "clones");
    assert_eq!(ls(&scene.state.join("clones")), "0123456789abcdef,ENG-52");
    // Only the way to the resolver's file, when it's there.
    let mnt = match Look::here(&[]).resolver.as_deref().map(|r| r.strip_prefix("/mnt")) {
        Some(Ok(rest)) => rest.iter().next().unwrap().to_string_lossy().into_owned(),
        _ => format!("error {}", libc::ENOENT),
    };
    assert_eq!(ls(Path::new("/mnt")), mnt);
    let dev: BTreeSet<&str> = [
        "console", "core", "fd", "full", "null", "ptmx", "pts", "random", "shm", "stderr", "stdin",
        "stdout", "tty", "urandom", "zero",
    ]
    .into();
    let seen = ls(Path::new("/dev"));
    let seen: BTreeSet<&str> = seen.split(',').collect();
    // console only when bubblewrap's output is a terminal.
    assert!(seen.is_subset(&dev) && dev.len() - seen.len() <= 1, "{seen:?}");

    let read = |p: &Path| said(&found, "read", p);
    assert_eq!(read(&cfg.join("history.jsonl")), "Ok(\"\")");
    assert_eq!(read(&cfg.join("stats.json")), format!("Err(Some({}))", libc::EACCES));
    assert_eq!(read(&cfg.join(".credentials.json")), r#"Ok("{\"token\":\"mock\"}")"#);
    let seeded = read(&home.join(".claude.json"));
    assert!(
        seeded.contains("hasTrustDialogAccepted") && !seeded.contains("mcpServers"),
        "{seeded}"
    );
    assert!(!seeded.contains("/src/acme"), "{seeded}");

    let inside: BTreeSet<String> =
        found.get(&("env".into(), "-".into())).unwrap().iter().cloned().collect();
    let mut given: BTreeSet<String> = cage
        .env
        .iter()
        .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
        .collect();
    // bubblewrap sets PWD, to the folder it starts in, whatever it's given.
    given.insert(format!("PWD={}", scene.clone.display()));
    assert_eq!(inside, given);
    let names: BTreeSet<&str> = inside.iter().map(|kv| kv.split('=').next().unwrap()).collect();
    let allowed: BTreeSet<&str> = [
        "PATH",
        "PWD",
        "HOME",
        "USER",
        "SHELL",
        "TERM",
        "LANG",
        "TMPDIR",
        "XDG_CACHE_HOME",
        "CARGO_HOME",
        "npm_config_cache",
        "GOMODCACHE",
        "GOCACHE",
        "PIP_CACHE_DIR",
        "DISABLE_AUTOUPDATER",
        "ENABLE_CLAUDEAI_MCP_SERVERS",
        "CLAUDE_CODE_AUTO_CONNECT_IDE",
        "CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL",
        "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
    ]
    .into();
    let pins = pins();
    let allowed: BTreeSet<&str> =
        allowed.into_iter().chain(pins.iter().map(|(k, _)| &k[..])).collect();
    assert_eq!(names, allowed);
    let path = format!("PATH={}:/usr/bin:/bin", home.join(".cargo/bin").display());
    assert!(inside.contains(&path), "{inside:?}");
}

/// From inside the cage, which runs no inner sandbox, nothing types into a terminal: TIOCSTI,
/// TIOCSTI with bit 32 set, TIOCLINUX and, on x86_64, TIOCSTI through `int 0x80` and x32 each
/// fail with the filter's EPERM. Without the filter, each gives ENOTTY on the `/dev/null` they're
/// made on (or ENOSYS where x32 is off).
#[cfg(target_os = "linux")]
#[test]
fn nothing_in_the_cage_types_into_a_terminal() {
    let Some(host) = crate::jail::require() else { return };
    let scene = Scene::new();
    let cage =
        scene.cage(&host.programs.bwrap, &[("PATH", "/usr/bin")], &[("ioctls", Path::new("-"))]);
    let found = run(&cage);
    let eperm = format!("errno {}", libc::EPERM);
    let mut names = vec!["tiocsti", "tiocsti-bit-32", "tioclinux"];
    if cfg!(target_arch = "x86_64") {
        names.extend(["x32", "int-0x80"]);
    }
    for name in names {
        assert_eq!(said(&found, "ioctl", Path::new(name)), eperm, "{name}");
    }
}
