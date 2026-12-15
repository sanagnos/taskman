use super::*;
use crate::clone::make::tests::{git, setup};

/// A while to do each in.
fn soon() -> Instant {
    by(Duration::from_secs(20))
}

/// What a ref holds, as read: each name read on its own.
fn one(host: &Host, repo: &Path, name: &str) -> Result<Option<String>, Unread> {
    read(host, repo, &[name], soon()).map(|mut v| v.remove(0))
}

/// Each ref is read as it is: a plain one by what it names, one that isn't there as None, and
/// neither by another under it as a folder. A symbolic one, listed or whose branch is gone, is
/// said to be symbolic; one that's broken, or a repository git can't read, is an error, never
/// one that isn't there.
#[test]
fn a_ref_is_read_as_it_is_and_never_taken_for_another() {
    let (host, repo, _) = setup("read");
    let main = git(&host, &repo, &["rev-parse", "main"]);
    git(&host, &repo, &["update-ref", "refs/heads/b/under", &main]);
    let found = read(&host, &repo, &["refs/heads/main", "refs/heads/b", "refs/heads/c"], soon());
    assert_eq!(found, Ok(vec![Some(main.clone()), None, None]));
    git(&host, &repo, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    git(&host, &repo, &["symbolic-ref", "refs/heads/dangling", "refs/heads/gone"]);
    for (name, to) in [("refs/heads/alias", "refs/heads/main"), ("refs/heads/dangling", "gone")] {
        let Err(Unread::Symbolic(why)) = one(&host, &repo, name) else { panic!("{name}") };
        assert!(why.contains(name) && why.contains(to), "{why}");
    }
    std::fs::write(repo.join(".git/refs/heads/broken"), "garbage\n").unwrap();
    for name in ["refs/heads/broken", "refs/heads/main"] {
        // Read with a broken ref among them, it isn't taken as absent, nor are the others read.
        let found = read(&host, &repo, &["refs/heads/broken", name], soon());
        assert!(matches!(found, Err(Unread::Failed(_))), "{found:?}");
    }
    std::fs::remove_file(repo.join(".git/refs/heads/broken")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "garbage\n").unwrap();
    assert!(matches!(one(&host, &repo, "refs/heads/main"), Err(Unread::Failed(_))));
}

/// A transaction applies all of its changes or none: each at the value it names, made only
/// where nothing is, and never through a symbolic ref, which refuses it whole and is left as it
/// is, as is the branch it names.
#[test]
fn a_change_applies_whole_at_the_values_named_or_not_at_all() {
    let (host, repo, _) = setup("change");
    let first = git(&host, &repo, &["rev-parse", "main"]);
    git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
    let second = git(&host, &repo, &["rev-parse", "main"]);
    let (a, b) = ("refs/taskman/x/a", "refs/taskman/x/b");
    change(&host, &repo, &[Op::Create { name: a, new: &first }], soon()).unwrap();
    // One stale value: nothing changes.
    let stale =
        [Op::Create { name: b, new: &first }, Op::Update { name: a, new: &second, old: &second }];
    assert!(change(&host, &repo, &stale, soon()).is_err());
    assert_eq!(read(&host, &repo, &[a, b], soon()), Ok(vec![Some(first.clone()), None]));
    // Made where something is: refused.
    let over = [Op::Create { name: a, new: &second }];
    assert!(change(&host, &repo, &over, soon()).is_err());
    let moved = [Op::Update { name: a, new: &second, old: &first }];
    change(&host, &repo, &moved, soon()).unwrap();
    assert_eq!(one(&host, &repo, a), Ok(Some(second.clone())));
    let gone = [Op::Delete { name: a, old: &first }];
    assert!(change(&host, &repo, &gone, soon()).is_err());
    change(&host, &repo, &[Op::Delete { name: a, old: &second }], soon()).unwrap();
    assert_eq!(one(&host, &repo, a), Ok(None));
    // A symbolic ref, at the very value the change names: refused, it and main as they were.
    git(&host, &repo, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    for op in [
        Op::Update { name: "refs/heads/alias", new: &first, old: &second },
        Op::Delete { name: "refs/heads/alias", old: &second },
        Op::Create { name: "refs/heads/alias", new: &first },
    ] {
        let why = change(&host, &repo, &[op, Op::Create { name: b, new: &first }], soon());
        assert!(why.unwrap_err().contains("is a symbolic ref, to refs/heads/main"), "{op:?}");
        assert_eq!(git(&host, &repo, &["symbolic-ref", "refs/heads/alias"]), "refs/heads/main");
        assert_eq!(git(&host, &repo, &["rev-parse", "main"]), second);
        assert_eq!(one(&host, &repo, b), Ok(None));
    }
}
