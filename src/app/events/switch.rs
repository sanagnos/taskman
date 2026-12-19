//! `prefix S` (`app/switch.rs`): a session restarted sandboxed or normally, refused saying why
//! where it can't be, and asked first, its worktree checked. The clone's side, which needs the
//! jail, is in `clones.rs`.

use super::*;

/// Selects the session `key` and presses `prefix S`.
fn press_switch(app: &mut App, key: &str) {
    app.select(index(app, key));
    prefix(app, KeyCode::Char('S'));
}

/// Each session that can't switch now says why, and nothing changes.
#[test]
fn a_session_that_cant_switch_says_why() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let refused = |app: &mut App, key: &str, why: &str| {
        let before = chosen(app);
        press_switch(app, key);
        assert!(matches!(app.mode, Mode::Normal), "{key}: asked");
        let said = toast(app).unwrap_or_default();
        assert!(said.contains(why), "{key}: {said}");
        assert_eq!(chosen(app), before, "{key}: changed");
    };
    refused(&mut app, "acme-lead", "agents don't run sandboxed yet");
    let i = index(&app, "ENG-61");
    refused(&mut app, "ENG-61", "can't run sandboxed");
    // Its turn would be cut short, or it runs elsewhere.
    attach(&mut app, "ENG-52", "");
    let j = index(&app, "ENG-52");
    app.tickets[j].status.state = AgentState::Working;
    refused(&mut app, "ENG-52", "is working or waiting on you");
    app.tickets[i].away = Some(Away::Outside);
    refused(&mut app, "ENG-61", "another terminal");
    // A worktree on the default branch has nothing to carry over to a clone.
    let i = index(&app, "ENG-70");
    app.tickets[i].t.branch = Some(app.default_branch(&app.tickets[i].t.repo));
    let why = match cfg!(target_os = "linux") {
        true => "is on the default branch",
        false => "Linux only",
    };
    refused(&mut app, "ENG-70", why);
}

/// Each session's choice and its folder, as `prefix S` would change them.
fn chosen(app: &App) -> Vec<String> {
    let t = app.tickets.iter().map(|tv| &tv.t);
    t.map(|t| {
        format!("{} {} {:?} {:?}", t.sandboxed, t.cwd.display(), t.pending_worktree, t.session_id)
    })
    .collect()
}

/// A ticket in the main checkout restarts sandboxed in a clone of its own, on a branch of its
/// own, with a fresh conversation; Esc on the dialog changes nothing.
#[cfg(target_os = "linux")]
#[test]
fn a_ticket_in_the_main_checkout_restarts_sandboxed() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-70");
    let t = &mut app.tickets[i].t;
    (t.cwd, t.branch, t.created_worktree) = (t.repo.clone(), None, false);
    t.session_id = Some("a1b2c3d4".into());
    press_switch(&mut app, "ENG-70");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.sandboxed && !ask.worktree && ask.held().is_none());
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("Restart ENG-70 sandboxed?"), "{screen}");
    assert!(screen.contains("a clone of its own"), "{screen}");
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::Normal) && !app.sandboxed(&app.tickets[i].t));
    press_switch(&mut app, "ENG-70");
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(t.sandboxed && t.clone_id.is_none() && t.session_id.is_none());
    let pending = t.pending_worktree.clone().expect("no clone asked for");
    assert_eq!(pending.branch, None);
    assert!(!pending.adopt);
    assert_eq!(pending.folder.as_deref(), Some(std::path::Path::new("/src/acme-ENG-70")));
    let s = saved();
    let t = s.tickets.iter().find(|t| t.key == "ENG-70").unwrap();
    assert!(t.sandboxed && t.pending_worktree.is_some(), "not saved");
    assert!(toast(&app).unwrap().contains("ENG-70 restarts sandboxed"));
}

/// An agent sandboxed by an older state restarts normally in the main checkout, on the same
/// conversation, as its folder doesn't change.
#[test]
fn a_sandboxed_agent_restarts_normally_on_its_conversation() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    crate::app::test_support::sandbox_all(&mut app, 0);
    let i = index(&app, "acme-lead");
    app.tickets[i].t.session_id = Some("a1b2c3d4".into());
    press_switch(&mut app, "acme-lead");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(!ask.sandboxed);
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("Restart lead normally?"), "{screen}");
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(!app.sandboxed(t) && t.pending_worktree.is_none() && t.cwd == t.repo);
    assert_eq!(t.session_id.as_deref(), Some("a1b2c3d4"));
    let s = saved();
    assert!(!s.tickets.iter().find(|t| t.key == "acme-lead").unwrap().sandboxed);
}

/// A ticket in a worktree restarts sandboxed only once nothing would be lost: what isn't
/// committed holds it, and says so; its commits don't, as its branch goes with it. Its worktree
/// is removed under its claim, its branch kept, and its clone asked for on that branch, which
/// the clone takes over since taskman made it.
#[cfg(target_os = "linux")]
#[test]
fn a_ticket_leaves_its_worktree_for_a_clone_on_its_branch() {
    let mut app = offline(Saved::default());
    lay_out(&mut app, 120, 40);
    let (p, repo) = web_project(&mut app);
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    settle(&mut app);
    let i = app.sel;
    let (folder, branch) = (app.tickets[i].t.cwd.clone(), app.tickets[i].t.branch.clone().unwrap());
    assert_ne!(folder, repo);
    sh(&folder, "git commit -q --allow-empty -m work && touch notes.txt");
    let ask = |app: &mut App| {
        prefix(app, KeyCode::Char('S'));
        assert!(matches!(app.mode, Mode::ConfirmSwitch(_)), "{:?}", toast(app));
        settle_until(app, |app| matches!(&app.mode, Mode::ConfirmSwitch(a) if a.check.is_some()));
    };
    ask(&mut app);
    let Mode::ConfirmSwitch(a) = &app.mode else { unreachable!() };
    let held = a.held().unwrap_or_default();
    assert!(held.contains("1 untracked file") && !held.contains("not on"), "{held}");
    assert!(draw(&mut app, 120, 40).contains("1 untracked file"));
    app.on_key(key(KeyCode::Enter));
    assert!(toast(&app).unwrap().contains("untracked"));
    assert!(!app.sandboxed(&app.tickets[i].t) && folder.exists());
    std::fs::remove_file(folder.join("notes.txt")).unwrap();
    ask(&mut app);
    app.on_key(key(KeyCode::Enter));
    assert!(app.tickets[i].switching && app.tickets[i].waiting());
    // It can't close meanwhile.
    assert!(app.close_at(i).is_err());
    settle_until(&mut app, |app| !app.tickets[i].switching);
    let t = &app.tickets[i].t;
    assert!(t.sandboxed && t.cwd == repo && t.session_id.is_none(), "{:?}", toast(&app));
    let pending = t.pending_worktree.clone().unwrap();
    assert_eq!(pending.branch.as_deref(), Some(branch.as_str()));
    assert!(pending.adopt);
    assert!(!folder.exists(), "the worktree is still there");
    let tip = std::process::Command::new("git")
        .args(["-C", &repo.display().to_string(), "log", "-1", "--format=%s", &branch])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&tip.stdout).trim(), "work", "the branch went");
    assert!(saved().tickets[0].sandboxed);
}

/// Commits that aren't on the ticket's branch (a detached HEAD, another branch) would go with
/// the worktree: they hold it, and say so. A branch taskman didn't make isn't taken over.
#[cfg(target_os = "linux")]
#[test]
fn commits_off_the_branch_hold_the_worktree() {
    let mut app = offline(Saved::default());
    lay_out(&mut app, 120, 40);
    let (p, repo) = web_project(&mut app);
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    settle(&mut app);
    let i = app.sel;
    let folder = app.tickets[i].t.cwd.clone();
    assert!(app.tickets[i].t.branch_is_ours());
    sh(&folder, "git checkout -q --detach && git commit -q --allow-empty -m lost");
    let ask = |app: &mut App| {
        prefix(app, KeyCode::Char('S'));
        assert!(matches!(app.mode, Mode::ConfirmSwitch(_)), "{:?}", toast(app));
        settle_until(app, |app| matches!(&app.mode, Mode::ConfirmSwitch(a) if a.check.is_some()));
    };
    ask(&mut app);
    let Mode::ConfirmSwitch(a) = &app.mode else { unreachable!() };
    let held = a.held().unwrap_or_default();
    assert!(held.contains("its checkout on no branch"), "{held}");
    app.on_key(key(KeyCode::Enter));
    assert!(!app.sandboxed(&app.tickets[i].t) && folder.exists());
    // Back on its branch, it goes; as the user's branch, kept as it is.
    let branch = app.tickets[i].t.branch.clone().unwrap();
    sh(&folder, &format!("git checkout -q {branch}"));
    app.tickets[i].t.made_branch = None;
    ask(&mut app);
    let Mode::ConfirmSwitch(a) = &app.mode else { unreachable!() };
    assert!(a.held().is_none(), "{:?}", a.held());
    assert!(a.says.iter().any(|s| s.contains("taskman didn't make")), "{:?}", a.says);
    app.on_key(key(KeyCode::Enter));
    settle_until(&mut app, |app| !app.tickets[i].switching);
    let t = &app.tickets[i].t;
    assert!(t.sandboxed && t.cwd == repo, "{:?}", toast(&app));
    assert!(!t.pending_worktree.clone().unwrap().adopt);
}

/// A ticket whose clone wasn't made (refused, say) restarts normally on the branch it carried
/// over, not a new one.
#[test]
fn a_ticket_whose_clone_wasnt_made_goes_back_to_its_branch() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-70");
    let t = &mut app.tickets[i].t;
    (t.cwd, t.sandboxed, t.created_worktree) = (t.repo.clone(), true, false);
    t.pending_worktree = Some(store::PendingWorktree {
        branch: Some("eng-70-work".into()),
        adopt: true,
        error: Some("its folder can't hold a clone".into()),
        ..Default::default()
    });
    press_switch(&mut app, "ENG-70");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.says[0].contains("a worktree on eng-70-work"), "{:?}", ask.says);
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(!t.sandboxed, "{:?}", toast(&app));
    let pending = t.pending_worktree.clone().unwrap();
    assert_eq!(pending.branch.as_deref(), Some("eng-70-work"));
    // Still taskman's: it was carried over as such.
    assert!(pending.adopt && pending.error.is_none());
}

/// A ticket added before its project was sandboxed, which never got a clone, restarts normally
/// where it is: its worktree, its branch and its conversation stay its own, and nothing new is
/// made.
#[test]
fn a_sandboxed_ticket_with_no_clone_restarts_normally_where_it_is() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-52");
    let t = &mut app.tickets[i].t;
    (t.sandboxed, t.session_id) = (true, Some("a1b2c3d4".into()));
    let before = t.clone();
    assert!(before.cwd != before.repo && before.branch.is_some());
    press_switch(&mut app, "ENG-52");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.says[0].contains("where it is, not sandboxed"), "{:?}", ask.says);
    assert!(!ask.says.iter().any(|s| s.contains("starts fresh")), "{:?}", ask.says);
    app.on_key(key(KeyCode::Enter));
    let t = saved().tickets.into_iter().find(|t| t.key == "ENG-52").unwrap();
    assert!(!t.sandboxed && !t.review && t.pending_worktree.is_none(), "{:?}", toast(&app));
    assert_eq!((&t.cwd, &t.branch), (&before.cwd, &before.branch));
    assert_eq!(t.created_worktree, before.created_worktree);
    assert_eq!(t.session_id.as_deref(), Some("a1b2c3d4"));
}

/// A ticket whose clone's record is gone restarts normally on the branch the clone worked on, and
/// waits for the user, as that branch may have its commits; the clone's folder is said to stay.
#[cfg(target_os = "linux")]
#[test]
fn a_ticket_whose_clones_record_is_gone_keeps_its_branch() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-52");
    let t = &mut app.tickets[i].t;
    (t.sandboxed, t.clone_id) = (true, Some("0123456789abcdef".into()));
    (t.cwd, t.branch) = ("/c/ENG-52".into(), Some("eng-52-work".into()));
    press_switch(&mut app, "ENG-52");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.says[0].contains("a worktree on eng-52-work"), "{:?}", ask.says);
    assert!(ask.says[1].contains("/c/ENG-52 stays as it is"), "{:?}", ask.says);
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(!t.sandboxed && t.clone_id.is_none());
    let pending = t.pending_worktree.clone().unwrap();
    assert_eq!(pending.branch.as_deref(), Some("eng-52-work"));
    assert!(pending.review && !pending.adopt);
    let said = toast(&app).unwrap_or_default();
    assert!(
        said.contains("/c/ENG-52 stays as it is") && said.contains("waits for Enter"),
        "{said}"
    );
}

/// A ticket whose worktree wasn't made yet restarts sandboxed on the branch it was to have,
/// not a new one; not while its clone is still on its last fetch, which that worktree waits for.
#[cfg(target_os = "linux")]
#[test]
fn a_ticket_waiting_for_its_worktree_goes_sandboxed_on_its_branch() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-70");
    let t = &mut app.tickets[i].t;
    (t.cwd, t.created_worktree) = (t.repo.clone(), false);
    t.pending_worktree = Some(store::PendingWorktree {
        branch: Some("eng-70-work".into()),
        adopt: true,
        ..Default::default()
    });
    press_switch(&mut app, "ENG-70");
    let Mode::ConfirmSwitch(ask) = &app.mode else { panic!("not asked: {:?}", toast(&app)) };
    assert!(ask.says[0].contains("a clone of its own on eng-70-work"), "{:?}", ask.says);
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(t.sandboxed, "{:?}", toast(&app));
    let pending = t.pending_worktree.clone().unwrap();
    assert_eq!(pending.branch.as_deref(), Some("eng-70-work"));
    assert!(pending.adopt);
}

/// A dialog takes only its own worktree check's answer, not one an earlier dialog asked for.
#[test]
fn a_switch_dialog_takes_only_its_own_check() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    app.mode = Mode::ConfirmSwitch(Box::new(crate::app::switch::SwitchAsk {
        id: ("/src/acme".into(), "ENG-70".into()),
        n: 2,
        sandboxed: true,
        check: None,
        worktree: true,
        says: Vec::new(),
    }));
    app.switch_checked(1, Err("an earlier check".into()));
    let Mode::ConfirmSwitch(ask) = &app.mode else { unreachable!() };
    assert!(ask.check.is_none());
    app.switch_checked(2, Err("its own".into()));
    let Mode::ConfirmSwitch(ask) = &app.mode else { unreachable!() };
    assert!(ask.check.is_some());
}

/// A ticket restarted normally out of its clone doesn't start until the user asks: not when
/// selected, nor after taskman restarts, as the hold is saved; Enter clears it.
#[test]
fn a_ticket_out_of_its_clone_waits_for_the_user_to_start_it() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let i = index(&app, "ENG-61");
    app.tickets[i].t.review = true;
    app.tickets[i].status.state = AgentState::NotStarted;
    app.save();
    assert!(saved().tickets.iter().any(|t| t.key == "ENG-61" && t.review));
    // Started in the background (a wake), out of view: refused, but not yet seen.
    app.select(index(&app, "ENG-52"));
    app.tickets[i].start = true;
    app.ensure_selected_session();
    assert!(app.tickets[i].session.is_none() && app.tickets[i].end.is_some());
    app.restart_session(i);
    assert!(app.tickets[i].t.review, "cleared unseen");
    // Refused again in the background, then selected: an Enter ahead of the frame doesn't clear
    // it; once the pane has drawn why, one does.
    app.tickets[i].start = true;
    app.ensure_selected_session();
    app.select(i);
    assert!(app.tickets[i].end.is_some());
    app.restart_session(i);
    assert!(app.tickets[i].t.review, "cleared before it was drawn");
    app.ensure_selected_session();
    draw(&mut app, 120, 40);
    app.restart_session(i);
    assert!(!app.tickets[i].t.review, "the reason was on screen");
    app.tickets[i].t.review = true;
    app.tickets[i].status.state = AgentState::NotStarted;
    // Nor an Enter before its pane said why at all.
    app.restart_session(i);
    assert!(app.tickets[i].t.review);
    app.ensure_selected_session();
    let tv = &app.tickets[i];
    assert!(tv.session.is_none() && tv.status.state == AgentState::Exited);
    let end = &tv.end;
    let held = matches!(end, Some(crate::session::End::StartFailed(e)) if e.contains("look at"));
    assert!(held, "{end:?}");
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("sandboxed session committed"), "{screen}");
    app.restart_session(i);
    assert!(!app.tickets[i].t.review);
    assert!(saved().tickets.iter().any(|t| t.key == "ENG-61" && !t.review));
}

/// A branch taskman made stops being taken for its own once the ticket's branch is another,
/// such as a pull request's checked out in its worktree.
#[test]
fn a_branch_is_taskmans_only_while_the_ticket_is_on_it() {
    let app = acme_app();
    let mut t = app.tickets[index(&app, "ENG-52")].t.clone();
    t.branch = Some("eng-52-login".into());
    t.made_branch = Some("eng-52-login".into());
    assert!(t.branch_is_ours());
    t.branch = Some("change/ENG-52".into());
    assert!(!t.branch_is_ours());
    t.made_branch = None;
    t.branch = None;
    assert!(!t.branch_is_ours());
}

/// A ticket added normal after it closed sandboxed waits for the user too, saved: its branch has
/// what the clone's session committed. One never sandboxed doesn't. Restarted normally while a
/// new clone of its isn't made, it waits as well, for the kept one's commits.
#[cfg(target_os = "linux")]
#[test]
fn a_ticket_added_normal_after_its_clone_waits_for_the_user() {
    let mut app = acme_app();
    let p = 0;
    let repo = app.projects[p].repo.clone();
    let owner = crate::clone::Owner { repo, key: "ENG-90".into(), extra: Default::default() };
    let dir = store::scratch::dir();
    std::fs::create_dir_all(&dir).unwrap();
    let at = dir.join("ENG-90");
    let mut r = crate::clone::Record::reserve(owner, &at, "eng-90-work", "main").unwrap();
    r.stage = crate::clone::Stage::Kept;
    app.clones.push(r);
    let added = app.add_ticket(p, "ENG-90".into(), store::Cli::Claude, false, None, false);
    assert!(added.is_ok(), "{:?}", added.err());
    let t = &app.tickets.iter().find(|tv| tv.t.key == "ENG-90").unwrap().t;
    assert!(t.review && !t.sandboxed);
    assert!(saved().tickets.iter().any(|t| t.key == "ENG-90" && t.review));
    let added = app.add_ticket(p, "ENG-91".into(), store::Cli::Claude, false, None, false);
    assert!(added.is_ok(), "{:?}", added.err());
    assert!(!app.tickets.iter().find(|tv| tv.t.key == "ENG-91").unwrap().t.review);
    // Restarted normally while its new clone isn't made: still the kept clone's branch.
    let i = index(&app, "ENG-90");
    let t = &mut app.tickets[i].t;
    t.sandboxed = true;
    t.pending_worktree = Some(store::PendingWorktree {
        branch: Some("eng-90-work".into()),
        error: Some("its clone couldn't be made".into()),
        ..Default::default()
    });
    t.review = false;
    press_switch(&mut app, "ENG-90");
    app.on_key(key(KeyCode::Enter));
    let t = &app.tickets[i].t;
    assert!(!t.sandboxed, "{:?}", toast(&app));
    assert!(t.pending_worktree.as_ref().unwrap().review);
}
