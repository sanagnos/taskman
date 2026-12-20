use super::*;
use crate::clone::fetch::tests::{DIE_AT, commit_in, counter, ready, rev};
use crate::clone::fetch::{FETCH_LIMIT, Step};
use crate::clone::make::tests::git;

/// Saves `records` as the state's own, as the TUI does, for the import to read again.
fn save(host: &Host, records: &[Record]) {
    let text = serde_json::json!({ "clones": records });
    std::fs::write(host.state.join("tickets.json"), text.to_string()).unwrap();
}

/// A commit in `r`'s clone that brings some bytes.
fn work(host: &Host, r: &Record) -> String {
    use std::io::Read;
    let mut noise = vec![0u8; 64 << 10];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut noise).unwrap();
    std::fs::write(r.path.join("noise"), noise).unwrap();
    git(host, &r.path, &["add", "noise"]);
    commit_in(host, &r.path, "noise")
}

/// `outcome` of a refresh's import, of a clone on its branch, as it's published.
fn of(outcome: &Result<Fetched, String>) -> Outcome {
    settled(outcome, "eng-52", Some(On::Branch("eng-52".into())), Why::Asked)
}

fn outcome(ran: Ran) -> Published {
    match ran {
        Ran::Published(p) => p,
        other => panic!("not published: {other:?}"),
    }
}

/// The generation wanted is read as saved, 0 before any, and unknown when it can't be read.
#[test]
fn the_generation_wanted_is_kept() {
    let state = crate::store::scratch::dir().join("wanted");
    let id = "0123456789abcdef";
    assert_eq!(wanted(&state, id), Some(0));
    want(&state, id, 7).unwrap();
    assert_eq!(wanted(&state, id), Some(7));
    std::fs::write(wanted_path(&state, id), "damaged").unwrap();
    assert_eq!(wanted(&state, id), None);
    std::fs::remove_file(wanted_path(&state, id)).unwrap();
    std::fs::create_dir(wanted_path(&state, id)).unwrap();
    assert_eq!(wanted(&state, id), None);
}

/// An outcome is published only for a generation above the one there; the file is otherwise
/// left as it was. A newer format's isn't read.
#[test]
fn only_a_newer_generation_is_published() {
    let state = crate::store::scratch::dir().join("results");
    let id = "0123456789abcdef";
    let fetched = |c: &str| of(&Ok(Fetched { commit: c.repeat(40), kept: None, dropped: None }));
    assert!(publish(&state, id, 2, fetched("b")).unwrap().is_some());
    let two = std::fs::read(result_path(&state, id)).unwrap();
    assert_eq!(publish(&state, id, 1, fetched("a")), Ok(None));
    assert_eq!(std::fs::read(result_path(&state, id)).unwrap(), two);
    // The same generation again: what it came to before, made to last, the file as it was.
    let again = publish(&state, id, 2, fetched("a")).unwrap().unwrap();
    assert_eq!((again.g, again.commit), (2, Some("b".repeat(40))));
    assert_eq!(std::fs::read(result_path(&state, id)).unwrap(), two);
    crate::store::FAIL_DIR_SYNC.set(Some(".result"));
    let e = publish(&state, id, 2, fetched("a")).unwrap_err();
    assert!(e.contains("couldn't publish") && e.contains("injected"), "{e}");
    assert!(publish(&state, id, 3, of(&Err("timed out".into()))).unwrap().is_some());
    let p = published(&state, id).unwrap();
    assert_eq!((p.g, p.state, p.why.as_str(), p.commit), (3, State::None, "timed out", None));
    let kept =
        of(&Ok(Fetched { commit: "c".repeat(40), kept: Some("it moved".into()), dropped: None }));
    // The branch followed, off commits it had: said, as fetched.
    let dropped = of(&Ok(Fetched {
        commit: "c".repeat(40),
        kept: None,
        dropped: Some("they're at before".into()),
    }));
    assert_eq!((dropped.state, &*dropped.why), (State::Fetched, "they're at before"));
    assert!(dropped.dropped && !kept.dropped);
    assert!(publish(&state, id, 4, kept).unwrap().is_some());
    assert_eq!(published(&state, id).unwrap().state, State::Kept);
    std::fs::write(result_path(&state, id), r#"{"v":2,"g":9,"at":0,"state":"fetched"}"#).unwrap();
    assert_eq!(published(&state, id), None);
}

/// An import whose process is gone was cut short, and so was one whose id another process took
/// since: it's told by the process's start, never by its id alone.
#[test]
fn an_import_is_cut_short_when_its_process_is_gone_or_another() {
    let me = std::process::id();
    let started = process_start(me).unwrap();
    let at = |pid, started| Importing { v: VERSION, g: 1, pid, started };
    assert!(!interrupted(&at(me, started)));
    assert!(interrupted(&at(me, started + 1)), "its id, another process's");
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let gone = child.id();
    child.wait().unwrap();
    assert!(interrupted(&at(gone, 0)));
}

/// The process's start is read past a name with brackets and spaces in it.
#[test]
fn a_process_start_is_read_after_its_name() {
    let rest: Vec<String> = (3..=21).map(|n| n.to_string()).collect();
    let line = format!("42 (a) (b c) {} 98765 23 24\n", rest.join(" "));
    assert_eq!(start_in(&line), Some(98765));
    assert_eq!(start_in("42 (cut short) S 1"), None);
    assert_eq!(process_start(u32::MAX), None);
}

/// An import publishes for its own generation, and an older one finishing after a newer one
/// doesn't replace it; a record changed meanwhile, or not Ready, isn't imported.
#[test]
fn an_import_publishes_for_its_generation_only() {
    let Some((host, repo, r, _)) = ready("import-g") else { return };
    save(&host, std::slice::from_ref(&r));
    let commit = work(&host, &r);
    let two = outcome(run(&host, &r, 2, Why::Asked, FETCH_LIMIT));
    assert_eq!((two.g, two.state, two.commit.as_deref()), (2, State::Fetched, Some(&*commit)));
    assert_eq!(rev(&host, &repo, &r.reference("import")), Some(commit.clone()));
    // The older one, slow, after.
    let Ran::Unpublished(Ok(_), None) = run(&host, &r, 1, Why::Asked, FETCH_LIMIT) else {
        panic!("published an older generation")
    };
    assert_eq!(published(&host.state, &r.id).unwrap().g, 2);
    assert!(!importing_path(&host.state, &r.id).exists());
    // The record made again meanwhile: nothing is done or published, and the marker an import
    // of it cut short left goes.
    let mut other = r.clone();
    other.token = "0000000000000000".into();
    save(&host, std::slice::from_ref(&other));
    let marker = Importing { v: VERSION, g: 3, pid: u32::MAX, started: 1 };
    std::fs::write(importing_path(&host.state, &r.id), serde_json::to_vec(&marker).unwrap())
        .unwrap();
    let Ran::NotRun(why) = run(&host, &r, 3, Why::Asked, FETCH_LIMIT) else { panic!() };
    assert!(why.contains("changed meanwhile"), "{why}");
    assert!(!importing_path(&host.state, &r.id).exists());
    assert_eq!(published(&host.state, &r.id).unwrap().g, 2);
    // Closing: a refresh's import publishes none, with why.
    let closing = Record { stage: Stage::Closing, ..r.clone() };
    save(&host, std::slice::from_ref(&closing));
    let p = outcome(run(&host, &r, 4, Why::Asked, FETCH_LIMIT));
    assert_eq!(p.state, State::None);
    assert!(p.why.contains("isn't ready now"), "{}", p.why);
}

/// The record's lock that can't be taken for any reason but another's holding it is said at once,
/// and nothing is published.
#[test]
fn a_lock_that_fails_is_said_at_once() {
    use std::os::unix::fs::PermissionsExt;
    let Some((host, _, r, _)) = ready("import-lock") else { return };
    save(&host, std::slice::from_ref(&r));
    let clones = host.state.join("clones");
    let lock = clones.join(format!("{}.lock", r.id));
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir_all(&clones).unwrap();
    std::fs::set_permissions(&clones, std::fs::Permissions::from_mode(0o500)).unwrap();
    let began = Instant::now();
    let ran = run(&host, &r, 1, Why::Asked, Duration::from_secs(30));
    std::fs::set_permissions(&clones, std::fs::Permissions::from_mode(0o700)).unwrap();
    let Ran::NotRun(why) = ran else { panic!("{ran:?}") };
    assert!(why.contains("couldn't lock"), "{why}");
    assert!(began.elapsed() < Duration::from_secs(5), "waited {:?}", began.elapsed());
    assert_eq!(published(&host.state, &r.id), None);
}

/// The crash test of an import: an import stopped at each durable write, as a kill would, then run
/// again for the same generation, publishes it once, with the commit at `import`, and the counter
/// matching the bytes in the repository.
#[test]
fn an_import_stopped_anywhere_is_done_once_after() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let stops = [
        Step::Reserved,
        Step::Partly,
        Step::Moved,
        Step::Counted,
        Step::Unreserved,
        Step::Imported,
        Step::Followed,
        Step::Published,
    ];
    for (i, stop) in stops.into_iter().enumerate() {
        let Some((host, repo, r, _)) = ready(&format!("import-stop-{i}")) else { return };
        save(&host, std::slice::from_ref(&r));
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let (before, counted) = (fetch::size(&objects).unwrap().0, counter(&host, &r));
        let commit = work(&host, &r);
        // Each case's record has the same id, and so the same published outcome.
        let g = 1 + i as u64;
        DIE_AT.set(Some(stop));
        let ended = catch_unwind(AssertUnwindSafe(|| run(&host, &r, g, Why::Asked, FETCH_LIMIT)));
        assert!(ended.is_err() && DIE_AT.get().is_none(), "{stop:?}: not stopped");
        // Stopped, the marker is left: the process it names is this one, still running.
        let marker = importing(&host.state, &r.id).unwrap();
        assert_eq!((marker.g, interrupted(&marker)), (g, false), "{stop:?}");
        let again = run(&host, &r, g, Why::Asked, FETCH_LIMIT);
        // Stopped after it published, it's made to last, and said as what this generation came to.
        assert_eq!(outcome(again).g, g, "{stop:?}");
        let p = published(&host.state, &r.id).unwrap();
        assert_eq!((p.g, p.state, p.commit.as_deref()), (g, State::Fetched, Some(&*commit)));
        assert_eq!(rev(&host, &repo, &r.reference("import")), Some(commit.clone()), "{stop:?}");
        assert!(!importing_path(&host.state, &r.id).exists(), "{stop:?}");
        let brought = fetch::size(&objects).unwrap().0 - before;
        assert_eq!(counter(&host, &r) - counted, brought, "{stop:?}");
    }
}

/// A record found changed before the import ref is set leaves the repository's refs as they
/// were; found changed after, its commits are at the import ref and the branch isn't moved.
#[test]
fn a_record_changed_mid_fetch_stops_it_before_the_next_ref() {
    let Some((host, repo, r, _)) = ready("import-still") else { return };
    let branch = format!("refs/heads/{}", r.branch);
    let (import, was) = (r.reference("import"), rev(&host, &repo, &branch));
    let commit = work(&host, &r);
    let until = Instant::now() + FETCH_LIMIT;
    let gone = || Err::<(), _>(format!("{GONE} changed meanwhile"));
    let said = fetch::bring(&host, &r, Why::Asked, until, &gone).unwrap_err();
    assert!(said.contains("changed meanwhile"), "{said}");
    assert_eq!((rev(&host, &repo, &import), rev(&host, &repo, &branch)), (None, was.clone()));
    let asked = std::cell::Cell::new(0);
    let second = || {
        asked.set(asked.get() + 1);
        if asked.get() > 1 { gone() } else { Ok(()) }
    };
    let until = Instant::now() + FETCH_LIMIT;
    let said = fetch::bring(&host, &r, Why::Asked, until, &second).unwrap_err();
    assert!(said.contains("its commits are at"), "{said}");
    assert_eq!((rev(&host, &repo, &import), rev(&host, &repo, &branch)), (Some(commit), was));
}

/// What an import came to, or the generation wanted, written but whose folder couldn't be synced
/// is said as not saved, never as done; one whose marker may not last fetches nothing.
#[test]
fn a_record_that_may_not_last_is_not_saved() {
    use crate::store::FAIL_DIR_SYNC;
    let state = crate::store::scratch::dir().join("unsynced");
    let id = "0123456789abcdef";
    FAIL_DIR_SYNC.set(Some(".wanted"));
    let e = want(&state, id, 1).unwrap_err();
    assert!(e.contains("couldn't be synced"), "{e}");
    let Some((host, repo, r, _)) = ready("import-unsynced") else { return };
    save(&host, std::slice::from_ref(&r));
    work(&host, &r);
    FAIL_DIR_SYNC.set(Some(".importing"));
    let p = outcome(run(&host, &r, 1, Why::Asked, FETCH_LIMIT));
    assert_eq!((p.g, p.state), (1, State::None));
    assert!(p.why.contains("couldn't be synced"), "{}", p.why);
    assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    assert!(!importing_path(&host.state, &r.id).exists());
    FAIL_DIR_SYNC.set(Some(".result"));
    let Ran::Unpublished(Ok(_), Some(why)) = run(&host, &r, 2, Why::Asked, FETCH_LIMIT) else {
        panic!("published")
    };
    assert!(why.contains("couldn't be synced"), "{why}");
    assert!(FAIL_DIR_SYNC.with_borrow(|f| f.is_none()));
    // Its file is in place, so the same generation run again makes it last, and is published.
    let p = outcome(run(&host, &r, 2, Why::Asked, FETCH_LIMIT));
    assert_eq!((p.g, p.state), (2, State::Fetched));
}

/// An import that runs out of time publishes nothing brought, with why; the next generation
/// imports again.
#[test]
fn an_import_out_of_time_says_so_and_the_next_imports() {
    let Some((host, repo, r, _)) = ready("import-timeout") else { return };
    save(&host, std::slice::from_ref(&r));
    let commit = work(&host, &r);
    let p = outcome(run(&host, &r, 1, Why::Asked, Duration::ZERO));
    assert_eq!((p.g, p.state, p.commit), (1, State::None, None));
    assert!(!p.why.is_empty());
    assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    let p = outcome(run(&host, &r, 2, Why::Asked, FETCH_LIMIT));
    assert_eq!((p.g, p.state, p.commit.as_deref()), (2, State::Fetched, Some(&*commit)));
}

/// An outcome that can't be written is said, and what was published stays as it was: the
/// generation stays wanted.
#[test]
fn an_outcome_that_cant_be_published_is_said() {
    let Some((host, _, r, _)) = ready("import-unwritable") else { return };
    save(&host, std::slice::from_ref(&r));
    work(&host, &r);
    // A folder where the file goes: written over by no rename.
    let result = result_path(&host.state, &r.id);
    std::fs::create_dir_all(result.join("in-the-way")).unwrap();
    let Ran::Unpublished(Ok(_), Some(why)) = run(&host, &r, 1, Why::Asked, FETCH_LIMIT) else {
        panic!("published")
    };
    assert!(why.contains("couldn't publish"), "{why}");
    assert!(result.join("in-the-way").is_dir() && published(&host.state, &r.id).is_none());
    assert!(!importing_path(&host.state, &r.id).exists());
}

/// Only the ticket's branch is fetched, so an import says when the clone's HEAD is elsewhere: on
/// another branch, or detached. A branch that's gone stays a failure for a turn's or a refresh's
/// import, which the session can mend, and ends the close as kept, with why; any other failure
/// of the close's is still tried again.
#[test]
fn an_import_says_where_the_session_left_its_branch() {
    let branch = "eng-52";
    let fetched = Ok(Fetched { commit: "a".repeat(40), kept: None, dropped: None });
    let other = || Some(On::Branch("feature/x".into()));
    let o = settled(&fetched, branch, Some(On::Branch(branch.into())), Why::Turn);
    assert_eq!((o.state, o.why.as_str(), o.commit.is_some()), (State::Fetched, "", true));
    // Not known, it says nothing.
    assert_eq!(settled(&fetched, branch, None, Why::Turn).why, "");
    let o = settled(&fetched, branch, other(), Why::Turn);
    assert_eq!((o.state, o.on.clone()), (State::Fetched, other()));
    assert_eq!(
        o.why,
        "its clone is on feature/x, not eng-52: what's committed there isn't fetched"
    );
    let o = settled(&fetched, branch, Some(On::Detached), Why::Closing);
    assert_eq!(o.state, State::Fetched);
    assert!(o.why.starts_with("its clone's HEAD is detached, not on eng-52"), "{}", o.why);
    // Kept already: both are said.
    let kept =
        Ok(Fetched { commit: "a".repeat(40), kept: Some("eng-52 moved".into()), dropped: None });
    let o = settled(&kept, branch, other(), Why::Turn);
    assert_eq!(o.state, State::Kept);
    assert!(o.why.starts_with("eng-52 moved; its clone is on feature/x"), "{}", o.why);
    // The branch gone.
    let gone = Err(format!("{}{branch}", fetch::NO_BRANCH));
    for why in [Why::Turn, Why::Asked] {
        let o = settled(&gone, branch, other(), why);
        assert_eq!((o.state, o.commit), (State::None, None));
        assert_eq!(o.why, "its clone has no branch eng-52 any more: it's on feature/x");
    }
    let o = settled(&gone, branch, Some(On::Detached), Why::Closing);
    assert_eq!((o.state, o.commit), (State::Kept, None));
    assert_eq!(
        o.why,
        "its clone has no branch eng-52 any more: its HEAD is detached, so nothing more was \
         fetched; what the session committed stays in the clone"
    );
    let o = settled(&gone, branch, None, Why::Closing);
    assert!(o.why.starts_with("its clone has no branch eng-52 any more, so"), "{}", o.why);
    let o = settled(&Err("git fetch failed: x".into()), branch, other(), Why::Closing);
    assert_eq!(o.state, State::None);
    assert!(o.why.starts_with("git fetch failed: x; its clone is on feature/x"), "{}", o.why);
}

/// With a real clone: a session that switched to another branch, or detached its HEAD, and
/// committed there has its ticket's branch fetched, said to be left, with where it is; one that
/// renamed its branch has nothing fetched, and its close ends kept.
#[test]
fn an_import_reads_where_the_clones_head_is() {
    use crate::clone::make::tests::git;
    let Some((host, repo, r, work_at)) = ready("import-head") else { return };
    save(&host, std::slice::from_ref(&r));
    let p = outcome(run(&host, &r, 1, Why::Asked, FETCH_LIMIT));
    assert_eq!(
        (p.state, p.why.as_str(), p.on),
        (State::Fetched, "", Some(On::Branch(r.branch.clone())))
    );
    git(&host, &r.path, &["switch", "-q", "-c", "feature/x"]);
    let elsewhere = commit_in(&host, &r.path, "on another branch");
    let p = outcome(run(&host, &r, 2, Why::Asked, FETCH_LIMIT));
    assert_eq!((p.state, p.on), (State::Fetched, Some(On::Branch("feature/x".into()))));
    assert!(p.why.contains("its clone is on feature/x, not"), "{}", p.why);
    assert_eq!(rev(&host, &repo, &r.reference("import")), Some(work_at.clone()));
    assert_ne!(rev(&host, &repo, &r.reference("import")), Some(elsewhere));
    git(&host, &r.path, &["switch", "-q", "--detach"]);
    let p = outcome(run(&host, &r, 3, Why::Turn, FETCH_LIMIT));
    assert_eq!((p.state, p.on), (State::Fetched, Some(On::Detached)));
    assert!(p.why.contains("HEAD is detached"), "{}", p.why);
    // A name past what's read stops the read: where HEAD is can't be told.
    let long = "x/".repeat(200) + "x";
    git(&host, &r.path, &["switch", "-q", "-c", &long]);
    let p = outcome(run(&host, &r, 4, Why::Turn, FETCH_LIMIT));
    assert_eq!((p.state, p.on, p.why.as_str()), (State::Fetched, None, ""));
    // Renamed away: a turn's import fetches nothing; the close's ends.
    git(&host, &r.path, &["switch", "-q", &r.branch]);
    git(&host, &r.path, &["branch", "-m", "renamed"]);
    let p = outcome(run(&host, &r, 5, Why::Turn, FETCH_LIMIT));
    assert_eq!((p.state, p.on), (State::None, Some(On::Branch("renamed".into()))));
    assert!(p.why.contains("no branch") && p.why.contains("it's on renamed"), "{}", p.why);
    let closing = Record { stage: Stage::Closing, ..r.clone() };
    save(&host, std::slice::from_ref(&closing));
    let p = outcome(run(&host, &closing, 6, Why::Closing, FETCH_LIMIT));
    assert_eq!((p.state, p.commit), (State::Kept, None));
    assert!(p.why.contains("stays in the clone"), "{}", p.why);
}
