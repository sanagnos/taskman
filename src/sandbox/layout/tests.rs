use super::*;

/// git's own, with none of the user's configuration, for the repositories a test makes.
const ID: &str = "-c user.name=t -c user.email=t@example.com";

/// A folder of the test's own, resolved, as git reports paths.
fn scratch(name: &str) -> PathBuf {
    let dir = crate::store::scratch::dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// Runs `script` in `dir`, with none of the user's git configuration.
fn sh(dir: &Path, script: &str) {
    let o = std::process::Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
}

fn host() -> Host {
    crate::clone::make::tests::host()
}

/// A plain checkout, a linked worktree (of a checkout and of a bare repository) and a bare
/// repository kept beside its worktrees are taken (S4); a `.git` that names a separate git
/// folder, and a submodule, refuse with §4's action; so do a shallow, a SHA-256 and a partial
/// clone, by the extension or by a promisor remote. A remote whose `promisor` is false isn't
/// one (ext3 C).
#[test]
fn a_projects_layout_is_taken_or_refused_with_what_to_do() {
    let root = scratch("layouts");
    let script = format!(
        "git init -q -b main plain && git -C plain {ID} commit -q --allow-empty -m one && \
         git -C plain {ID} commit -q --allow-empty -m two && \
         git -C plain worktree add -q -b side \"$PWD/linked\" && \
         git clone -q --bare plain bare.git && \
         git -C bare.git worktree add -q -b bare-side \"$PWD/bare-side\" && \
         mkdir dotbare && git clone -q --bare plain dotbare/.bare && \
         printf 'gitdir: ./.bare\\n' > dotbare/.git && \
         git init -q -b main --separate-git-dir=\"$PWD/apart.git\" apart && \
         git -C apart {ID} commit -q --allow-empty -m one && \
         git init -q -b main super && git -C super {ID} commit -q --allow-empty -m one && \
         git -C super -c protocol.file.allow=always submodule add -q \"$PWD/plain\" sub && \
         git clone -q --depth 1 \"file://$PWD/plain\" shallow && \
         git init -q -b main --object-format=sha256 sha256 && \
         git clone -q plain partial && \
         git -C partial config core.repositoryformatversion 1 && \
         git -C partial config extensions.partialClone origin && \
         git clone -q plain promisor && git -C promisor config remote.origin.promisor true && \
         git clone -q plain unpromised && git -C unpromised config remote.origin.promisor false"
    );
    sh(&root, &script);
    let host = host();
    let judged = |name: &str| refusal(&host, &root.join(name), "0123456789abcdef");
    for taken in ["plain", "linked", "bare-side", "dotbare", "unpromised"] {
        assert_eq!(judged(taken), None, "{taken}");
    }
    for (name, said) in [
        ("apart", "names a separate git folder"),
        ("apart", "add the checkout that holds the git folder as the project, or turn Sandbox off"),
        ("super/sub", "is a submodule of another repository"),
        ("super/sub", "add the outer repository as the project, or turn Sandbox off"),
        ("shallow", "is shallow (.git/shallow)"),
        ("sha256", "keeps its objects as sha256 (extensions.objectFormat)"),
        ("partial", "is a partial clone (extensions.partialClone)"),
        ("promisor", "is a partial clone (its remote origin is a promisor)"),
    ] {
        let why = judged(name).unwrap_or_else(|| panic!("{name} was taken"));
        assert!(why.contains(said), "{name}: {why}");
        if ["shallow", "sha256", "partial", "promisor"].contains(&name) {
            assert!(why.ends_with(FULL_SHA1), "{why}");
        }
    }
    // No probe is left behind in the objects or the state folder.
    let left = |dir: &Path| {
        (std::fs::read_dir(dir).unwrap().flatten())
            .filter(|e| e.file_name().to_string_lossy().contains("probe"))
            .count()
    };
    assert_eq!(left(&root.join("plain/.git/objects")), 0);
    assert_eq!(left(&host.state), 0);
    let quarantines = std::fs::read_dir(root.join("plain/.git/objects")).unwrap().flatten();
    assert!(
        !quarantines.into_iter().any(|e| e.file_name().to_string_lossy().starts_with("taskman"))
    );
}

/// What a project's settings say of its extensions and remotes, as git reads them: a SHA-1
/// format, said in any case, is taken; any other refuses, naming it; a partial clone refuses by
/// the extension or by a remote that's a promisor, a name with no value counting as true.
#[test]
fn a_repositorys_extensions_and_promisors_are_judged() {
    let repo = Path::new("/src/acme");
    let e = |k: &str, v: Option<&str>| (k.to_string(), v.map(String::from));
    assert_eq!(config_refusal(repo, &[e("extensions.objectformat", Some("SHA1"))], &[]), None);
    let why = config_refusal(repo, &[e("extensions.objectformat", Some("sha256"))], &[]).unwrap();
    assert!(why.starts_with("/src/acme keeps its objects as sha256"), "{why}");
    let why = config_refusal(repo, &[e("extensions.partialclone", Some("origin"))], &[]).unwrap();
    assert!(why.contains("partial clone (extensions.partialClone)"), "{why}");
    let promisor = |v| config_refusal(repo, &[], &[e("remote.a b.promisor", v)]);
    assert!(promisor(None).is_some_and(|w| w.contains("its remote a b is a promisor")));
    assert!(promisor(Some("true")).is_some());
    assert_eq!(promisor(Some("false")), None);
    // As `-z` prints them: a name and its value on two lines, entries apart by a NUL.
    let out = b"extensions.objectformat\nsha256\0remote.a b.promisor\0";
    assert_eq!(
        entries(out),
        [e("extensions.objectformat", Some("sha256")), e("remote.a b.promisor", None)]
    );
}

/// A drive that takes a hard link, or failing that a rename that won't replace a file, takes the
/// probe, which leaves nothing; one that takes neither refuses, and the probe's folder goes too.
#[test]
fn a_drive_where_a_move_could_replace_a_file_refuses() {
    use crate::clone::fetch::tests::NO_LINKS;
    let dir = scratch("moves");
    for how in [0, 1] {
        NO_LINKS.set(how);
        let moved = moves(&dir, &format!("probe-{how}"));
        NO_LINKS.set(0);
        assert_eq!(moved, Ok(()), "{how}");
    }
    NO_LINKS.set(2);
    let moved = moves(&dir, "probe-2");
    NO_LINKS.set(0);
    assert!(moved.is_err_and(|e| e.contains("neither a hard link nor a rename")));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
