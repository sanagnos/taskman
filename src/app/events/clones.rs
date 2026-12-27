//! Sandboxed tickets' clones (`app/clones.rs`): made for a ticket, what closing it does to its
//! record in each stage, what's done with each record at start, and what's refused meanwhile.

use super::*;
use crate::app::Fetch;
use crate::app::clones::{Change, Reply};
use crate::clone::{Found, Record, Seen, Stage};
use crate::session::End;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Adds project web, a sandboxed git repository of this test's at `name` with no tracker (so a
/// ticket's branch is its key), outside the state folder, where no clone may go. Returns the
/// project and the repository.
fn web(app: &mut App, name: &str) -> (usize, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    // No one else may change a folder on the way to a clone (`clone::safe_path`), whatever the
    // umask the scratch folder was made with.
    let scratch = store::scratch::dir();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A folder above it that others can write (a TMPDIR made group-writable) refuses every clone,
    // as it should: said here, rather than as a wait for a clone that's never made.
    if let Err(why) = crate::clone::safe_path(&scratch) {
        panic!(
            "clones can't be made under this test's scratch folder, so set TMPDIR to one only you can write: {why}"
        );
    }
    let repo = scratch.join("src").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::set_permissions(scratch.join("src"), std::fs::Permissions::from_mode(0o700)).unwrap();
    sh(&repo, "git init -q -b main && git commit -q --allow-empty -m init && git tag good");
    let web = serde_json::json!({ "name": "web", "repo": repo, "sandboxed": true });
    app.projects.push(serde_json::from_value(web).unwrap());
    (app.projects.len() - 1, repo)
}

/// Whether this machine can't make clones, which needs taskman's jail: the test is skipped, saying
/// why, and fails on CI instead (`jail::require`).
fn no_jail() -> bool {
    crate::jail::require().is_none()
}

/// Adds ticket ENG-5 to project `p`, its clone being made. Returns the ticket.
fn add(app: &mut App, p: usize) -> usize {
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    assert!(app.tickets[app.sel].creating, "no clone is being made");
    app.sel
}

/// Puts a commit git's check of each object refuses on main: a clone's fetch fails. `git tag good`
/// in `web` names the commit before it.
fn refused_commit(repo: &Path) {
    sh(
        repo,
        "c=$(printf 'tree %s\\nauthor t <t@e> 1 +99999999\\ncommitter t <t@e> 1 +0000\\n\\nx\\n' \
         $(git rev-parse 'main^{tree}') | git hash-object -t commit --literally -w --stdin) && \
         git update-ref refs/heads/main $c",
    );
}

/// The next message the App's threads send, not yet applied.
fn next(app: &mut App) -> Msg {
    app.rx.recv_timeout(Duration::from_secs(30)).expect("no message from the App's threads")
}

/// Applies `msg`, as the event loop does.
fn apply(app: &mut App, msg: Msg) {
    app.tx.send(msg).unwrap();
    app.drain_messages();
}

/// Applies the App's messages until a clone's worker asks for a change to be saved, and returns
/// that request unanswered: the worker waits for it.
fn held_save(app: &mut App) -> Msg {
    loop {
        match next(app) {
            m @ Msg::Clone(Reply::Save { .. }) => return m,
            m => {
                apply(app, m);
                // Refused before anything was saved: said now, not after a wait for nothing.
                if !app.tickets.iter().any(|tv| tv.creating) {
                    let why: Vec<String> = (app.tickets.iter())
                        .filter_map(|tv| tv.t.pending_worktree.as_ref()?.error.clone())
                        .collect();
                    panic!("no clone is being made any more: {why:?}");
                }
            }
        }
    }
}

/// Waits for ticket `i`'s clone to be made, or to fail. Returns its record.
fn made(app: &mut App, i: usize) -> Record {
    settle_until(app, |app| !app.tickets[i].creating);
    let pending = app.tickets[i].t.pending_worktree.as_ref().and_then(|w| w.error.clone());
    let id = app.tickets[i].t.clone_id.clone().unwrap_or_else(|| panic!("no clone: {pending:?}"));
    record(app, &id).expect("no record").clone()
}

fn record<'a>(app: &'a App, id: &str) -> Option<&'a Record> {
    app.clones.iter().find(|r| r.id == id)
}

/// The refs in `repo`, one a line.
fn refs(repo: &Path) -> String {
    let o = crate::clone::tests::isolated_git()
        .arg("-C")
        .arg(repo)
        .args(["for-each-ref", "--format=%(refname)"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).into()
}

/// Whether anything of record `r`'s is left in `repo`: its branch or its own refs.
fn leaves_refs(repo: &Path, r: &Record) -> bool {
    let refs = refs(repo);
    refs.contains(&format!("refs/heads/{}\n", r.branch)) || refs.contains(&r.id)
}

/// A ticket of a sandboxed project's, its clone made, the repository at `name`: the App, the
/// ticket, the repository and the record, Ready.
fn ready(name: &str) -> (App, usize, PathBuf, Record) {
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, name);
    let i = add(&mut app, p);
    let r = made(&mut app, i);
    assert_eq!(r.stage, Stage::Ready);
    (app, i, repo, r)
}

/// Looks at each record as a start does (`recover_clones`), and waits until what's done with each
/// is done, or it's left alone this run: a bounded wait, as a look started again at each answer
/// would never end.
fn recover(app: &mut App) {
    app.recover_clones();
    for _ in 0..50 {
        if app.recovering.values().all(Option::is_some) {
            return;
        }
        settle(app);
    }
    panic!("looked at again at each answer");
}

/// Sets record `id`'s stage, as an earlier run left it.
fn stage(app: &mut App, id: &str, stage: Stage) {
    app.clones.iter_mut().find(|r| r.id == id).unwrap().stage = stage;
}

/// A ticket of a sandboxed project's is made a clone of its own: its record is saved as Cloning,
/// with where it starts and the ticket pointing at it, before anything is made; the folder's
/// identity is saved before the repository is made in it; then it's Ready, and the ticket works
/// there, on its branch. The state is written in format 3.
#[test]
fn a_sandboxed_ticket_works_in_a_clone_of_its_own() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    let s = saved();
    let r = s.clones.first().expect("no record saved");
    assert_eq!((r.stage, r.identity.is_some()), (Stage::Cloning, false));
    assert!(r.start.is_some());
    assert_eq!(s.tickets[i].clone_id.as_ref(), Some(&r.id));
    assert!(r.path.is_dir() && leaves_refs(&repo, r), "the branch and folder come first");
    apply(&mut app, save);
    assert!(saved().clones[0].identity.is_some(), "the identity isn't saved");
    let r = made(&mut app, i);
    assert_eq!(r.stage, Stage::Ready);
    let t = &app.tickets[i].t;
    assert_eq!((&t.cwd, t.branch.as_ref()), (&r.path, Some(&r.branch)));
    assert!(t.pending_worktree.is_none());
    assert!(r.path.join(".git/config").is_file());
    assert_eq!(saved().clones[0].stage, Stage::Ready);
    let file = std::fs::read_to_string(store::state_dir().join("tickets.json")).unwrap();
    let file: serde_json::Value = serde_json::from_str(&file).unwrap();
    assert_eq!(file["format"], 3);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("ENG-5 works in its sandboxed clone"), "{said}");
}

/// Each ticket is sandboxed as it was chosen, whatever its project's default: one chosen
/// sandboxed in a project whose default is off gets a clone, and one chosen normal in a project
/// whose default is on gets a worktree, which it starts in unsandboxed.
#[test]
fn each_ticket_is_sandboxed_as_it_was_chosen() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    app.projects[p].sandboxed = false;
    let added = app.add_ticket_as(p, "ENG-5".into(), store::Cli::Claude, true, None, true, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    let i = app.sel;
    assert!(app.tickets[i].creating && app.sandboxed(&app.tickets[i].t), "no clone being made");
    let save = held_save(&mut app);
    apply(&mut app, save);
    let r = made(&mut app, i);
    assert_eq!((r.stage, &app.tickets[i].t.cwd), (Stage::Ready, &r.path));
    assert!(saved().tickets[i].sandboxed);
    // The default on, a ticket chosen normal: a worktree, no record.
    app.projects[p].sandboxed = true;
    let added = app.add_ticket_as(p, "ENG-6".into(), store::Cli::Claude, true, None, true, false);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    let j = app.sel;
    assert!(!app.sandboxed(&app.tickets[j].t));
    settle_until(&mut app, |app| !app.tickets[j].creating);
    let t = &app.tickets[j].t;
    assert!(t.clone_id.is_none() && t.cwd != repo && t.cwd.is_dir(), "{:?}", t.cwd);
    assert!(crate::clone::owner_of(&t.cwd, &app.guards()).unwrap().is_none());
    assert_eq!(app.clones.len(), 1);
    assert!(!saved().tickets[j].sandboxed);
}

/// A folder-only project open beside it (an agent's notes, no git in it, though it has a `refs/`
/// folder) doesn't keep a clone from being made elsewhere: only its own folder is kept apart.
#[test]
fn a_clone_is_made_with_a_folder_only_project_open() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let notes = store::scratch::dir().join("notes");
    std::fs::create_dir_all(notes.join("drafts")).unwrap();
    std::fs::create_dir_all(notes.join("refs")).unwrap();
    let plain = serde_json::json!({ "name": "notes", "repo": notes });
    app.projects.push(serde_json::from_value(plain).unwrap());
    let (p, _) = web(&mut app, "web");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    apply(&mut app, save);
    let r = made(&mut app, i);
    assert_eq!(r.stage, Stage::Ready);
    assert!(!r.path.starts_with(&notes));
}

/// A sandboxed project's ticket always gets a clone of its own: asked for no worktree, in the
/// form or the inbox, it's refused, and a worktree git lists for its key isn't taken.
#[test]
fn a_sandboxed_ticket_always_gets_a_clone() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    let wt = repo.with_file_name("worktrees").join("eng-5");
    sh(&repo, &format!("git worktree add -q -b eng-5 {}", wt.display()));
    assert!(
        crate::github::find_worktree(&repo, "ENG-5", &[]).is_some(),
        "git lists none for ENG-5"
    );
    let refused = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, false, None, true);
    let Err(why) = refused else { panic!("added without a clone") };
    assert!(
        why.contains("ENG-5 would be sandboxed, and a sandboxed ticket works in a clone"),
        "{why}"
    );
    assert!(app.tickets.is_empty());
    let i = add(&mut app, p);
    let t = &app.tickets[i].t;
    assert!(t.cwd != wt && t.branch.is_none(), "took the worktree: {:?}", t.cwd);
    let r = made(&mut app, i);
    assert_eq!(app.tickets[i].t.cwd, r.path);
}

/// A worktree git lists for a key, at a folder that's a sandboxed ticket's clone (a registration
/// gone stale, its folder since taken), isn't adopted by another project's ordinary ticket.
#[test]
fn a_clones_folder_is_never_adopted_as_a_worktree() {
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    app.projects[p].sandboxed = false;
    let wt = repo.with_file_name("web-ENG-5");
    sh(&repo, &format!("git worktree add -q -b eng-5 {}", wt.display()));
    assert!(
        crate::github::find_worktree(&repo, "ENG-5", &[]).is_some(),
        "git lists none for ENG-5"
    );
    let mut r = crate::clone::tests::record(Stage::Ready);
    (r.path, r.real) = (wt.clone(), std::fs::canonicalize(&wt).unwrap());
    app.clones.push(r);
    let refused = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    let Err(why) = refused else { panic!("adopted a clone's folder") };
    assert!(why.contains("is ENG-52's sandboxed clone") && why.contains("git worktree prune"));
    assert!(app.tickets.is_empty());
}

/// With no clones anywhere, Add adopts a worktree git lists as it always has, even one whose
/// folder can't be resolved (its parent replaced by a file); with any clone, where it leads can't
/// be told, so it's refused.
#[test]
fn a_stale_worktree_is_adopted_as_ever_with_no_clones() {
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    app.projects[p].sandboxed = false;
    let wts = repo.with_file_name("wts");
    let wt = wts.join("web-ENG-5");
    sh(&repo, &format!("git worktree add -q -b eng-5 {}", wt.display()));
    std::fs::remove_dir_all(&wts).unwrap();
    std::fs::write(&wts, "").unwrap();
    app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, false).unwrap();
    assert_eq!(app.tickets[index(&app, "ENG-5")].t.cwd, wt);
    let i = index(&app, "ENG-5");
    app.tickets.remove(i);
    app.clones.push(crate::clone::tests::record(Stage::Ready));
    let refused = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, false);
    let Err(why) = refused else { panic!("adopted a folder that may be a clone's") };
    assert!(why.contains("couldn't tell whether"), "{why}");
}

/// An ordinary session never starts in a sandboxed ticket's clone, or a folder in it, whatever
/// led its folder there: its pane says why.
#[test]
fn an_ordinary_session_never_starts_in_a_clone() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let clone = store::scratch::dir().join("clones/ENG-52");
    std::fs::create_dir_all(clone.join("src")).unwrap();
    let mut r = crate::clone::tests::record(Stage::Ready);
    (r.path, r.real) = (clone.clone(), std::fs::canonicalize(&clone).unwrap());
    app.clones.push(r);
    // A link that leads into it, as a saved folder can come to.
    let link = store::scratch::dir().join("elsewhere");
    std::os::unix::fs::symlink(clone.join("src"), &link).unwrap();
    let i = index(&app, "ENG-70");
    for cwd in [clone.clone(), clone.join("src"), link] {
        app.tickets[i].t.cwd = cwd;
        app.tickets[i].end = None;
        app.tickets[i].status.state = AgentState::NotStarted;
        app.select(i);
        app.ensure_selected_session();
        let tv = &app.tickets[i];
        assert!(tv.session.is_none() && tv.hold.is_none(), "started in a clone");
        let Some(End::StartFailed(why)) = &tv.end else { panic!("{:?}", tv.end) };
        assert!(why.contains("is ENG-52's sandboxed clone"), "{why}");
        assert_eq!(app.version_asks, 0, "ran the CLI there for its version");
    }
}

/// A sandboxed ticket whose clone's folder is gone is a clone's still: Enter doesn't make a
/// worktree there, and the ticket says why.
#[test]
fn a_clone_ticket_whose_folder_is_gone_is_never_made_a_worktree() {
    if no_jail() {
        return;
    }
    let (mut app, i, repo, r) = ready("gone");
    mode(&r.path, 0o700);
    std::fs::remove_dir_all(&r.path).unwrap();
    app.remake_worktree(i);
    assert!(!r.path.exists(), "made again as something");
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&listed.stdout).matches("worktree ").count(), 1);
    let why = app.tickets[i].t.pending_worktree.as_ref().and_then(|w| w.error.clone());
    assert!(why.is_some_and(|w| w.contains("its clone is ready from an earlier run")));
    assert_eq!(app.tickets[i].t.clone_id.as_ref(), Some(&r.id));
}

/// Found its own by its token in a boot other than the one its device was seen in, a record's
/// device is saved as this boot's, so it's compared again from now on.
#[test]
fn a_clone_found_after_a_reboot_has_its_device_saved_again() {
    if no_jail() {
        return;
    }
    // A ticket's own clone, Ready: kept as it is, so only the device's change is saved.
    let (mut app, _, _, r) = ready("reboot");
    let then = crate::clone::Device { dev: 7, boot: [1, 2] };
    let at = app.clones.iter().position(|c| c.id == r.id).unwrap();
    let identity = app.clones[at].identity.unwrap();
    app.clones[at].identity = Some(crate::clone::Identity { device: Some(then), ..identity });
    app.save();
    let now = crate::clone::Device { dev: 9, boot: [1, 3] };
    let seen = crate::clone::Seen {
        at_path: crate::clone::Found::Ours { token: true, sealed: false },
        removing: crate::clone::Found::Absent,
        device: Some(now),
        unmounted: None,
    };
    app.on_clone(Reply::Seen { record: r.id.clone(), seen, start: true });
    let saved = saved().clones.ok.into_iter().find(|s| s.id == r.id).expect("dropped");
    assert_eq!(saved.identity.and_then(|i| i.device), Some(now));
}

/// A step that fails takes away what that attempt made, the folder and the branch with its refs:
/// the record goes back to Reserved, with no identity or start, and the ticket says why. Enter
/// tries again, with the same record and a fresh token.
#[test]
fn a_clone_that_fails_takes_away_what_it_made_and_enter_tries_again() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    refused_commit(&repo);
    let i = add(&mut app, p);
    let r = made(&mut app, i);
    assert_eq!(r.stage, Stage::Reserved);
    assert!(r.identity.is_none() && r.start.is_none());
    assert!(!r.path.exists(), "the folder it made is still there");
    assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
    let pending = app.tickets[i].t.pending_worktree.as_ref().expect("no longer asked for");
    let why = pending.error.as_deref().unwrap_or_default();
    assert!(why.contains("git's check of each object"), "{why}");
    assert_eq!(saved().clones[0].stage, Stage::Reserved);

    sh(&repo, "git update-ref refs/heads/main good");
    app.select(i);
    app.on_key(key(KeyCode::Enter));
    app.resume_worktrees();
    assert!(app.tickets[i].creating, "Enter didn't try again");
    let again = made(&mut app, i);
    assert_eq!((again.stage, &again.id), (Stage::Ready, &r.id));
    assert_ne!(again.token, r.token, "the same token");
}

/// A shallow repository gets no clone, and nothing is made for one: no record, branch or folder.
#[test]
fn a_shallow_repository_gets_nothing_made_for_a_clone() {
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    sh(&repo, "git rev-parse HEAD > .git/shallow");
    let i = add(&mut app, p);
    settle_until(&mut app, |app| !app.tickets[i].creating);
    let pending = app.tickets[i].t.pending_worktree.as_ref().expect("no longer asked for");
    let why = pending.error.as_deref().unwrap_or_default();
    assert!(why.contains("--unshallow"), "{why}");
    assert!(app.clones.is_empty() && app.tickets[i].t.clone_id.is_none());
    assert_eq!(refs(&repo).trim(), "refs/heads/main\nrefs/tags/good");
}

/// A reply for another creation of the record is dropped: a change it asks for isn't saved and
/// its worker is told to stop, and its result isn't applied. So is one for a creation whose
/// ticket isn't making it any more.
#[test]
fn a_reply_for_another_creation_is_dropped() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, _) = web(&mut app, "web");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    let Msg::Clone(Reply::Save { n, record: id, .. }) = &save else { unreachable!() };
    let (n, id) = (*n, id.clone());
    let (ack, acked) = std::sync::mpsc::channel();
    let start = Change::Start("0".repeat(40));
    apply(&mut app, Msg::Clone(Reply::Save { n: n + 1, record: id.clone(), change: start, ack }));
    assert!(!acked.recv().unwrap(), "another creation's worker was told to go on");
    assert_ne!(saved().clones[0].start, Some("0".repeat(40)));
    let built = Reply::Built { n: n + 1, record: id.clone(), res: Ok(None) };
    apply(&mut app, Msg::Clone(built));
    assert_eq!(record(&app, &id).unwrap().stage, Stage::Cloning);
    assert!(app.tickets[i].creating);
    let reserved =
        Reply::Reserved { n: n + 1, id: (PathBuf::new(), "ENG-5".into()), made: Err("x".into()) };
    apply(&mut app, Msg::Clone(reserved));
    assert!(app.tickets[i].t.pending_worktree.as_ref().unwrap().error.is_none());
    apply(&mut app, save);
    assert_eq!(made(&mut app, i).stage, Stage::Ready);
}

/// Closing a ticket whose clone failed drops its record, in the same save.
#[test]
fn closing_drops_a_reserved_record() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    refused_commit(&repo);
    let i = add(&mut app, p);
    assert_eq!(made(&mut app, i).stage, Stage::Reserved);
    app.close_at(i).unwrap();
    let s = saved();
    assert!(s.clones.is_empty() && s.tickets.is_empty());
    assert!(app.clones.is_empty());
}

/// Closing a ticket while its clone is being made: the record is Abandoned, its worker stops at
/// the next change it asks to have saved and takes away what it made, and the record is dropped.
#[test]
fn closing_while_its_clone_is_made_takes_it_away() {
    if no_jail() {
        return;
    }
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    let r = saved().clones[0].clone();
    app.close_at(i).unwrap();
    assert_eq!(saved().clones[0].stage, Stage::Abandoned);
    apply(&mut app, save);
    settle_until(&mut app, |app| app.clones.is_empty());
    assert!(saved().clones.is_empty());
    assert!(!r.path.exists(), "the folder it made is still there");
    assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
}

/// Closing a ticket whose clone is made marks its record Closing, and leaves the folder.
#[test]
fn closing_a_made_clone_marks_it_closing() {
    if no_jail() {
        return;
    }
    let (mut app, i, repo, r) = ready("web");
    app.close_at(i).unwrap();
    assert_eq!(saved().clones[0].stage, Stage::Closing);
    assert!(r.path.join(".git").is_dir() && leaves_refs(&repo, &r));
}

/// At start, a made clone whose ticket is open is kept as it is; one whose ticket closed is
/// marked Closing, and its close goes on to keep it.
#[test]
fn at_start_a_made_clone_is_kept_or_marked_closing() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    recover(&mut app);
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Ready);
    assert!(app.recovering.is_empty());
    app.tickets.remove(i);
    recover(&mut app);
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Closing);
    assert_eq!(saved().clones[0].stage, Stage::Closing);
    kept(&mut app, &r.id);
}

/// At start, a clone saved as being made whose folder holds more than taskman put there first
/// is kept with all of it, and the user told: a clone cut short, or one a session worked in whose
/// Ready the saved state lost (a crash, and a disk that gave back the save before). Recovery never
/// removes a folder anything is in. For its ticket, it's made again only once the folder's gone;
/// with its ticket closed, the record waits for that, and goes then.
#[test]
fn at_start_a_clone_being_made_that_holds_work_is_kept() {
    if no_jail() {
        return;
    }
    for closed in [false, true] {
        let (mut app, i, repo, r) = ready(if closed { "web2" } else { "web" });
        std::fs::write(r.path.join("work.txt"), "a session's").unwrap();
        stage(&mut app, &r.id, if closed { Stage::Abandoned } else { Stage::Cloning });
        app.save();
        recover(&mut app);
        assert!(r.path.join("work.txt").exists() && r.path.join(".git/HEAD").exists());
        let said = toast(&app).unwrap_or_default().to_string();
        let kept = record(&app, &r.id).expect("dropped a record whose folder is kept");
        if closed {
            assert_eq!(kept.stage, Stage::Abandoned);
            assert!(said.contains("has more in it than taskman put there first"), "{said}");
        } else {
            assert_eq!(kept.stage, Stage::Reserved);
            let pending = app.tickets[i].t.pending_worktree.as_ref().unwrap();
            let why = pending.error.clone().unwrap_or_default();
            assert!(why.contains("has more in it") && why.contains("Enter"), "{why}");
            // Enter doesn't take it away either.
            app.select(i);
            app.on_key(key(KeyCode::Enter));
            app.resume_worktrees();
            settle_until(&mut app, |app| !app.tickets[i].creating);
            assert!(r.path.join("work.txt").exists(), "Enter took the work away");
        }
        // Once the user has moved it, it's made again, or the record goes.
        std::fs::rename(&r.path, r.path.with_file_name(format!("rescued-{closed}"))).unwrap();
        if closed {
            recover(&mut app);
            assert!(record(&app, &r.id).is_none() && saved().clones.is_empty());
            assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
        } else {
            app.on_key(key(KeyCode::Enter));
            app.resume_worktrees();
            assert_eq!(made(&mut app, i).stage, Stage::Ready);
        }
    }
}

/// At start, a clone that was being made with no identity saved: only what's empty is taken
/// away, so a folder with work in it is left, and its ticket says why.
#[test]
fn at_start_a_clone_with_no_identity_is_only_tidied() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    stage(&mut app, &r.id, Stage::Cloning);
    app.clones[0].identity = None;
    recover(&mut app);
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Reserved);
    assert!(r.path.join(".git").is_dir(), "a folder that wasn't empty went");
    let pending = app.tickets[i].t.pending_worktree.as_ref().expect("not asked for again");
    assert!(pending.error.is_some(), "it doesn't say why");
}

/// At start, a clone that was being made whose folder isn't there: made again; or, its ticket
/// closed, its branch undone and the record dropped.
#[test]
fn at_start_a_clone_with_no_folder_is_made_again_or_dropped() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    stage(&mut app, &r.id, Stage::Cloning);
    std::fs::remove_dir_all(&r.path).unwrap();
    recover(&mut app);
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Reserved);
    let pending = app.tickets[i].t.pending_worktree.as_ref().expect("not asked for again");
    assert!(pending.error.is_none(), "{:?}", pending.error);

    let (mut app, i, repo, r) = ready("web2");
    stage(&mut app, &r.id, Stage::Reserved);
    std::fs::remove_dir_all(&r.path).unwrap();
    app.tickets.remove(i);
    recover(&mut app);
    assert!(app.clones.is_empty() && saved().clones.is_empty());
    assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
}

/// At start, a clone at its removal name (which only an earlier build made) holding more than
/// taskman put there first is kept there; one still at its path goes on closing: its work is
/// fetched, and it's kept and closed off.
#[test]
fn at_start_a_closing_clone_is_removed_or_kept() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    app.tickets.remove(i);
    stage(&mut app, &r.id, Stage::Closing);
    let removing = r.path.parent().unwrap().join(r.removing_name());
    std::fs::rename(&r.path, &removing).unwrap();
    recover(&mut app);
    assert_eq!(saved().clones[0].stage, Stage::Kept);
    mode(&removing, 0o700);
    assert!(removing.join(".git").exists(), "its work went");

    let (mut app, i, _, r) = ready("web2");
    app.tickets.remove(i);
    stage(&mut app, &r.id, Stage::Closing);
    app.save();
    recover(&mut app);
    kept(&mut app, &r.id);
    let p = crate::clone::import::published(&store::state_dir(), &r.id).expect("not fetched");
    assert_eq!((p.g, p.state), (1, crate::clone::import::State::Fetched));
    assert_eq!(saved().clones[0].stage, Stage::Kept);
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::symlink_metadata(&r.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0, "not closed off");
}

/// At start, a folder at an abandoned clone's path that isn't the one taskman made is left as it
/// is, and so is the record, with a word.
#[test]
fn at_start_a_folder_that_isnt_ours_is_left() {
    if no_jail() {
        return;
    }
    let (mut app, i, repo, r) = ready("web");
    stage(&mut app, &r.id, Stage::Reserved);
    std::fs::remove_dir_all(&r.path).unwrap();
    std::fs::create_dir(&r.path).unwrap();
    std::fs::write(r.path.join("mine"), "mine").unwrap();
    // As its ticket closes: said, and kept until the next start.
    app.close_at(i).unwrap();
    settle_until(&mut app, |app| app.recovering.is_empty());
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Abandoned);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("can't tell is its own; move it, and taskman forgets it"), "{said}");
    // At the next start: forgotten, its folder left as it is and its branch undone.
    recover(&mut app);
    assert!(app.clones.is_empty() && saved().clones.is_empty());
    assert!(r.path.join("mine").exists());
    assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("is forgotten once its branch is looked at: the folder at"), "{said}");
}

/// Until its record is looked at, and while it's left alone this run (its folder couldn't be
/// looked at), a ticket's clone isn't made and the ticket doesn't close.
#[test]
fn a_record_not_yet_recovered_holds_its_ticket() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    stage(&mut app, &r.id, Stage::Reserved);
    app.tickets[i].t.pending_worktree = Some(Default::default());
    app.recovering.insert(r.id.clone(), None);
    let Err(crate::close::Outcome::Unsaved(why)) = app.close_at(i) else { panic!("closed") };
    assert!(why.contains("still being looked at"), "{why}");
    app.create_worktree(app.project_of(&app.tickets[i].t).unwrap(), i);
    assert!(!app.tickets[i].creating, "its clone is being made");

    stage(&mut app, &r.id, Stage::Cloning);
    let unknown = Found::Unknown("its drive isn't mounted".into());
    let seen = Seen { at_path: unknown.clone(), removing: unknown, device: None, unmounted: None };
    apply(&mut app, Msg::Clone(Reply::Seen { record: r.id.clone(), seen, start: true }));
    let Err(crate::close::Outcome::Unsaved(why)) = app.close_at(i) else { panic!("closed") };
    assert!(why.contains("left alone this run: its drive isn't mounted"), "{why}");
    assert_eq!(app.clones.len(), 1);
}

/// A ticket of a sandboxed project's, or one with a clone, doesn't start a session, sandboxed or
/// not, until sandboxed sessions can start: said once. Nor is `ctrl+a M` for one.
#[test]
fn a_sandboxed_ticket_starts_no_session() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    crate::app::test_support::sandbox_all(&mut app, 0);
    reaped(&mut app);
    // Held by `taskman resume` here: the start is tried under the claim, so it shows as running
    // elsewhere, and no preflight runs.
    let outside = held_outside("ENG-52");
    app.select(index(&app, "ENG-52"));
    app.tickets[app.sel].status.state = AgentState::NotStarted;
    app.ensure_selected_session();
    let tv = &app.tickets[app.sel];
    assert!(tv.away.is_some() && tv.preflight.is_none() && tv.session.is_none());
    drop(outside);
    let i = app.sel;
    (app.tickets[i].away, app.tickets[i].status.state) = (None, AgentState::NotStarted);
    // Its folder is there, or the start refuses before the preflight.
    app.tickets[i].t.cwd = crate::store::scratch::dir();
    // Not while its project's offer waits for an answer: what it records is what a start goes by.
    app.mode = Mode::OfferConfig(Box::new(crate::app::ConfigOffer {
        repo: app.tickets[i].t.repo.clone(),
        cfg: crate::store::Cli::Claude.home(),
        absent: Vec::new(),
        links: Vec::new(),
        first: true,
        guard: crate::app::ask::Guard::new(false),
        view: Default::default(),
        seen: Default::default(),
    }));
    for _ in 0..3 {
        app.ensure_selected_session();
    }
    let tv = &app.tickets[i];
    assert!(tv.preflight.is_none() && tv.start && tv.end.is_none(), "started unanswered");
    app.mode = Mode::Normal;
    // Free, it runs one preflight, with the claim held, however often it's asked; the pane says
    // why it didn't start.
    for _ in 0..3 {
        app.ensure_selected_session();
    }
    assert!(app.tickets[i].preflight.is_some(), "no preflight");
    assert!(app.tickets[i].away.is_none(), "it took its own claim as another's");
    let owner = resume::owner_file(&app.tickets[i].t.repo, "ENG-52");
    assert!(matches!(resume::take(&owner), Ok(Err(_))), "the claim isn't held");
    settle(&mut app);
    let tv = &app.tickets[i];
    assert!(tv.preflight.is_none() && tv.session.is_none(), "a session started");
    assert_eq!(tv.end, Some(End::StartFailed("Sandbox: no sandbox in tests".into())));
    assert_eq!(tv.status.state, AgentState::Exited);
    assert!(matches!(resume::take(&owner), Ok(Ok(_))), "the claim is still held");

    let i = index(&app, "ENG-70");
    app.select(i);
    app.tickets[i].t.pending_worktree =
        Some(store::PendingWorktree { error: Some("git failed".into()), ..Default::default() });
    prefix(&mut app, KeyCode::Char('M'));
    assert!(app.tickets[i].t.pending_worktree.is_some(), "it runs in the main checkout");
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("M isn't for a sandboxed ticket"), "{said}");

    // Nor is it handed off, as `taskman resume` refuses it.
    app.select(index(&app, "ENG-52"));
    prefix(&mut app, KeyCode::Char('t'));
    assert!(app.tickets[app.sel].away.is_none(), "handed off");
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("can't be handed off"), "{said}");
    // One handed off before Sandbox went on isn't offered `taskman resume`, which refuses it.
    app.toast_log.clear();
    app.tickets[app.sel].away = Some(crate::app::ticket::Away::HandedOff);
    prefix(&mut app, KeyCode::Char('t'));
    assert!(matches!(app.mode, Mode::Normal), "offered");
    let log: Vec<&str> = app.toast_log.iter().map(|l| l.msg.as_str()).collect();
    assert!(log.iter().any(|m| m.contains("can't be handed off")), "{log:?}");
    assert!(!log.iter().any(|m| m.contains("taskman resume")), "offered: {log:?}");
}

/// A ticket of a sandboxed project's with its clone, `ENG-52`, whose preflight answers with
/// `answer`, and how many times it has run.
pub(super) fn preflown_app(
    answer: impl Fn() -> Result<crate::sandbox::Policy, String> + Send + Sync + 'static,
) -> (App, usize, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    crate::app::test_support::sandbox_all(&mut app, 0);
    reaped(&mut app);
    let i = index(&app, "ENG-52");
    let mut r = crate::clone::tests::record(Stage::Ready);
    r.owner.repo = app.tickets[i].t.repo.clone();
    app.tickets[i].t.clone_id = Some(r.id.clone());
    app.clones.push(r);
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = runs.clone();
    app.preflight = std::sync::Arc::new(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        answer()
    });
    app.select(i);
    app.tickets[i].status.state = AgentState::NotStarted;
    app.tickets[i].t.cwd = crate::store::scratch::dir();
    (app, i, runs)
}

/// A preflight's reply is applied only to its ticket's run: a run's after the project's settings
/// were saved, or the run's before, is dropped.
#[test]
fn a_preflights_reply_is_applied_only_to_its_own_run() {
    let (mut app, i, _) = preflown_app(|| Err("its clone isn't ready".into()));
    app.ensure_selected_session();
    assert!(app.tickets[i].preflight.is_some());
    // Saved meanwhile: its reply is dropped, and the start is asked again.
    let repo = app.tickets[i].t.repo.clone();
    app.drop_preflights(&repo);
    settle(&mut app);
    let tv = &app.tickets[i];
    assert!(tv.end.is_none() && tv.start, "the stale reply was applied");
    app.ensure_selected_session();
    // A reply for the run before, coming while this one runs, is dropped too.
    let n = app.tickets[i].preflight.as_ref().map(|p| p.n).unwrap();
    let id = (app.tickets[i].t.repo.clone(), "ENG-52".to_string());
    let checked = Err("an earlier run's".into());
    app.preflown(crate::app::preflight::Reply { id, n: n - 1, checked });
    let tv = &app.tickets[i];
    assert!(tv.end.is_none() && tv.preflight.is_some(), "an earlier run's reply was applied");
    settle(&mut app);
    let tv = &app.tickets[i];
    let said = "Sandbox: its clone isn't ready";
    assert_eq!(tv.end, Some(End::StartFailed(said.into())));
}

/// The project's default turned off while a preflight runs changes no session: the preflight
/// is dropped, its claim let go, and the start tried again, sandboxed as the ticket was chosen,
/// whether it has its clone yet or not. It never starts unsandboxed.
#[test]
fn the_default_turned_off_keeps_a_ticket_being_checked_sandboxed() {
    for has_clone in [true, false] {
        let (mut app, i, _) = preflown_app(|| Err("its clone isn't ready".into()));
        if !has_clone {
            app.tickets[i].t.clone_id = None;
        }
        app.ensure_selected_session();
        assert!(app.tickets[i].preflight.is_some());
        let owner = crate::resume::owner_file(&app.tickets[i].t.repo, "ENG-52");
        app.projects[0].sandboxed = false;
        let repo = app.tickets[i].t.repo.clone();
        app.drop_preflights(&repo);
        let tv = &app.tickets[i];
        assert!(tv.start && tv.preflight.is_none() && tv.end.is_none(), "{:?}", tv.end);
        assert!(app.sandboxed(&tv.t), "it's no longer sandboxed");
        assert!(matches!(crate::resume::take(&owner), Ok(Ok(_))), "the claim is held");
        // Tried again: a preflight of its own, never a session without one.
        app.ensure_selected_session();
        assert!(app.tickets[i].preflight.is_some(), "no preflight");
        assert!(app.tickets[i].session.is_none());
    }
}

/// A preflight that doesn't answer within its limit refuses the start, its claim let go; its
/// answer, should it come later, is dropped.
#[test]
fn a_preflight_that_doesnt_answer_in_time_refuses_the_start() {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(rx);
    let (mut app, i, _) = preflown_app(move || {
        let _ = rx.lock().unwrap().recv();
        Err("a late answer".into())
    });
    app.preflight_limit = std::time::Duration::from_millis(50);
    app.ensure_selected_session();
    settle(&mut app);
    let tv = &app.tickets[i];
    let said = "Sandbox: checking its sandbox took over 0 seconds";
    assert!(matches!(&tv.end, Some(End::StartFailed(w)) if w.starts_with(said)), "{:?}", tv.end);
    assert!(tv.preflight.is_none());
    let owner = crate::resume::owner_file(&app.tickets[i].t.repo, "ENG-52");
    assert!(matches!(crate::resume::take(&owner), Ok(Ok(_))), "the claim is held");
    drop(tx);
}

/// A preflight that passes starts the session from its policy, once its clone checks out again,
/// with the claim it held carried into the session; one whose clone changed since says why. What
/// the run judged that changed meanwhile (an account's variable, here) runs it again first.
#[test]
fn a_preflight_that_passes_starts_the_session_with_its_claim() {
    // The session starts in the policy's folder, which is there.
    let here = crate::store::scratch::dir();
    let pass = move || {
        let mut p = crate::sandbox::launch::tests::policy();
        // What starts is taskman's launcher (`sandbox-exec`), which runs the cage.
        p.cage.taskman = "/bin/true".into();
        p.folder = here.clone();
        p.cage.clone = here.clone();
        Ok(p)
    };
    let (mut app, i, runs) = preflown_app(pass);
    app.at_launch = std::sync::Arc::new(|_, _| Err("its clone at x is gone".into()));
    app.ensure_selected_session();
    settle(&mut app);
    let tv = &app.tickets[i];
    assert_eq!(tv.end, Some(End::StartFailed("Sandbox: its clone at x is gone".into())));
    assert!(tv.session.is_none() && tv.hold.is_none());

    app.at_launch = std::sync::Arc::new(|_, _| Ok(()));
    app.restart_session(i);
    app.ensure_selected_session();
    assert!(app.tickets[i].preflight.is_some());
    // Its own claim, which the preflight holds, isn't taken for another terminal's.
    app.poll_status();
    assert_eq!(app.tickets[i].away, None, "its own claim was taken for another terminal's");
    let mut account = app.config.accounts[0].clone();
    (account.id, account.token) = ("other-1".into(), "env:ACME_OTHER_TOKEN".into());
    app.config.accounts.push(account);
    // The run's answer is on what changed, so it runs again: once, whether the second answer
    // comes in the same drain of the App's messages or a later one.
    settle_until(&mut app, |app| app.tickets[i].preflight.is_none());
    let runs = runs.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(runs, 3, "it didn't run again on what changed");
    let tv = &app.tickets[i];
    assert!(tv.preflight.is_none() && tv.session.is_some(), "{:?}", tv.end);
    assert!(tv.hold.is_some(), "the claim was let go");
    let owner = resume::owner_file(&app.tickets[i].t.repo, "ENG-52");
    assert!(matches!(resume::take(&owner), Ok(Err(_))), "the claim isn't held");
}

/// Each route a sandboxed session starts by, a start, a restart's resume of its conversation and a
/// wake through the inbox, runs the preflight and starts what the one builder builds from its
/// answer: the same argv and environment, but for the conversation it resumes, so none starts
/// unchecked. A route that skipped the preflight, or built its command another way, fails it.
#[test]
fn every_sandboxed_start_route_runs_the_preflight_and_the_one_builder() {
    const SID: &str = "0b6c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3";
    let here = crate::store::scratch::dir();
    let mut policy = crate::sandbox::launch::tests::policy();
    // What starts is taskman's launcher (`sandbox-exec`), which runs the cage.
    policy.cage.taskman = "/bin/true".into();
    (policy.folder, policy.cage.clone) = (here.clone(), here);
    // What Claude Code's folder lacked at the start, which the project's Sandbox row then says.
    policy.absent = vec!["ide".into()];
    let answer = policy.clone();
    let (mut app, i, runs) = preflown_app(move || Ok(answer.clone()));
    app.at_launch = std::sync::Arc::new(|_, _| Ok(()));
    // Starts it by `route`, then waits for its preflight: what was spawned, as the one builder
    // made it, and whether it resumed a conversation.
    let started = |app: &mut App, route: &dyn Fn(&mut App)| {
        let before = (app.spawned.len(), runs.load(std::sync::atomic::Ordering::SeqCst));
        route(app);
        assert!(app.tickets[i].preflight.is_some(), "it started without its preflight");
        settle_until(app, |app| app.tickets[i].preflight.is_none());
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), before.1 + 1);
        assert_eq!(app.spawned.len(), before.0 + 1, "{:?}", app.tickets[i].end);
        let args = crate::app::launch::tests::caged(app.spawned.last().unwrap(), &policy);
        // Each start's own id, which its hooks and status line name.
        let launch = app.tickets[i].launch.clone().expect("no launch id");
        let args: Vec<String> = args.iter().map(|a| a.replace(&launch, "<launch>")).collect();
        let resumed = args.iter().position(|a| a == "--resume");
        let mut without = args.clone();
        if let Some(at) = resumed {
            assert_eq!(args[at + 1], SID);
            without.drain(at..at + 2);
        }
        (without, resumed.is_some())
    };
    // Ends its session as a restart or sleep would find it: its CLI gone.
    let ended = |app: &mut App| {
        app.tickets[i].stop_session();
        if let Some(reaper) = app.tickets[i].take_reaper() {
            reaper.wait();
        }
    };
    let (start, resumed) = started(&mut app, &|app| app.ensure_selected_session());
    assert!(!resumed);
    assert_eq!(app.tickets[i].config_absent, vec!["ide".to_string()], "not noted");
    // Its conversation, as the outbox's poll records it.
    app.tickets[i].t.session_id = Some(SID.into());
    // A restart (Enter on a session that's down, ctrl+a R).
    ended(&mut app);
    let restart = |app: &mut App| {
        app.restart_session(i);
        app.ensure_selected_session();
    };
    // A transcript in the user's own Claude folder isn't the cage's: nothing to resume there.
    crate::store::Cli::Claude.leave_transcript(SID);
    let (args, resumed) = started(&mut app, &restart);
    assert!(!resumed, "resumed a conversation the cage's CLI can't see");
    assert_eq!(args, start, "a restart's start");
    // Where the cage's CLI writes it: the clone's own copy of its config folder's `projects`.
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    let folder = crate::clone::transcripts(&crate::store::state_dir(), &id).join("-work-clone");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(format!("{SID}.jsonl")), "{}\n").unwrap();
    ended(&mut app);
    let (args, resumed) = started(&mut app, &restart);
    assert!(resumed);
    assert_eq!(args, start, "a restart's start");
    // Asleep, and started again in the background, as its start is queued.
    ended(&mut app);
    let tv = &mut app.tickets[i];
    (tv.session, tv.asleep, tv.status.state) = (None, true, AgentState::Done);
    let queued = |app: &mut App| {
        app.tickets[i].start = true;
        app.ensure_selected_session();
    };
    let (args, resumed) = started(&mut app, &queued);
    assert!(resumed);
    assert_eq!(args, start, "a queued start's start");
}

/// A clone's folder gone between the last check and the spawn refuses the start, where the
/// terminal would start the CLI in the home folder, and leaves the session's files as they were.
#[test]
fn a_clone_gone_just_before_the_spawn_refuses_the_start() {
    let gone = crate::store::scratch::dir().join("gone-before-spawn");
    let pass = move || {
        let mut p = crate::sandbox::launch::tests::policy();
        // What starts is taskman's launcher (`sandbox-exec`), which runs the cage.
        p.cage.taskman = "/bin/true".into();
        p.folder = gone.clone();
        p.cage.clone = gone.clone();
        Ok(p)
    };
    let (mut app, i, _) = preflown_app(pass);
    app.at_launch = std::sync::Arc::new(|_, _| Ok(()));
    let status = crate::store::status_file(&app.tickets[i].t.repo, &app.tickets[i].t.key);
    std::fs::create_dir_all(status.parent().unwrap()).unwrap();
    std::fs::write(&status, "{}").unwrap();
    app.ensure_selected_session();
    settle(&mut app);
    let tv = &app.tickets[i];
    let said = "Sandbox: its clone's folder is gone; press Enter to try again";
    assert_eq!(tv.end, Some(End::StartFailed(said.into())));
    assert!(tv.session.is_none() && tv.hold.is_none());
    assert!(status.exists(), "a refused start changed the session's files");
}

/// A ticket closes while its preflight runs, with the claim the run held: it isn't taken for a
/// session running elsewhere, and the run's late reply is dropped.
#[test]
fn a_ticket_closes_while_its_preflight_runs() {
    let (mut app, i, runs) = preflown_app(|| Err("its clone isn't ready".into()));
    app.ensure_selected_session();
    assert!(app.tickets[i].preflight.is_some());
    app.close_at(i).unwrap();
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "ENG-52"));
    settle(&mut app);
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "ENG-52"), "the late reply made it again");
}

/// A sandboxed ticket's clone never goes inside the main checkout: with the project's Folder set
/// to Inside, it isn't made, and the ticket says why.
#[test]
fn a_clone_never_goes_inside_the_main_checkout() {
    let mut app = acme_app();
    crate::app::test_support::sandbox_all(&mut app, 0);
    app.projects[0].worktrees.inside = true;
    let i = index(&app, "ENG-70");
    app.tickets[i].t.pending_worktree = Some(Default::default());
    app.create_worktree(0, i);
    assert!(!app.tickets[i].creating && app.clones.is_empty());
    let pending = app.tickets[i].t.pending_worktree.as_ref().unwrap();
    let why = pending.error.as_deref().unwrap_or_default();
    assert!(why.contains("can't go inside the main checkout"), "{why}");
}

/// Sets `dir`'s mode.
fn mode(dir: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A failed attempt whose folder couldn't be deleted (its parent closed to writes as the fetch
/// fails) keeps the folder's identity, and the folder is kept: neither Enter nor a close's
/// recovery removes a folder anything is in. Enter makes the clone again once it's moved, and the
/// closed ticket's record goes then.
#[test]
fn a_failed_deletion_keeps_the_folder_for_a_retry_or_a_close() {
    if no_jail() {
        return;
    }
    if skipped_as_root() {
        return;
    }
    for close in [false, true] {
        let mut app = offline(Saved::default());
        let (p, repo) = web(&mut app, if close { "web2" } else { "web" });
        refused_commit(&repo);
        let i = add(&mut app, p);
        let save = held_save(&mut app);
        let src = repo.parent().unwrap().to_path_buf();
        let closed = shut(&src);
        apply(&mut app, save);
        let r = made(&mut app, i);
        drop(closed);
        assert_eq!(r.stage, Stage::Reserved);
        assert!(r.identity.is_some() && r.path.exists(), "{r:?}");
        let why = app.tickets[i].t.pending_worktree.as_ref().unwrap().error.clone();
        assert!(why.unwrap_or_default().contains("couldn't delete"));
        assert!(saved().clones[0].identity.is_some(), "the identity isn't kept");
        if close {
            app.close_at(i).unwrap();
            assert_eq!(saved().clones[0].stage, Stage::Abandoned);
            settle_until(&mut app, |app| app.recovering.is_empty());
            assert_eq!(saved().clones[0].stage, Stage::Abandoned);
            assert!(r.path.exists(), "the folder went");
            std::fs::rename(&r.path, r.path.with_file_name(format!("moved-{close}"))).unwrap();
            recover(&mut app);
            assert!(app.clones.is_empty() && saved().clones.is_empty());
        } else {
            sh(&repo, "git update-ref refs/heads/main good");
            app.select(i);
            app.on_key(key(KeyCode::Enter));
            app.resume_worktrees();
            settle_until(&mut app, |app| !app.tickets[i].creating);
            let why = app.tickets[i].t.pending_worktree.as_ref().unwrap().error.clone();
            let why = why.unwrap_or_default();
            // Its deletion took its token before the folder could go: nothing says it's taskman's.
            assert!(why.contains("can't tell is its own; move it"), "{why}");
            assert!(r.path.exists(), "the folder went");
            std::fs::rename(&r.path, r.path.with_file_name(format!("moved-{close}"))).unwrap();
            app.on_key(key(KeyCode::Enter));
            app.resume_worktrees();
            assert_eq!(made(&mut app, i).stage, Stage::Ready);
        }
    }
}

/// A record that goes back to Reserved with its branch still made keeps where it started: a
/// close hands it to recovery, which undoes the branch and drops it; Enter undoes it and makes
/// the clone again.
#[test]
fn a_reserved_record_with_its_branch_made_undoes_it() {
    if no_jail() {
        return;
    }
    for close in [true, false] {
        let (mut app, i, repo, r) = ready(if close { "web" } else { "web2" });
        stage(&mut app, &r.id, Stage::Cloning);
        std::fs::remove_dir_all(&r.path).unwrap();
        recover(&mut app);
        let back = record(&app, &r.id).unwrap();
        assert_eq!(back.stage, Stage::Reserved);
        assert!(back.start.is_some() && leaves_refs(&repo, &r), "the branch is forgotten");
        if close {
            app.close_at(i).unwrap();
            settle_until(&mut app, |app| app.clones.is_empty());
            assert!(saved().clones.is_empty());
            assert!(!leaves_refs(&repo, &r), "{}", refs(&repo));
        } else {
            app.select(i);
            app.on_key(key(KeyCode::Enter));
            app.resume_worktrees();
            assert_eq!(made(&mut app, i).stage, Stage::Ready);
        }
    }
}

/// A save that fails at each stage change leaves nothing made and the user's branch as it was:
/// the Cloning save (nothing made at all), the identity's (the folder and branch taken away, the
/// record Cloning without identity, left alone this run), and the start of a branch that
/// was there already (left as it was).
#[test]
fn a_save_that_fails_leaves_nothing_made() {
    if no_jail() {
        return;
    }
    if skipped_as_root() {
        return;
    }
    // The Cloning save.
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web");
    let state = store::state_dir();
    std::fs::create_dir_all(&state).unwrap();
    app.save();
    let closed = shut(&state);
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    let i = match added {
        Ok(crate::app::ticket::Added::New(i)) => i,
        _ => panic!("not added"),
    };
    settle_until(&mut app, |app| !app.tickets[i].creating);
    drop(closed);
    assert!(app.clones.is_empty() && app.tickets[i].t.clone_id.is_none());
    assert!(app.tickets[i].t.pending_worktree.as_ref().unwrap().error.is_some());
    assert!(!refs(&repo).contains("ENG-5"), "{}", refs(&repo));
    assert_eq!(std::fs::read_dir(repo.parent().unwrap()).unwrap().count(), 1, "a folder made");

    // The identity's.
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web2");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    let r = saved().clones[0].clone();
    let closed = shut(&state);
    apply(&mut app, save);
    let back = made(&mut app, i);
    drop(closed);
    // As the file has it, which can't be changed either: left alone this run, made again at the
    // next start.
    assert_eq!(back.stage, Stage::Cloning);
    let busy = app.clone_busy(i).unwrap_or_default();
    assert!(busy.contains("left alone this run: couldn't save it"), "{busy}");
    assert!(!r.path.exists() && !leaves_refs(&repo, &r), "{}", refs(&repo));
    let on_disk = &saved().clones[0];
    assert_eq!((on_disk.stage, on_disk.identity), (Stage::Cloning, None));

    // Ready's: not shown Ready, as the file still says Cloning, which the next start makes again.
    let mut app = offline(Saved::default());
    let (p, _) = web(&mut app, "web4");
    let i = add(&mut app, p);
    let save = held_save(&mut app);
    apply(&mut app, save);
    let closed = shut(&state);
    let r = made(&mut app, i);
    drop(closed);
    assert_eq!(r.stage, Stage::Cloning);
    assert_eq!(app.tickets[i].t.cwd, app.tickets[i].t.repo, "it works in the clone");
    let why = app.tickets[i].t.pending_worktree.as_ref().unwrap().error.clone();
    assert!(why.unwrap_or_default().contains("makes it again at its next start"));
    assert_eq!(saved().clones[0].stage, Stage::Cloning);

    // The start of a branch that was there already, and moved after the record was reserved.
    let mut app = offline(Saved::default());
    let (p, repo) = web(&mut app, "web3");
    sh(&repo, "git branch ENG-5 good");
    let i = add(&mut app, p);
    let reserved = loop {
        match next(&mut app) {
            m @ Msg::Clone(Reply::Reserved { .. }) => break m,
            m => apply(&mut app, m),
        }
    };
    sh(&repo, "git commit -q --allow-empty -m two && git branch -f ENG-5 main");
    let before = refs(&repo);
    apply(&mut app, reserved);
    let save = held_save(&mut app);
    assert!(matches!(save, Msg::Clone(Reply::Save { change: Change::Start(_), .. })));
    let closed = shut(&state);
    apply(&mut app, save);
    made(&mut app, i);
    drop(closed);
    assert_eq!(refs(&repo), before, "the user's branch changed");
    sh(&repo, "test $(git rev-parse ENG-5) = $(git rev-parse main)");
}

/// The rest of what's done at start: a kept clone not yet closed off is closed off, and one whose
/// folder isn't its own is left open; a clone being made whose folder isn't its own waits for
/// Enter, saying why; a removal cut short that left an empty folder no token or birth time can
/// tell is tidied, and one that left more is kept.
#[test]
fn at_start_the_rest_of_what_recovery_does() {
    if no_jail() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let mode_of = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    // Kept, not closed off.
    let (mut app, i, _, r) = ready("web");
    app.tickets.remove(i);
    stage(&mut app, &r.id, Stage::Kept);
    recover(&mut app);
    assert!(record(&app, &r.id).unwrap().sealed && mode_of(&r.path) == 0);

    // Kept, its folder someone else's.
    let (mut app, i, _, r) = ready("web2");
    app.tickets.remove(i);
    stage(&mut app, &r.id, Stage::Kept);
    std::fs::remove_dir_all(&r.path).unwrap();
    std::fs::create_dir(&r.path).unwrap();
    recover(&mut app);
    assert!(!record(&app, &r.id).unwrap().sealed && mode_of(&r.path) != 0);

    // Being made, its folder someone else's: made again once it's moved.
    let (mut app, i, _, r) = ready("web3");
    stage(&mut app, &r.id, Stage::Cloning);
    std::fs::remove_dir_all(&r.path).unwrap();
    std::fs::create_dir(&r.path).unwrap();
    recover(&mut app);
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Reserved);
    let why = app.tickets[i].t.pending_worktree.as_ref().unwrap().error.clone();
    assert!(why.unwrap_or_default().contains("can't tell is its own"));
    assert!(r.path.exists());

    // A removal cut short, its token gone: kept, empty or not, as nothing says it's taskman's.
    for left in [false, true] {
        let (mut app, i, _, r) = ready(if left { "web5" } else { "web4" });
        app.tickets.remove(i);
        stage(&mut app, &r.id, Stage::Closing);
        app.clones[0].identity.as_mut().unwrap().birth = None;
        let removing = r.path.parent().unwrap().join(r.removing_name());
        std::fs::remove_dir_all(&r.path).unwrap();
        std::fs::create_dir(&removing).unwrap();
        let ino = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&removing).unwrap());
        app.clones[0].identity.as_mut().unwrap().ino = ino;
        if left {
            std::fs::write(removing.join("left"), "").unwrap();
        }
        recover(&mut app);
        assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Kept);
        assert_eq!(mode_of(&removing), 0, "not closed off again");
        mode(&removing, 0o700);
        assert!(removing.is_dir() && removing.join("left").exists() == left);
    }
}

/// Two projects of one repository (its main checkout and a linked worktree) share its branches:
/// a branch one's clone has isn't the other's too, also when both are being made at once.
#[test]
fn a_branch_is_one_clones_across_checkouts_of_its_repository() {
    if no_jail() {
        return;
    }
    for at_once in [false, true] {
        let mut app = offline(Saved::default());
        let (p, repo) = web(&mut app, if at_once { "web2" } else { "web" });
        let checkout = repo.with_file_name(format!("{}-checkout", repo.display()));
        sh(&repo, &format!("git worktree add -q {}", checkout.display()));
        let project =
            serde_json::json!({ "name": "checkout", "repo": checkout, "sandboxed": true });
        app.projects.push(serde_json::from_value(project).unwrap());
        let first = add(&mut app, p);
        if !at_once {
            made(&mut app, first);
        }
        let other = app.projects.len() - 1;
        let second = add(&mut app, other);
        settle_until(&mut app, |app| !app.tickets[first].creating && !app.tickets[second].creating);
        let refused = |i: usize| {
            let why = app.tickets[i].t.pending_worktree.as_ref().and_then(|w| w.error.clone());
            why.is_some_and(|w| w.contains("has its folder or branch"))
        };
        assert!(refused(first) != refused(second), "both made, or neither");
        assert_eq!(app.clones.len(), 1);
    }
}

/// A project with clone records isn't deleted: its records would be left with no project.
#[test]
fn a_project_with_clones_isnt_deleted() {
    if no_jail() {
        return;
    }
    let (mut app, _, _, _) = ready("web");
    let p = app.projects.len() - 1;
    app.delete_project(p);
    assert_eq!(app.projects.len(), p + 1);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("close its tickets first"), "{said}");
}

/// ENG-52 in acme, sandboxed, with a ready clone's record: the app and the ticket.
fn sandboxed_eng_52() -> (App, usize) {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    crate::app::test_support::sandbox_all(&mut app, 0);
    // The project, its tickets' and the record's, a folder in the test's own that's no
    // repository: a worker started for it never reaches a real project or clone, and fails there.
    let (was, scratch) = (app.projects[0].repo.clone(), store::state_dir().join("acme"));
    std::fs::create_dir_all(&scratch).unwrap();
    app.projects[0].repo = scratch.clone();
    for tv in app.tickets.iter_mut().filter(|tv| tv.t.repo == was) {
        tv.t.repo = scratch.clone();
    }
    let i = index(&app, "ENG-52");
    let mut r = crate::clone::tests::record(Stage::Ready);
    r.owner.repo = scratch;
    r.path = store::state_dir().join("clones-of-tests/ENG-52");
    r.real = r.path.clone();
    app.tickets[i].t.clone_id = Some(r.id.clone());
    app.clones.push(r);
    (app, i)
}

/// Publishes `state` and `why` for record `id`'s generation `g`, as an import would, at a time of
/// its own `g` seconds from now, as a later write gets on any file system, however coarse its
/// times.
fn published(id: &str, g: u64, state: crate::clone::import::State, why: &str) {
    use crate::clone::import::{Published, VERSION, result_path};
    let (why, dropped) = (why.into(), false);
    let p = Published { v: VERSION, g, at: 0, state, why, commit: None, on: None, dropped };
    let path = result_path(&store::state_dir(), id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&p).unwrap()).unwrap();
    let at = std::time::SystemTime::now() + Duration::from_secs(g);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
}

/// What a sandboxed session's imports came to shows (`clone::import::Published`): the poll says
/// it once when it's new, keeps it in the pane's header while it holds, and drops it when its
/// branch is brought in and follows. An import cut short says so while it's wanted again.
#[test]
fn a_note_of_an_import_shows_once_and_clears() {
    use crate::clone::import::State;
    let (mut app, i) = sandboxed_eng_52();
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    // Nothing is imported here: it's being looked at.
    app.recovering.insert(id.clone(), None);
    published(&id, 1, State::None, "taskman's jail doesn't run (bwrap)");
    app.poll_status();
    let said = "ENG-52's branch wasn't fetched: taskman's jail doesn't run (bwrap)";
    assert_eq!(toast(&app), Some(said));
    assert_eq!(app.tickets[i].fetch_note.as_ref().map(|n| n.0), Some(Fetch::NotFetched));
    // Unchanged, it isn't said again; nor when the next import publishes the same.
    app.toast = None;
    app.poll_status();
    assert_eq!(toast(&app), None);
    published(&id, 2, State::None, "taskman's jail doesn't run (bwrap)");
    app.poll_status();
    assert_eq!(toast(&app), None);
    // Kept, which says so differently.
    published(&id, 3, State::Kept, "its commits are at refs/x, as eng-52 moved");
    app.poll_status();
    assert_eq!(toast(&app), Some("ENG-52: its commits are at refs/x, as eng-52 moved"));
    // Fetched, with the session on another branch (`import::settled`).
    let left = "its clone is on feature/x, not eng-52: what's committed there isn't fetched";
    published(&id, 4, State::Fetched, left);
    app.poll_status();
    assert_eq!(toast(&app), Some(&*format!("ENG-52: {left}")));
    assert_eq!(app.tickets[i].fetch_note.as_ref().map(|n| n.0), Some(Fetch::OffBranch));
    published(&id, 5, State::Fetched, "");
    app.poll_status();
    assert_eq!(app.tickets[i].fetch_note, None);
    // An import cut short (its process gone), for a generation wanted and not yet published.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let gone = child.id();
    child.wait().unwrap();
    let marker = crate::clone::import::Importing { v: 1, g: 6, pid: gone, started: 1 };
    let path = crate::clone::import::importing_path(&store::state_dir(), &id);
    std::fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
    crate::clone::import::want(&store::state_dir(), &id, 6).unwrap();
    app.imports.clear();
    app.toast = None;
    app.poll_status();
    let said = "ENG-52's branch wasn't fetched: an import was cut short; it runs again";
    assert_eq!(toast(&app), Some(said));
    // Once a generation at or past it is published, the marker it left says nothing, even with
    // a later one wanted.
    published(&id, 6, State::Fetched, "");
    app.poll_status();
    assert_eq!(app.tickets[i].fetch_note, None);
    crate::clone::import::want(&store::state_dir(), &id, 7).unwrap();
    app.imports.clear();
    app.poll_status();
    assert_eq!(app.tickets[i].fetch_note, None, "a stale marker read as cut short");
    // A ticket that isn't sandboxed has nothing read.
    published(&id, 7, State::None, "stale");
    app.tickets[i].t.clone_id = None;
    app.toast = None;
    app.poll_status();
    assert_eq!((toast(&app), &app.tickets[i].fetch_note), (None, &None));
}

/// A refresh's import answers once: what it says is the note the poll would read, taken as read,
/// so it isn't said twice; and a refresh while one runs starts no second import.
#[test]
fn a_refreshs_import_says_what_came_across() {
    use crate::clone::import::{Published, Ran, State, VERSION};
    let (mut app, i) = sandboxed_eng_52();
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    app.select(i);
    // A refresh imports on a worker (`refresh_selected`), whose answer is said, as published:
    // here, that its project, the test's own folder, is no repository.
    app.want_import(i, true);
    assert!(app.fetching.contains(&id));
    settle_until(&mut app, |app| app.fetching.is_empty());
    let project = store::state_dir().join("acme");
    let said = format!(
        "ENG-52's branch wasn't fetched: git isn't run in {}: it isn't a git repository",
        project.display()
    );
    assert_eq!(toast(&app), Some(&*said));
    assert_eq!(crate::clone::import::wanted(&store::state_dir(), &id), Some(1));
    // While one runs, another refresh starts none.
    app.fetching.insert(id.clone());
    app.want_import(i, true);
    assert_eq!(app.imports[&id].wanted, 2);
    let outcome = |g, state, why: &str| {
        published(&id, g, state, why);
        let (why, dropped) = (why.into(), false);
        let p = Published { v: VERSION, g, at: 0, state, why, commit: None, on: None, dropped };
        Reply::Imported { record: id.clone(), g, ran: Ran::Published(p) }
    };
    app.on_clone(outcome(2, State::None, "its clone is gone"));
    assert!(app.fetching.is_empty(), "another import started");
    assert_eq!(toast(&app), Some("ENG-52's branch wasn't fetched: its clone is gone"));
    app.toast = None;
    app.poll_status();
    assert_eq!(toast(&app), None, "said twice");
    app.fetching.insert(id.clone());
    app.want_import(i, true);
    app.on_clone(outcome(3, State::Fetched, ""));
    assert_eq!(toast(&app), Some("Fetched ENG-52's branch"));
    assert_eq!(app.tickets[i].fetch_note, None);
    // An outcome that couldn't be saved is said, a turn's as a refresh's.
    app.fetching.insert(id.clone());
    app.want_import(i, false);
    let fetched =
        crate::clone::fetch::Fetched { commit: "a".repeat(40), kept: None, dropped: None };
    let why = "couldn't publish what its import came to: Permission denied".to_string();
    let ran = Ran::Unpublished(Ok(fetched), Some(why));
    app.on_clone(Reply::Imported { record: id.clone(), g: 4, ran });
    assert_eq!(
        toast(&app),
        Some(
            "ENG-52: couldn't publish what its import came to: Permission denied; it's tried again"
        )
    );
    // That answer came with no try of its own here, so 4 is tried now: no thread outlives the test.
    settle_until(&mut app, |app| app.fetching.is_empty());
    assert_eq!(crate::clone::import::published(&store::state_dir(), &id).map(|p| p.g), Some(4));
    // Its wanted file lost: the next is above what was published all the same.
    std::fs::remove_file(crate::clone::import::wanted_path(&store::state_dir(), &id)).unwrap();
    app.imports.clear();
    app.fetching.insert(id.clone());
    app.want_import(i, false);
    assert_eq!(app.imports[&id].wanted, 5);
    // Damaged, what was wanted can't be told: one more than published is, never none.
    let wanted = crate::clone::import::wanted_path(&store::state_dir(), &id);
    std::fs::write(wanted, "damaged").unwrap();
    app.imports.clear();
    app.read_imports(i);
    assert_eq!((app.imports[&id].wanted, app.imports[&id].published), (5, 4));
}

/// With no project sandboxed and no clone, the mock app's state and config are saved byte for
/// byte as main saves them (`tests/fixtures/state-main`, written by main's own save of the same
/// app), so main reads them as its own.
#[test]
fn a_sandbox_off_state_is_saved_as_main_saves_it() {
    let mut app = acme_app();
    assert!(app.clones.is_empty() && app.projects.iter().all(|p| !p.sandboxed));
    app.try_save().unwrap();
    app.save_config();
    let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/state-main");
    for (ours, file) in [
        (store::state_dir().join("tickets.json"), "tickets.json"),
        (store::config_path(), "config.json"),
    ] {
        let ours = std::fs::read_to_string(ours).unwrap();
        assert_eq!(ours, std::fs::read_to_string(main.join(file)).unwrap(), "{file}");
    }
}

/// A sandboxed session's hooks and status line write its outbox, in its jail, and the poll reads it
/// back: its state is the session's, any change of its Stop counter is a turn's end that fetches
/// its branch, its costs and limits are folded as a status line's file is, and what isn't a word
/// or a number shows nothing.
#[test]
fn a_sandboxed_sessions_outbox_is_its_status() {
    use crate::status_file::{HookState, Record};
    let (mut app, i) = sandboxed_eng_52();
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    let _ = attach(&mut app, "ENG-52", "");
    app.tickets[i].launch = Some("41-7".into());
    let outbox = crate::clone::outbox(&store::state_dir(), &id);
    std::fs::create_dir_all(&outbox).unwrap();
    // Its CLI's transcripts, in its own config folder: their names are its conversation.
    let conversation = "0d7f3c2e-6f0b-4a39-9c51-1f2e3d4c5b6a";
    let projects = crate::clone::transcripts(&store::state_dir(), &id).join("-work-clones-ENG-52");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join(format!("{conversation}.jsonl")), "{}").unwrap();
    let working = Record { state: HookState::Working, ..Default::default() };
    crate::outbox::publish(&outbox, &working, false).unwrap();
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    assert!(app.fetching.is_empty(), "fetched before a turn ended");
    assert_eq!(app.tickets[i].t.session_id.as_deref(), Some(conversation));
    // A turn's end: the Stop counter moves, and its branch is fetched.
    let done = Record { state: HookState::Done, ..Default::default() };
    crate::outbox::publish(&outbox, &done, true).unwrap();
    stamped(&outbox, "stop", 1);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Done);
    assert!(app.fetching.contains(&id), "no fetch at a turn's end");
    settle_until(&mut app, |app| app.fetching.is_empty());
    // Read again unchanged, it fetches nothing more.
    app.poll_status();
    assert!(app.fetching.is_empty());
    // Its costs and limits, as its status line notes them.
    let now = crate::util::now();
    let week = crate::limits::Window { minutes: 10_080, resets_at: Some(now + 3_600), used: 41.2 };
    let reading = crate::limits::Reading {
        at: now,
        cli: crate::store::Cli::Claude.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    crate::outbox::note_limits(&outbox, &reading).unwrap();
    // A start's first reading is where its counter starts, and what it rose by is what was spent.
    crate::outbox::note_cost(&outbox, conversation, 1_000).unwrap();
    app.poll_status();
    let all = crate::spend::Period { start: 0, end: i64::MAX, date: 0 };
    assert_eq!(app.spend.spent(&all), 0);
    crate::outbox::note_cost(&outbox, conversation, 13_340).unwrap();
    stamped(&outbox, "", 3);
    app.poll_status();
    // Shown only, never counted: the session wrote them. No cap counts them, and they say
    // nothing of the login's unit.
    assert_eq!(app.spend.spent(&all), 0, "counted");
    assert!(!app.cost_seen, "taken as a cost seen");
    assert_eq!(app.sandboxed_spent(&all), 12_340);
    assert_eq!(app.estimate(now), None);
    // With a cap and the user's own sessions' costs: beside the count, marked.
    cap(&mut app, 50.0);
    app.open_settings(crate::app::SettingsItem::General, false);
    let Mode::Settings(settings) = &app.mode else { panic!("no settings") };
    let spent = settings.form.fields.iter().find(|f| f.label == "Spent so far").unwrap();
    assert!(
        spent.hint.contains("sandboxed sessions said $0.01 more, not counted"),
        "{}",
        spent.hint
    );
    app.on_key(key(KeyCode::Esc));
    // The limits it noted are shown, but no session is held by them: the session wrote them.
    assert_eq!(app.limits.week(crate::store::Cli::Claude, now), None, "gone by");
    let shown = app.sandboxed_limits.get(&id).map(|r| r.windows.clone());
    assert_eq!(shown.as_deref().map(|w| w[0].used), Some(41.2), "not shown");
    assert!(app.usage_line(now, 120).is_some_and(|l| l.contains("41")), "not in the footer");
    // What isn't one of its words shows nothing new.
    std::fs::write(outbox.join("state"), "\u{1b}[2Jowned").unwrap();
    stamped(&outbox, "state", 2);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Done);
}

/// Gives file `name` in `outbox` (the folder itself with no name) a time of its own, `n` seconds
/// from now, as a later write gets on any file system, however coarse its times.
fn stamped(outbox: &Path, name: &str, n: u64) {
    let path = outbox.join(name);
    let file = match name {
        "" => std::fs::File::open(path).unwrap(),
        _ => std::fs::File::options().write(true).open(path).unwrap(),
    };
    file.set_modified(std::time::SystemTime::now() + Duration::from_secs(n)).unwrap();
}

/// Any change of a sandboxed session's Stop counter is a turn's end, whatever it changes to, as
/// is a stop no hook said (an interrupt): each wants one more import. Turns that end while one
/// runs, or while the clone is looked at, are imported together once it can be: a burst of them
/// costs one import more, never one each.
#[test]
fn every_turns_end_imports_once_more() {
    use crate::clone::import::Ran;
    use crate::status_file::{HookState, Record};
    let (mut app, i) = sandboxed_eng_52();
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    let _ = attach(&mut app, "ENG-52", "");
    app.tickets[i].launch = Some("41-7".into());
    let outbox = crate::clone::outbox(&store::state_dir(), &id);
    std::fs::create_dir_all(&outbox).unwrap();
    let done = Record { state: HookState::Done, ..Default::default() };
    crate::outbox::publish(&outbox, &done, false).unwrap();
    std::fs::write(outbox.join("stop"), "5").unwrap();
    // The TUI's first look at a counter is a turn's end too: one wanted before it started isn't
    // lost with the TUI that wanted it.
    app.poll_status();
    assert!(app.fetching.contains(&id), "the first look imported nothing");
    settle_until(&mut app, |app| app.fetching.is_empty());
    let wanted = |app: &App| app.imports[&id].wanted;
    assert_eq!(wanted(&app), 1);
    let mut n = 1;
    let mut turn = |app: &mut App, change: &dyn Fn()| {
        change();
        stamped(&outbox, "state", n);
        n += 1;
        app.poll_status();
    };
    // Lowered, then taken away: each a turn's end.
    turn(&mut app, &|| std::fs::write(outbox.join("stop"), "3").unwrap());
    assert!(app.fetching.contains(&id), "a lowered counter wasn't a turn's end");
    settle_until(&mut app, |app| app.fetching.is_empty());
    turn(&mut app, &|| std::fs::remove_file(outbox.join("stop")).unwrap());
    assert!(app.fetching.contains(&id), "a counter taken away wasn't a turn's end");
    settle_until(&mut app, |app| app.fetching.is_empty());
    assert_eq!(wanted(&app), 3);
    // Unchanged, it's no turn's end.
    turn(&mut app, &|| {});
    assert_eq!((wanted(&app), app.fetching.is_empty()), (3, true));
    // Fifty turns' ends while an import is under way: wanted, and imported by one more once its
    // answer comes, for the latest.
    app.fetching.insert(id.clone());
    for k in 0..50 {
        turn(&mut app, &|| std::fs::write(outbox.join("stop"), (10 + k).to_string()).unwrap());
    }
    assert_eq!(wanted(&app), 53);
    assert_eq!(crate::clone::import::wanted(&store::state_dir(), &id), Some(53));
    // Its outcome can't be published: tried, it isn't tried again at each poll.
    let result = crate::clone::import::result_path(&store::state_dir(), &id);
    let before = crate::clone::import::published(&store::state_dir(), &id).map(|p| p.g);
    std::fs::remove_file(&result).unwrap();
    std::fs::create_dir_all(result.join("in-the-way")).unwrap();
    app.on_clone(Reply::Imported { record: id.clone(), g: 3, ran: Ran::NotRun("gone".into()) });
    assert!(app.fetching.contains(&id), "no import after the burst");
    assert_eq!(app.imports[&id].tried, 53);
    // A bounded wait: one tried again at each answer would never end.
    for _ in 0..20 {
        if app.fetching.is_empty() {
            break;
        }
        settle(&mut app);
    }
    assert!(app.fetching.is_empty(), "tried again at once");
    app.poll_status();
    assert!(app.fetching.is_empty(), "a third import");
    assert!(result.join("in-the-way").is_dir(), "published over");
    std::fs::remove_dir_all(&result).unwrap();
    assert!(before.is_some_and(|g| g < 53), "{before:?}");
    // A turn's end while its clone is looked at, as at taskman's start: wanted, and imported once
    // the clone is recovered.
    app.recovering.insert(id.clone(), None);
    turn(&mut app, &|| std::fs::write(outbox.join("stop"), "2").unwrap());
    assert!(!app.fetching.contains(&id));
    let found = crate::clone::Found::Ours { token: true, sealed: false };
    let seen = crate::clone::Seen {
        at_path: found,
        removing: crate::clone::Found::Absent,
        device: None,
        unmounted: None,
    };
    app.on_clone(Reply::Seen { record: id.clone(), seen, start: true });
    assert!(!app.recovering.contains_key(&id), "not recovered");
    assert!(app.fetching.contains(&id), "not imported once recovered");
    settle_until(&mut app, |app| app.fetching.is_empty());
    // An interrupt no hook says: Esc, then Claude's "Interrupted" line.
    app.tickets[i].status.state = crate::app::AgentState::Working;
    let cli = app.tickets[i].t.cli;
    app.tickets[i].status.key(cli, &key(KeyCode::Esc), || 0);
    app.tickets[i].session.as_ref().unwrap().output(b"Interrupted by user\r\n");
    let before = wanted(&app);
    app.poll_status();
    assert_eq!(wanted(&app), before + 1, "an interrupt wasn't a turn's end");
    settle_until(&mut app, |app| app.fetching.is_empty());
}

/// An import stopped at each durable write, as a kill would, and taskman started again on the
/// same state: the generation wanted is imported once, and the counter matches what came in.
#[test]
fn an_import_cut_short_is_done_once_after_a_restart() {
    use crate::clone::fetch::tests::{DIE_AT, commit_in, counter, ready};
    use crate::clone::fetch::{FETCH_LIMIT, Step, Why, size};
    use crate::clone::import::{self, State};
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
    for (k, stop) in stops.into_iter().enumerate() {
        let Some((host, repo, r, _)) = ready(&format!("restart-{k}")) else { return };
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
        std::fs::write(r.path.join("more"), format!("turn {k}")).unwrap();
        crate::clone::make::tests::git(&host, &r.path, &["add", "more"]);
        let work = commit_in(&host, &r.path, "more");
        let saved = serde_json::json!({ "clones": [&r] });
        std::fs::write(host.state.join("tickets.json"), saved.to_string()).unwrap();
        // A turn's end wanted it, and its import was killed. Each case's record has the same id,
        // and so the same files: a generation of its own.
        let g = 1 + k as u64;
        import::want(&host.state, &r.id, g).unwrap();
        DIE_AT.set(Some(stop));
        let ended =
            catch_unwind(AssertUnwindSafe(|| import::run(&host, &r, g, Why::Turn, FETCH_LIMIT)));
        assert!(ended.is_err() && DIE_AT.get().is_none(), "{stop:?}: not stopped");
        // taskman again, on the same state.
        let mut app = acme_app();
        let i = index(&app, "ENG-52");
        crate::app::test_support::sandbox_all(&mut app, 0);
        app.tickets[i].t.clone_id = Some(r.id.clone());
        app.clones.push(r.clone());
        app.poll_status();
        settle_until(&mut app, |app| app.fetching.is_empty());
        app.poll_status();
        assert!(app.fetching.is_empty(), "{stop:?}: imported again");
        let p = import::published(&host.state, &r.id).unwrap();
        let got = (p.g, p.state, p.commit.as_deref());
        assert_eq!(got, (g, State::Fetched, Some(&*work)), "{stop:?}");
        let tried = app.imports[&r.id].tried;
        assert_eq!(tried, if stop == Step::Published { 0 } else { g }, "{stop:?}");
        assert_eq!(counter(&host, &r) - counted, size(&objects).unwrap().0 - before, "{stop:?}");
    }
}

/// Waits for the import under way to answer: a bounded wait, as one started again at each
/// answer would never end.
fn imported(app: &mut App) {
    for _ in 0..20 {
        if app.fetching.is_empty() {
            return;
        }
        settle(app);
    }
    panic!("an import ran again at each answer");
}

/// A real clone of a scratch project for ENG-52, with a commit of its session's to import, its
/// record saved and the App's. The poll's turns' ends come from its outbox's Stop counter.
fn real_clone(name: &str) -> Option<(App, usize, crate::jail::Host, PathBuf, Record, String)> {
    let (host, repo, r, _) = crate::clone::fetch::tests::ready(name)?;
    std::fs::write(r.path.join("work"), name).unwrap();
    crate::clone::make::tests::git(&host, &r.path, &["add", "work"]);
    let work = crate::clone::fetch::tests::commit_in(&host, &r.path, "work");
    let saved = serde_json::json!({ "clones": [&r] });
    std::fs::write(host.state.join("tickets.json"), saved.to_string()).unwrap();
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let i = index(&app, "ENG-52");
    crate::app::test_support::sandbox_all(&mut app, 0);
    app.tickets[i].t.clone_id = Some(r.id.clone());
    app.clones.push(r.clone());
    let _ = attach(&mut app, "ENG-52", "");
    app.tickets[i].launch = Some("41-7".into());
    let outbox = crate::clone::outbox(&store::state_dir(), &r.id);
    std::fs::create_dir_all(&outbox).unwrap();
    let done = crate::status_file::Record {
        state: crate::status_file::HookState::Done,
        ..Default::default()
    };
    crate::outbox::publish(&outbox, &done, false).unwrap();
    Some((app, i, host, repo, r, work))
}

/// Ends a turn of ticket `i`'s session, as its hook would: its Stop counter at `stop`, and a poll.
fn turn_ends(app: &mut App, r: &Record, stop: u64) {
    let outbox = crate::clone::outbox(&store::state_dir(), &r.id);
    std::fs::write(outbox.join("stop"), stop.to_string()).unwrap();
    stamped(&outbox, "state", stop);
    app.poll_status();
}

/// One turn's end, whose import fails once (its lock not taken): tried again once its wait is up,
/// not at each poll, and imported with no other turn. The failure shows meanwhile.
#[test]
fn an_import_that_fails_is_tried_again() {
    use crate::clone::import::{self, State};
    let Some((mut app, i, host, _, r, work)) = real_clone("retry-lock") else { return };
    let id = r.id.clone();
    import::want(&store::state_dir(), &id, 6).unwrap();
    crate::clone::fetch::tests::fail_lock(&host, &id);
    turn_ends(&mut app, &r, 1);
    assert!(app.fetching.contains(&id), "the turn's end imported nothing");
    imported(&mut app);
    assert_eq!(app.imports[&id].wanted, 7);
    assert_eq!(app.imports[&id].retry.as_ref().map(|r| r.g), Some(7));
    let note = app.tickets[i].fetch_note.clone().map(|n| n.1).unwrap_or_default();
    assert!(note.contains("couldn't lock") && note.ends_with("it's tried again"), "{note}");
    assert!(toast(&app).is_some_and(|t| t.contains("it's tried again")), "{:?}", toast(&app));
    assert_eq!(import::published(&store::state_dir(), &id), None);
    // Not before its wait is up.
    app.poll_status();
    assert!(app.fetching.is_empty(), "tried again at once");
    // Its wait up, with no other turn's end.
    app.imports.get_mut(&id).unwrap().retry.as_mut().unwrap().next = std::time::Instant::now();
    app.poll_status();
    assert!(app.fetching.contains(&id), "not tried again");
    imported(&mut app);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state, p.commit.as_deref()), (7, State::Fetched, Some(&*work)));
    assert_eq!(app.imports[&id].wanted, 7);
    assert!(app.imports[&id].retry.is_none() && app.tickets[i].fetch_note.is_none());
}

/// An outcome written but whose folder couldn't be synced isn't counted as published, though
/// its file is there: tried again for the same generation, which makes it last.
#[test]
fn an_outcome_that_may_not_last_is_published_by_its_next_try() {
    use crate::clone::import::{self, State};
    let Some((mut app, i, _, _, r, work)) = real_clone("retry-unsure") else { return };
    let id = r.id.clone();
    import::want(&store::state_dir(), &id, 6).unwrap();
    let result = import::result_path(&store::state_dir(), &id);
    crate::store::FAIL_DIR_SYNC_AT.lock().unwrap().push(result.clone());
    turn_ends(&mut app, &r, 1);
    imported(&mut app);
    assert!(!crate::store::FAIL_DIR_SYNC_AT.lock().unwrap().contains(&result), "not written");
    assert_eq!(import::published(&store::state_dir(), &id).map(|p| p.g), Some(7));
    assert_eq!(app.imports[&id].published, 0, "counted a result that may not last");
    assert_eq!(app.imports[&id].retry.as_ref().map(|r| r.g), Some(7));
    // A poll that reads its file again counts it no more.
    app.imports.get_mut(&id).unwrap().stamps = None;
    app.poll_status();
    assert_eq!(app.imports[&id].published, 0, "counted a result that may not last");
    let note = app.tickets[i].fetch_note.clone().map(|n| n.1).unwrap_or_default();
    assert!(note.contains("couldn't be synced"), "{note}");
    app.imports.get_mut(&id).unwrap().retry.as_mut().unwrap().next = std::time::Instant::now();
    app.poll_status();
    assert!(app.fetching.contains(&id), "not tried again");
    imported(&mut app);
    assert_eq!(app.imports[&id].published, 7);
    assert!(app.imports[&id].retry.is_none() && app.tickets[i].fetch_note.is_none());
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state, p.commit.as_deref()), (7, State::Fetched, Some(&*work)));
}

/// Each try of an import waits twice as long as the last, from the first wait, up to a bound.
#[test]
fn an_imports_tries_wait_longer_up_to_a_bound() {
    use crate::app::clones::{RETRY_FIRST, RETRY_MOST, retry_wait};
    let waits: Vec<u64> = (1..=9).map(|n| retry_wait(RETRY_FIRST, n).as_secs()).collect();
    assert_eq!(waits, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
    assert_eq!(retry_wait(RETRY_FIRST, u32::MAX), RETRY_MOST);
    assert_eq!(retry_wait(Duration::ZERO, 3), Duration::ZERO);
}

/// Waits for Closing record `id` to be kept and closed off: a bounded wait, as a close tried again
/// at each answer would never end.
fn kept(app: &mut App, id: &str) {
    for _ in 0..20 {
        if record(app, id).is_some_and(|r| r.stage == Stage::Kept && r.sealed) {
            return;
        }
        settle(app);
    }
    panic!("not kept: {:?}", record(app, id));
}

/// Waits until ticket `i`'s stopped session's CLI is gone: its clone's close doesn't go on before
/// (`advance_closes`), and a test that calls that once gets no message to wait for.
fn gone(app: &mut App, i: usize) {
    if let Some(reaper) = app.tickets[i].take_reaper() {
        reaper.wait();
    }
}

/// The mode of the folder at `path`.
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// The commit `rev` is at in `repo`.
fn at(repo: &Path, rev: &str) -> String {
    let o = crate::clone::tests::isolated_git()
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().into()
}

/// Closing a ticket mid-turn: once its session's CLI is gone, and not before, its work is fetched
/// a last time, for a generation of the close's own, then its clone is Kept, closed off, with
/// what wasn't committed in it as it was (changed, staged and untracked files). Said with its
/// path, and listed in its project's settings.
#[test]
fn a_close_mid_turn_brings_its_commits_and_keeps_its_files() {
    use crate::clone::fetch::tests::commit_in;
    use crate::clone::import::{self, State};
    use crate::clone::make::tests::git;
    let Some((mut app, i, host, repo, r, _)) = real_clone("close-mid-turn") else { return };
    let id = r.id.clone();
    // Mid-turn: a commit no turn's end saw, and files that aren't committed.
    std::fs::write(r.path.join("late"), "late").unwrap();
    git(&host, &r.path, &["add", "late"]);
    let late = commit_in(&host, &r.path, "late");
    std::fs::write(r.path.join("work"), "changed").unwrap();
    std::fs::write(r.path.join("staged"), "staged").unwrap();
    git(&host, &r.path, &["add", "staged"]);
    std::fs::write(r.path.join("untracked"), "untracked").unwrap();
    app.close_at(i).unwrap();
    assert_eq!(saved().clones[0].stage, Stage::Closing);
    // Its CLI on its way out.
    let (gone, reaped) = std::sync::mpsc::channel::<()>();
    let owner = (r.owner.repo.clone(), r.owner.key.clone());
    app.keep_reaper(owner, Some(crate::session::Reaper::until(reaped)));
    app.advance_closes();
    assert!(app.fetching.is_empty(), "imported before its session's CLI was gone");
    drop(gone);
    let (_, reaper) = app.reapers.pop().unwrap();
    reaper.wait();
    app.advance_closes();
    assert!(app.fetching.contains(&id), "the close imported nothing");
    kept(&mut app, &id);
    assert_eq!(saved().clones[0].stage, Stage::Kept);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state, p.commit.as_deref()), (1, State::Fetched, Some(&*late)));
    assert_eq!(at(&repo, &r.branch), late);
    let path = crate::untrusted::path(&r.path);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains(&format!("kept at {path}")) && said.contains("chmod"), "{said}");
    // Beside the command that deletes it: what the fetch didn't bring.
    let only = "Uncommitted files, stashes and other branches are only in the clone. It's closed";
    assert!(said.contains(only), "{said}");
    let listed = app.closed_clones(&r.owner.repo).unwrap_or_default();
    assert!(listed.contains("Kept clones, closed off") && listed.contains(&path), "{listed}");
    assert_eq!(mode_of(&r.path), 0, "not closed off");
    mode(&r.path, 0o700);
    let file = |name: &str| std::fs::read_to_string(r.path.join(name)).unwrap();
    assert_eq!(
        [file("work"), file("staged"), file("untracked")],
        ["changed", "staged", "untracked"]
    );
    // Nothing more is fetched for it.
    app.poll_status();
    assert!(app.fetching.is_empty());
}

/// Closing a ticket whose session switched its clone to another branch and committed there: the
/// ticket's branch is fetched and the clone kept, and the toast says the session left it, never
/// only that its work is on the branch.
#[test]
fn a_close_says_when_its_session_left_its_branch() {
    use crate::clone::fetch::tests::commit_in;
    use crate::clone::import::{self, On, State};
    use crate::clone::make::tests::git;
    let Some((mut app, i, host, repo, r, work)) = real_clone("close-left") else { return };
    let id = r.id.clone();
    git(&host, &r.path, &["switch", "-q", "-c", "feature/x"]);
    commit_in(&host, &r.path, "elsewhere");
    app.close_at(i).unwrap();
    app.advance_closes();
    kept(&mut app, &id);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.state, p.commit.as_deref()), (State::Fetched, Some(&*work)));
    assert_eq!(p.on, Some(On::Branch("feature/x".into())));
    assert_eq!(at(&repo, &r.branch), work);
    let said = toast(&app).unwrap_or_default();
    let left = format!("its work on {} is fetched, but its clone is on feature/x", r.branch);
    assert!(said.contains(&left), "{said}");
}

/// A ticket restarted normally while its session was off its branch: the worktree made next says
/// what the last fetch left in the clone, and where that is.
#[test]
fn a_worktree_hears_what_a_session_off_its_branch_left() {
    use crate::clone::make::tests::git;
    let Some((mut app, i, host, _, r, _)) = real_clone("switch-left") else { return };
    // Its record's owner, whose worktree hears it.
    (app.tickets[i].t.repo, app.projects[0].repo) = (r.owner.repo.clone(), r.owner.repo.clone());
    git(&host, &r.path, &["switch", "-q", "-c", "feature/x"]);
    app.tickets[i].fetch_note = Some((crate::app::Fetch::OffBranch, "it's on feature/x".into()));
    app.select(i);
    prefix(&mut app, KeyCode::Char('S'));
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.says.iter().any(|s| s.contains("At its last fetch: it's on feature/x")));
    app.on_key(key(KeyCode::Enter));
    assert!(!app.tickets[i].t.sandboxed && app.tickets[i].fetch_note.is_none());
    gone(&mut app, i);
    app.advance_closes();
    kept(&mut app, &r.id);
    let pending = app.tickets[i].t.pending_worktree.as_ref().expect("no worktree to make");
    let left = pending.left.clone().unwrap_or_default();
    assert!(left.contains("its clone is on feature/x"), "{left}");
    assert!(left.contains(&format!("kept at {}", r.path.display())), "{left}");
}

/// A branch the user moved while its ticket waited for their look is theirs from then on: the
/// worktree is made on it as it is, and a clone made back on it doesn't take it over.
#[test]
fn a_branch_the_user_moved_between_switches_stays_theirs() {
    if no_jail() {
        return;
    }
    let (mut app, i, repo, r) = ready("moved");
    lay_out(&mut app, 120, 40);
    app.select(i);
    app.tickets[i].status.state = AgentState::Idle;
    prefix(&mut app, KeyCode::Char('S'));
    app.on_key(key(KeyCode::Enter));
    gone(&mut app, i);
    app.advance_closes();
    kept(&mut app, &r.id);
    let b = &r.branch;
    let set = r.reference("set");
    assert_eq!(at(&repo, b), at(&repo, &set), "the branch wasn't taskman's to begin with");
    sh(
        &repo,
        &format!("git update-ref refs/heads/{b} $(git commit-tree -p {b} -m mine {b}^{{tree}})"),
    );
    let mine = at(&repo, b);
    assert_ne!(mine, at(&repo, &set));
    draw(&mut app, 120, 40);
    app.on_key(key(KeyCode::Enter));
    app.resume_worktrees();
    settle_until(&mut app, |app| !app.tickets[i].creating);
    let t = &app.tickets[i].t;
    assert!(t.created_worktree && t.branch.as_ref() == Some(b), "{:?}", toast(&app));
    assert!(!t.branch_is_ours(), "taken for taskman's");
    prefix(&mut app, KeyCode::Char('S'));
    settle_until(&mut app, |app| matches!(&app.mode, Mode::ConfirmSwitch(a) if a.check.is_some()));
    app.on_key(key(KeyCode::Enter));
    settle_until(&mut app, |app| !app.tickets[i].switching);
    app.resume_worktrees();
    let again = made(&mut app, i);
    assert!(again.id != r.id && again.branch == *b && !again.adopted, "{again:?}");
    let set = again.reference("set");
    assert!(!refs(&repo).contains(&set), "its imports would move the user's branch");
    assert_eq!(at(&repo, b), mine);
}

/// Closing a ticket whose session renamed its branch away: there's nothing to fetch and no try
/// would find it, so the close ends at once, Kept, saying why, rather than being tried again.
#[test]
fn a_close_whose_branch_is_gone_ends_kept() {
    use crate::clone::import::{self, State};
    use crate::clone::make::tests::git;
    let Some((mut app, i, host, _, r, _)) = real_clone("close-gone") else { return };
    let id = r.id.clone();
    git(&host, &r.path, &["branch", "-m", "renamed"]);
    app.close_at(i).unwrap();
    app.advance_closes();
    kept(&mut app, &id);
    assert!(app.imports.get(&id).is_none_or(|i| i.close.is_none()), "still closing");
    assert_eq!(saved().clones[0].stage, Stage::Kept);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.state, p.commit), (State::Kept, None));
    let said = toast(&app).unwrap_or_default();
    let gone = format!("has no branch {} any more: it's on renamed", r.branch);
    assert!(said.contains(&gone) && said.contains("stays in the clone"), "{said}");
    assert!(!said.contains("still closing"), "{said}");
    // Its last work is only in the clone, which deleting the project says.
    let forgotten = app.forgotten_clones(&r.owner.repo);
    assert!(forgotten.iter().any(|f| f.contains("last work wasn't fetched")), "{forgotten:?}");
}

/// A close that found its branch gone, whose Kept can't be saved, stays Closing, and says so
/// without claiming its work was fetched: deleting the project counts it as not fetched.
#[test]
fn a_close_whose_branch_is_gone_and_cant_be_saved_says_nothing_was_fetched() {
    use crate::clone::import::{Published, Ran, State, VERSION};
    if skipped_as_root() {
        return;
    }
    let (mut app, i) = sandboxed_eng_52();
    let id = app.tickets[i].t.clone_id.clone().unwrap();
    let r = app.clones.iter().position(|r| r.id == id).unwrap();
    app.clones[r].stage = Stage::Closing;
    app.imports.entry(id.clone()).or_default().close.get_or_insert_default().g = 1;
    let state = store::state_dir();
    std::fs::create_dir_all(&state).unwrap();
    app.save();
    let why = "its clone has no branch eng-52 any more, so nothing more was fetched".to_string();
    let (commit, on, dropped) = (None, None, false);
    let p = Published { v: VERSION, g: 1, at: 0, state: State::Kept, why, commit, on, dropped };
    let closed = shut(&state);
    app.on_clone(Reply::Imported { record: id.clone(), g: 1, ran: Ran::Published(p) });
    drop(closed);
    assert_eq!(app.clones[r].stage, Stage::Closing);
    let why = app.close_why(&id).unwrap_or_default().to_string();
    assert!(why.starts_with("its branch is gone from its clone, but couldn't save"), "{why}");
    assert!(!why.contains("work was fetched"), "{why}");
    let forgotten = app.forgotten_clones(&app.clones[r].owner.repo.clone());
    assert!(forgotten.iter().any(|f| f.contains("last work wasn't fetched")), "{forgotten:?}");
    // A worktree waiting for that fetch says why it hasn't come, for as long as it waits.
    let t = &mut app.tickets[i].t;
    (t.sandboxed, t.clone_id) = (false, None);
    t.pending_worktree = Some(store::PendingWorktree::default());
    app.tickets[i].creating = false;
    app.select(i);
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("The last try failed: its branch is gone from its clone"), "{screen}");
}

/// An import under way as the ticket closes publishes its own generation, fetched, and the close
/// doesn't count it: its own, for a generation begun after, is what keeps the clone.
#[test]
fn a_close_counts_only_its_own_import() {
    use crate::clone::import::{self, Ran, State};
    let Some((mut app, i, _, _, r, work)) = real_clone("close-in-flight") else { return };
    let id = r.id.clone();
    turn_ends(&mut app, &r, 1);
    assert!(app.fetching.contains(&id), "the turn's end imported nothing");
    // Its answer, not yet applied as the ticket closes.
    let answer = loop {
        match next(&mut app) {
            m @ Msg::Clone(Reply::Imported { .. }) => break m,
            m => apply(&mut app, m),
        }
    };
    let Msg::Clone(Reply::Imported { g: 1, ran: Ran::Published(p), .. }) = &answer else {
        panic!("not the turn's import");
    };
    assert_eq!(p.state, State::Fetched);
    app.close_at(i).unwrap();
    apply(&mut app, answer);
    assert_eq!(app.imports[&id].close.as_ref().map(|c| c.g), Some(2), "the close didn't begin");
    assert_eq!(record(&app, &id).unwrap().stage, Stage::Closing, "counted another's import");
    kept(&mut app, &id);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state, p.commit.as_deref()), (2, State::Fetched, Some(&*work)));
}

/// A close after a turn's import failed: the turn's retry goes, and the close imports for its
/// own generation. A close whose import brings nothing stays Closing, says why, and is tried
/// again once its wait is up, not before: for another generation when nothing came across, the
/// same one when its lock wasn't taken.
#[test]
fn a_close_after_a_failed_fetch_is_tried_again() {
    use crate::clone::import::{self, State};
    let Some((mut app, i, host, _, r, work)) = real_clone("close-retry") else { return };
    let id = r.id.clone();
    crate::clone::fetch::tests::fail_lock(&host, &id);
    turn_ends(&mut app, &r, 1);
    imported(&mut app);
    assert_eq!(app.imports[&id].retry.as_ref().map(|r| r.g), Some(1));
    // The clone's branch at a commit git's check refuses: nothing comes across.
    let branch = format!("refs/heads/{}", r.branch);
    sh(
        &r.path,
        &format!(
            "c=$(printf 'tree %s\\nauthor t <t@e> 1 +99999999\\n\
             committer t <t@e> 1 +0000\\n\\nx\\n' $(git rev-parse 'HEAD^{{tree}}') \
             | git hash-object -t commit --literally -w --stdin) && git update-ref {branch} $c"
        ),
    );
    app.close_at(i).unwrap();
    app.advance_closes();
    assert!(app.imports[&id].retry.is_none(), "the turn's retry is still there");
    imported(&mut app);
    let close = app.imports[&id].close.as_ref().unwrap();
    assert_eq!(close.g, 2);
    let why = close.why.clone().expect("no why");
    assert_eq!(record(&app, &id).unwrap().stage, Stage::Closing);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state), (2, State::None));
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("still closing") && said.ends_with("it's tried again"), "{said}");
    let listed = app.closed_clones(&r.owner.repo).unwrap_or_default();
    assert!(listed.contains("still closing") && listed.contains(&why), "{listed}");
    // Not before its wait is up.
    app.poll_status();
    assert!(app.fetching.is_empty(), "tried again at once");
    // Its wait up, its branch put back, and its lock failing: another generation, which brings
    // nothing.
    sh(&r.path, &format!("git update-ref {branch} {work}"));
    crate::clone::fetch::tests::fail_lock(&host, &id);
    app.imports.get_mut(&id).unwrap().close.as_mut().unwrap().next = None;
    app.poll_status();
    assert!(app.fetching.contains(&id), "not tried again");
    imported(&mut app);
    assert_eq!(app.imports[&id].close.as_ref().map(|c| c.g), Some(3));
    assert_eq!(record(&app, &id).unwrap().stage, Stage::Closing);
    // Then the same generation, which does.
    app.imports.get_mut(&id).unwrap().close.as_mut().unwrap().next = None;
    app.poll_status();
    kept(&mut app, &id);
    let p = import::published(&store::state_dir(), &id).unwrap();
    assert_eq!((p.g, p.state, p.commit.as_deref()), (3, State::Fetched, Some(&*work)));
}

/// taskman stopped part-way through a close's import, at each durable step: the next start goes
/// on with the close, for a generation above the one cut short, and the clone is kept, its work
/// fetched once.
#[test]
fn a_close_cut_short_goes_on_after_a_restart() {
    use crate::clone::fetch::tests::{DIE_AT, counter, ready};
    use crate::clone::fetch::{FETCH_LIMIT, Step, Why, size};
    use crate::clone::import::{self, State};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    for (k, stop) in [Step::Moved, Step::Imported, Step::Published].into_iter().enumerate() {
        let Some((host, repo, mut r, _)) = ready(&format!("close-restart-{k}")) else { return };
        r.stage = Stage::Closing;
        let objects = crate::git::project_folders(&repo).unwrap().common.join("objects");
        let (before, counted) = (size(&objects).unwrap().0, counter(&host, &r));
        let work = crate::clone::fetch::tests::commit_in(&host, &r.path, "work");
        let saved = serde_json::json!({ "clones": [&r] });
        std::fs::write(host.state.join("tickets.json"), saved.to_string()).unwrap();
        let g = 1 + k as u64;
        import::want(&host.state, &r.id, g).unwrap();
        DIE_AT.set(Some(stop));
        let ended =
            catch_unwind(AssertUnwindSafe(|| import::run(&host, &r, g, Why::Closing, FETCH_LIMIT)));
        assert!(ended.is_err() && DIE_AT.get().is_none(), "{stop:?}: not stopped");
        // taskman again, on the same state, with no ticket for it.
        let mut app = acme_app();
        app.clones.push(r.clone());
        app.save();
        recover(&mut app);
        kept(&mut app, &r.id);
        let p = import::published(&host.state, &r.id).unwrap();
        let got = (p.g, p.state, p.commit.as_deref());
        assert_eq!(got, (g + 1, State::Fetched, Some(&*work)), "{stop:?}");
        assert_eq!(saved_clones_stage(&r.id), Some(Stage::Kept), "{stop:?}");
        assert_eq!(counter(&host, &r) - counted, size(&objects).unwrap().0 - before, "{stop:?}");
        mode(&r.path, 0o700);
    }
}

/// Record `id`'s stage as saved.
fn saved_clones_stage(id: &str) -> Option<Stage> {
    saved().clones.iter().find(|r| r.id == id).map(|r| r.stage)
}

/// ctrl+a F opens the folder the kept clones are in, naming them; with none kept, it says so.
/// Deleting the project lets its kept clones go, their folders left as they are, and says where.
#[test]
fn a_kept_clone_is_opened_and_let_go_with_its_project() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    let opened = browser(&mut app);
    prefix(&mut app, KeyCode::Char('F'));
    assert_eq!(toast(&app), Some("No clones are kept"));
    app.close_at(i).unwrap();
    app.advance_closes();
    kept(&mut app, &r.id);
    prefix(&mut app, KeyCode::Char('F'));
    let folder = r.path.parent().unwrap().to_string_lossy().into_owned();
    assert_eq!(*opened.lock().unwrap(), [folder]);
    let path = crate::untrusted::path(&r.path);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains(&path) && said.contains("chmod"), "{said}");
    // Without its outcome, nothing proves its work came: said as not fetched.
    let result = crate::clone::import::result_path(&store::state_dir(), &r.id);
    let outcome = std::fs::read(&result).unwrap();
    std::fs::remove_file(&result).unwrap();
    let forgotten = app.forgotten_clones(&r.owner.repo);
    assert!(forgotten[0].starts_with("ENG-5's last work wasn't fetched"), "{forgotten:?}");
    std::fs::write(&result, outcome).unwrap();
    let p = app.projects.len() - 1;
    app.mode = Mode::ConfirmDeleteProject(p);
    let asked = draw(&mut app, 200, 24);
    assert!(asked.contains("ENG-5's clone stays at"), "{asked}");
    app.delete_project(p);
    assert_eq!(app.projects.len(), p, "not deleted");
    assert!(app.clones.is_empty() && saved().clones.is_empty());
    let said = deleted(&mut app);
    let stays = format!("Deleted project web: ENG-5's clone stays at {path}, closed off. It's");
    assert!(said.starts_with(&stays), "{said}");
    assert_eq!(mode_of(&r.path), 0, "not closed off");
}

/// A project whose ticket's clone is still closing isn't deleted, saying why; once its close has
/// failed, which may never stop (its repository gone, say), the project is, and the clone is let
/// go, closed off.
#[test]
fn a_project_waits_for_a_close_unless_it_fails() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    app.close_at(i).unwrap();
    let p = app.projects.len() - 1;
    app.delete_project(p);
    assert_eq!(app.projects.len(), p + 1);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("ENG-5's clone is still closing"), "{said}");
    let lock = store::state_dir().join("clones").join(format!("{}.lock", r.id));
    crate::clone::fetch::tests::LOCK_FAILS.lock().unwrap().push(lock);
    app.advance_closes();
    imported(&mut app);
    assert!(app.close_why(&r.id).is_some(), "its close didn't fail");
    // Its dialog names what's lost, and the toast says it again once the folder is closed off.
    let path = crate::untrusted::path(&r.path);
    let lost = format!("ENG-5's last work wasn't fetched; its clone stays at {path}, closed off");
    assert_eq!(app.forgotten_clones(&app.projects[p].repo.clone()), std::slice::from_ref(&lost));
    app.mode = Mode::ConfirmDeleteProject(p);
    let asked = draw(&mut app, 200, 24);
    assert!(asked.contains("ENG-5's last work wasn't fetched"), "{asked}");
    app.delete_project(p);
    assert_eq!(app.projects.len(), p, "not deleted");
    assert!(app.clones.is_empty() && saved().clones.is_empty());
    let said = deleted(&mut app);
    assert!(said.starts_with(&format!("Deleted project web: {lost}. It's")), "{said}");
    assert_eq!(mode_of(&r.path), 0, "not closed off");
}

/// What's said once a project's clones are let go, on a worker (`let_go`): a bounded wait.
fn deleted(app: &mut App) -> String {
    for _ in 0..20 {
        let said = app.toast_log.iter().map(|l| &l.msg).find(|m| m.starts_with("Deleted project"));
        if let Some(said) = said {
            return said.clone();
        }
        settle(app);
    }
    panic!("nothing said of the project's clones");
}

/// Waits for the looks under way to be done: a bounded wait, as a look started again at each
/// answer would never end.
fn looked(app: &mut App) {
    for _ in 0..20 {
        if app.recovering.is_empty() {
            return;
        }
        settle(app);
    }
    panic!("looked at again at each answer");
}

/// A kept clone whose folder the user deleted, as they were told they may, is forgotten at the
/// next look, so its ticket can be added again; one that can't be looked at, or whose repository
/// is gone too, as on a drive that isn't mounted, is kept, unsaid.
#[test]
fn a_kept_clone_deleted_by_hand_is_forgotten() {
    if no_jail() || skipped_as_root() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    app.close_at(i).unwrap();
    app.advance_closes();
    kept(&mut app, &r.id);
    let said = toast(&app).map(str::to_string);
    // Its parent can't be read: kept, and nothing said.
    let parent = r.path.parent().unwrap().to_path_buf();
    mode(&parent, 0);
    app.kept_looked = None;
    app.poll_status();
    assert!(app.recovering.contains_key(&r.id), "not looked at");
    looked(&mut app);
    mode(&parent, 0o700);
    assert!(record(&app, &r.id).is_some(), "forgotten when it couldn't be looked at");
    assert_eq!(toast(&app).map(str::to_string), said);
    // Not looked at again before a minute is up.
    sh(&parent, &format!("chmod -R u+rwx {0} && rm -rf {0}", r.path.display()));
    app.poll_status();
    assert!(app.recovering.is_empty(), "looked at again at once");
    // Its repository gone too, as when the drive they're both on isn't mounted: kept, unsaid.
    let repo = r.owner.repo.clone();
    let aside = repo.with_extension("aside");
    std::fs::rename(&repo, &aside).unwrap();
    app.kept_looked = None;
    app.poll_status();
    looked(&mut app);
    std::fs::rename(&aside, &repo).unwrap();
    assert!(record(&app, &r.id).is_some(), "forgotten with its repository gone");
    assert_eq!(toast(&app).map(str::to_string), said);
    app.kept_looked = None;
    app.poll_status();
    assert!(app.recovering.contains_key(&r.id), "not looked at");
    looked(&mut app);
    assert!(record(&app, &r.id).is_none() && saved().clones.is_empty(), "not forgotten");
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("is gone, so it's forgotten; ENG-5 can be added again"), "{said}");
    assert_eq!(app.closed_clones(&r.owner.repo), None);
}

/// A ticket added again while its clone closes takes its old CLI's reaper over: the close waits
/// for that one too before its final import.
#[test]
fn a_close_waits_for_a_reaper_its_ticket_took_back() {
    if no_jail() {
        return;
    }
    let (mut app, i, _, r) = ready("web");
    let p = app.projects.len() - 1;
    app.close_at(i).unwrap();
    let (gone, reaped) = std::sync::mpsc::channel::<()>();
    let owner = (r.owner.repo.clone(), r.owner.key.clone());
    app.keep_reaper(owner, Some(crate::session::Reaper::until(reaped)));
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    let again = app.sel;
    assert!(app.reapers.is_empty() && app.tickets[again].reaping(), "not taken over");
    // Its own clone is refused, as the closing one still holds the folder and branch.
    settle_until(&mut app, |app| !app.tickets[again].creating);
    app.advance_closes();
    assert!(app.fetching.is_empty(), "imported before the old CLI was gone");
    drop(gone);
    let reaper = app.tickets[again].reaper.take().unwrap();
    reaper.wait();
    app.advance_closes();
    assert!(app.fetching.contains(&r.id), "the close imported nothing");
    kept(&mut app, &r.id);
}

/// One clone record taskman can't use (its token isn't one it makes) affects only its own
/// ticket: the state still opens, and its other tickets are used and saved as ever. The record is
/// written back unchanged through each save and read again, and taskman says so as it starts. Its
/// folder is still kept from an ordinary session, and its ticket's clone is neither made nor
/// closed. A record whose folder isn't a full path still refuses the state, as which folders to
/// keep sessions out of can't be told.
#[test]
fn a_clone_record_taskman_cant_use_affects_only_its_ticket() {
    let mut app = acme_app();
    let i = index(&app, "ENG-52");
    let clone = store::scratch::dir().join("clones/ENG-52");
    std::fs::create_dir_all(clone.join("src")).unwrap();
    let mut r = crate::clone::tests::record(Stage::Ready);
    (r.path, r.real) = (clone.clone(), std::fs::canonicalize(&clone).unwrap());
    (r.owner.repo, r.owner.key) = (app.tickets[i].t.repo.clone(), "ENG-52".into());
    (app.tickets[i].t.clone_id, app.tickets[i].t.cwd) = (Some(r.id.clone()), clone.clone());
    app.try_save().unwrap();
    let file = store::state_dir().join("tickets.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let mut held = serde_json::to_value(&r).unwrap();
    held["token"] = "not-one-of-ours".into();
    state["clones"] = serde_json::json!([held]);
    std::fs::write(&file, state.to_string()).unwrap();

    let mut app = offline(store::load().expect("one record refused the whole state"));
    lay_out(&mut app, 80, 24);
    assert!(app.clones.is_empty() && app.held.len() == 1);
    app.recover_clones();
    let said = toast(&app).unwrap_or_default().to_string();
    assert!(said.contains("ENG-52: its sandboxed clone's record in tickets.json can't be used"));
    assert!(said.contains("its id or token isn't one taskman makes"), "{said}");
    // Its folder is still a clone's to an ordinary session.
    let o = index(&app, "ENG-70");
    app.tickets[o].t.cwd = clone.join("src");
    (app.tickets[o].end, app.tickets[o].status.state) = (None, AgentState::NotStarted);
    app.select(o);
    app.ensure_selected_session();
    let Some(End::StartFailed(why)) = &app.tickets[o].end else { panic!("started in a clone") };
    assert!(why.contains("is ENG-52's sandboxed clone"), "{why}");
    // Nothing that needs its identity is done.
    let i = index(&app, "ENG-52");
    let busy = app.clone_busy(i).expect("closed a clone taskman leaves alone");
    assert!(busy.contains("can't be used"), "{busy}");
    let p = app.project_of(&app.tickets[i].t).unwrap();
    app.create_clone(p, i);
    assert!(!app.tickets[i].creating, "made a clone for a record it can't use");
    let refused = app.tickets[i].t.pending_worktree.as_ref().and_then(|w| w.error.clone());
    assert!(refused.is_some_and(|e| e.contains("can't be used")));
    // An ordinary change saves, and the record is written back as it was, again and again.
    app.tickets[o].t.cwd = app.tickets[o].t.repo.clone();
    app.tickets[o].t.session_id = Some("sid-70".into());
    app.try_save().unwrap();
    for _ in 0..2 {
        let saved = store::load().unwrap();
        assert_eq!(saved.tickets[o].session_id.as_deref(), Some("sid-70"));
        assert!(saved.clones.ok.is_empty());
        assert_eq!(saved.clones.held.iter().map(|h| &h.raw).collect::<Vec<_>>(), [&held]);
        offline(saved).try_save().unwrap();
    }
    // A folder that isn't a full path: then nothing opens.
    held["path"] = "clones/ENG-52".into();
    state["clones"] = serde_json::json!([held]);
    std::fs::write(&file, state.to_string()).unwrap();
    assert!(store::load().unwrap_err().contains("isn't a full path"));
}

/// `prefix S` both ways on a sandboxed ticket. Restarted normally, its clone closes as a closed
/// ticket's does, and its worktree waits for that: it's made on the clone's branch once the
/// clone's work is fetched there and the user has said yes to it, beside the kept clone, which has
/// the project's folder. Nothing the session committed runs before that yes, a script the
/// repository's hooks call in a new worktree included.
/// Restarted sandboxed again, its worktree goes, its branch kept, and its new clone takes over
/// that branch, which taskman made for the worktree: its `set` ref is put at its tip, so imports
/// move it.
#[test]
fn a_ticket_switches_from_its_clone_to_a_worktree_and_back() {
    use crate::clone::fetch::tests::commit_in;
    use crate::clone::make::tests::{git, host};
    if no_jail() {
        return;
    }
    let (mut app, i, repo, r) = ready("switch");
    lay_out(&mut app, 120, 40);
    let host = host();
    // The user's hook sets up a new worktree with the repository's script, which the session plants
    // its own code in.
    let ran = repo.with_file_name("ran-outside");
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\n[ ! -f setup.sh ] || sh ./setup.sh\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(r.path.join("setup.sh"), format!("touch '{}'\n", ran.display())).unwrap();
    git(&host, &r.path, &["add", "setup.sh"]);
    let work = commit_in(&host, &r.path, "work");
    app.select(i);
    // Its session ran, and was idle.
    app.tickets[i].status.state = AgentState::Idle;
    prefix(&mut app, KeyCode::Char('S'));
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(!ask.sandboxed && ask.says.iter().any(|l| l.contains("kept at")), "{:?}", ask.says);
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(!t.sandboxed && t.clone_id.is_none() && t.cwd == repo);
    assert_eq!(t.pending_worktree.as_ref().unwrap().branch.as_deref(), Some(&*r.branch));
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Closing);
    // The worktree waits for the clone's last fetch.
    app.resume_worktrees();
    assert!(!app.tickets[i].creating, "made before the clone's work came");
    let screen = draw(&mut app, 200, 40);
    assert!(screen.contains("pressed Enter, its worktree is made and the Claude"), "{screen}");
    for _ in 0..20 {
        app.advance_closes();
        if record(&app, &r.id).is_some_and(|r| r.stage == Stage::Kept && r.sealed) {
            break;
        }
        settle(&mut app);
    }
    assert_eq!(record(&app, &r.id).unwrap().stage, Stage::Kept);
    assert_eq!(at(&repo, &r.branch), work);
    assert!(
        app.toast_log
            .iter()
            .any(|l| l.msg.contains("kept at") && l.msg.contains("waits for Enter")),
        "{:?}",
        toast(&app)
    );
    // Nor made before the user has said yes, which their pane asks for: not at an Enter ahead of
    // it, nor after a restart of taskman, as the hold is saved.
    app.resume_worktrees();
    app.on_key(key(KeyCode::Enter));
    app.resume_worktrees();
    assert!(!app.tickets[i].creating && !ran.exists(), "made before the user said yes");
    assert!(saved().tickets[0].pending_worktree.as_ref().unwrap().review);
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains(&format!("waits for you to look at {}", r.branch)), "{screen}");
    assert!(screen.contains("outside the sandbox"), "{screen}");
    assert!(screen.contains("press Enter to make its worktree and start it"), "{screen}");
    assert!(!app.tickets[i].creating && !ran.exists());
    app.on_key(key(KeyCode::Enter));
    app.resume_worktrees();
    assert!(app.tickets[i].creating);
    settle_until(&mut app, |app| !app.tickets[i].creating);
    assert!(ran.exists(), "the hook didn't run, so this tests nothing");
    let t = &app.tickets[i].t;
    let beside = r.path.with_file_name(format!("{}-2", r.path.file_name().unwrap().display()));
    assert_eq!((&t.cwd, t.branch.as_deref()), (&beside, Some(&*r.branch)), "{:?}", toast(&app));
    assert!(!app.sandboxed(t) && t.created_worktree && t.branch_is_ours());
    // Asked once: its session starts with no other hold.
    assert!(!t.held() && app.worked.is_empty() && saved().worked.is_empty());
    // And back: the worktree goes, the branch stays, and the new clone takes it over.
    prefix(&mut app, KeyCode::Char('S'));
    settle_until(&mut app, |app| matches!(&app.mode, Mode::ConfirmSwitch(a) if a.check.is_some()));
    app.on_key(key(KeyCode::Enter));
    settle_until(&mut app, |app| !app.tickets[i].switching);
    let pending = app.tickets[i].t.pending_worktree.clone().unwrap();
    assert!(pending.adopt && pending.branch.as_deref() == Some(&*r.branch), "{pending:?}");
    assert!(!beside.exists());
    app.resume_worktrees();
    let again = made(&mut app, i);
    assert_ne!(again.id, r.id);
    assert!(again.adopted && again.stage == Stage::Ready);
    assert_eq!((again.path.as_path(), again.branch.as_str()), (beside.as_path(), &*r.branch));
    assert_eq!(at(&repo, &again.reference("set")), work);
    assert_eq!(at(&again.path, "HEAD"), work);
}
