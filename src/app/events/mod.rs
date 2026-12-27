//! The App driven as the event loop drives it: keys, mouse reports, pastes and the messages
//! threads send, on the mock project of `test_support::acme_app`, with sessions that run nothing
//! (`Session::fake`). Each test checks what the user would see or what reaches a session: the mode,
//! the selection, the bytes sent, the dialogs, the toasts and what was saved.

use super::sessions::HAND_OFF_WAIT;
use super::test_support::{
    acme_app, ago, answer_choices, answer_folders, attach, attach_crashed, attach_ended,
    attach_slow, browser, ctrl, draw, gh_lists, gh_lists_failed, in_service, key, lay_out,
    long_sidebar, new_project_form, offline, panicking, reaped, sent, settle, settle_until, toast,
};
use super::{AgentState, App, Away, Gone, Hit, Mode, sync::Msg};
use crate::store::{self, Saved};
use crate::{add, resume};
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

mod accounts;
mod add_form;
mod answer;
mod ask;
#[cfg(target_os = "linux")]
mod clones;
mod decisions;
mod feed;
mod find;
mod folders;
mod fork;
mod forms;
mod help;
mod inbox;
mod input;
mod limit;
mod messages;
mod mouse;
mod poll;
mod project_ask;
mod projects;
mod queue;
mod reorder;
mod sessions;
mod settings;
mod sleep;
mod switch;
mod sync;
mod tickets;
mod tiles;
mod toasts;
mod turns;
mod wake;
mod welcome;

/// What a thread whose work panicked reports (`sync::Reporter`).
const BUG: &str = "taskman hit a bug; details in ~/.local/state/taskman/panics.log";

/// The text right of the sidebar on a screen `draw` gave, its rows joined with a space: a message
/// the pane wraps reads as one line, wherever its words fall. What wraps depends on what it
/// holds, as a scratch folder's path, which is longer under a TMPDIR than under /tmp.
fn pane_text(screen: &str) -> String {
    let rows = screen.lines().map(|row| row.trim().trim_matches('"'));
    let pane = rows.filter_map(|row| Some(row.split_once('│')?.1.trim()));
    pane.filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Whether the toasts so far include `msg`, as an error.
fn logged_error(app: &App, msg: &str) -> bool {
    app.toast_log.iter().any(|l| l.level == crate::app::Level::Error && l.msg == msg)
}

const SCREEN: &str = "✻ Welcome to Claude Code\n\n> Add the magic link sign-in\n\n> ";

fn index(app: &App, key: &str) -> usize {
    app.tickets.iter().position(|tv| tv.t.key == key).unwrap()
}

fn selected(app: &App) -> &str {
    &app.tickets[app.sel].t.key
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });
}

fn prefix(app: &mut App, code: KeyCode) {
    app.on_key(ctrl('a'));
    app.on_key(key(code));
}

/// Where the dialog titled `title` is on `screen`, as `draw` gives it: the rows of its top and
/// bottom borders and the column of its left one.
fn dialog_at(screen: &str, title: &str) -> (usize, usize, usize) {
    let rows: Vec<Vec<char>> = screen.lines().map(|l| l.chars().collect()).collect();
    let top = format!("╭ {title} ");
    let (y, col) = rows
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            let line: String = row.iter().collect();
            line.find(&top).map(|at| (y, line[..at].chars().count()))
        })
        .unwrap_or_else(|| panic!("no {title} dialog:\n{screen}"));
    let bottom = (y + 1..rows.len())
        .find(|&b| rows[b].get(col) == Some(&'╰'))
        .unwrap_or_else(|| panic!("{title} dialog has no bottom:\n{screen}"));
    (y, col, bottom)
}

/// Opens the close dialog on the selected ticket, waiting for its worktree check if one runs.
fn open_close_dialog(app: &mut App) {
    prefix(app, KeyCode::Char('x'));
    assert!(matches!(app.mode, Mode::ConfirmClose));
    settle_until(app, |app| app.close_checking.is_none());
}

/// tickets.json as `save` last wrote it.
fn saved() -> Saved {
    store::read_json(&store::state_dir().join("tickets.json")).unwrap()
}

fn decoded(clipboard: &[crate::session::Outgoing]) -> Vec<String> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let text = |c: &crate::session::Outgoing| b64.decode(&c.write.data).unwrap();
    clipboard.iter().map(|c| String::from_utf8(text(c)).unwrap()).collect()
}

/// ENG-52 on an 80 by 24 screen, its session showing `SCREEN`.
fn at_eng_52() -> (App, crate::session::fake::Sent) {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    let sent = attach(&mut app, "ENG-52", SCREEN);
    draw(&mut app, 80, 24);
    (app, sent)
}

/// Drags across the first `cells` cells of the Claude pane's top row.
fn select_top_row(app: &mut App, cells: u16) {
    let c = app.areas.claude;
    mouse(app, MouseEventKind::Down(MouseButton::Left), c.x, c.y);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), c.x + cells - 1, c.y);
    mouse(app, MouseEventKind::Up(MouseButton::Left), c.x + cells - 1, c.y);
}

/// A time to put down as an edge scroll's last step, or the last status poll, for one taken just
/// now however long the test thread was held up since: `due_in` counts a time yet to come as now.
fn just_now() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(3600)
}

/// Takes `dirty`, as drawing a frame does, and says whether it was set.
fn took_dirty(app: &App) -> bool {
    app.dirty.swap(false, std::sync::atomic::Ordering::Relaxed)
}

// ---- the sidebar ---------------------------------------------------------------------------

/// The sidebar's list sits under its title and leaves the last row blank.
fn list_rows(app: &App) -> std::ops::Range<u16> {
    let s = app.areas.sidebar;
    s.y + 2..s.bottom() - 1
}

// ---- sessions, their claims and saving -----------------------------------------------------

/// A folder closed to writes (mode 500) until it's dropped, so a test that fails part-way still
/// leaves it as it was.
#[cfg(target_os = "linux")]
struct Shut(std::path::PathBuf);

#[cfg(target_os = "linux")]
fn shut(dir: &std::path::Path) -> Shut {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    Shut(dir.to_path_buf())
}

#[cfg(target_os = "linux")]
impl Drop for Shut {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// Whether the tests run as root, whom a folder closed to writes doesn't stop: a test that needs
/// it to says it's skipped, rather than pass for nothing.
#[cfg(target_os = "linux")]
fn skipped_as_root() -> bool {
    // SAFETY: geteuid reads no memory and can't fail.
    let root = unsafe { libc::geteuid() } == 0;
    if root {
        eprintln!("skipped: as root, a folder's mode doesn't stop a write");
    }
    root
}

/// Holds ticket `key`'s claim as `taskman resume` does while it runs the session elsewhere.
fn held_outside(key: &str) -> resume::Hold {
    let mut hold = resume::take(&resume::owner_file("/src/acme".as_ref(), key)).unwrap().unwrap();
    hold.write("outside 4242");
    hold
}

/// Writes what a session of `key` in the project at `repo` leaves in the state folder: its status
/// file, the owner file of a session that ended, and the history `ctrl+a v` saved. Returns them.
fn left_behind(repo: &str, key: &str) -> [std::path::PathBuf; 3] {
    let repo = std::path::Path::new(repo);
    let files = [
        store::status_file(repo, key),
        resume::owner_file(repo, key),
        store::history_file(repo, key),
    ];
    for f in &files {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, "").unwrap();
    }
    files
}

fn owner(key: &str) -> resume::Owner {
    resume::peek(&resume::owner_file("/src/acme".as_ref(), key))
}

/// Makes `key`'s owner lock in the project at `repo` impossible to take, as a state folder that
/// can't be written would: a file sits where the lock's folder should be.
fn break_lock(repo: &std::path::Path, key: &str) {
    let owner = resume::owner_file(repo, key);
    let dir = owner.parent().unwrap();
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(dir, "").unwrap();
}

/// Puts a folder where tickets.json goes, so saving fails until it's removed; returns it.
fn block_saves() -> std::path::PathBuf {
    let file = store::state_dir().join("tickets.json");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir_all(file.join("in-the-way")).unwrap();
    file
}

/// Runs `cmd` in `dir` with a throwaway git identity.
fn sh(dir: &std::path::Path, cmd: &str) {
    let ok = std::process::Command::new("sh")
        .args(["-c", cmd])
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .status()
        .unwrap()
        .success();
    assert!(ok, "{cmd}");
}

/// Adds project web, a git repository of this test's with no tracker, so its tickets' branches
/// are their keys. Returns the project and its main checkout, reached through a symlink, as
/// macOS's temporary folder is: git lists worktrees by their real paths.
fn web_project(app: &mut App) -> (usize, std::path::PathBuf) {
    let real = store::state_dir().join("real");
    std::fs::create_dir_all(real.join("web")).unwrap();
    std::os::unix::fs::symlink(&real, store::state_dir().join("linked")).unwrap();
    let repo = store::state_dir().join("linked/web");
    sh(&repo, "git init -q -b main && git commit -q --allow-empty -m init");
    let web = serde_json::json!({ "name": "web", "repo": repo });
    app.projects.push(serde_json::from_value(web).unwrap());
    (app.projects.len() - 1, repo)
}

/// Adds ticket ENG-5 to project web (`web_project`), and waits for git to fail at making its
/// worktree: a folder is in the way. Returns the ticket and the folder; removed, the next try
/// succeeds.
fn failed_worktree(app: &mut App) -> (usize, std::path::PathBuf) {
    let (p, repo) = web_project(app);
    let in_the_way = crate::worktree::folder_path(crate::worktree::BESIDE, &repo, "ENG-5");
    std::fs::create_dir_all(&in_the_way).unwrap();
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    settle(app);
    (app.sel, in_the_way)
}

/// Adds ticket ENG-5 to project web (`web_project`), waits for its worktree, and removes it by
/// hand, locked first when `locked`. Returns the ticket, the main checkout and the worktree.
fn gone_worktree(app: &mut App, locked: bool) -> (usize, std::path::PathBuf, std::path::PathBuf) {
    let (p, repo) = web_project(app);
    let added = app.add_ticket(p, "ENG-5".into(), store::Cli::Claude, true, None, true);
    assert!(matches!(added, Ok(crate::app::ticket::Added::New(_))));
    settle(app);
    let folder = app.tickets[app.sel].t.cwd.clone();
    assert_ne!(folder, repo);
    if locked {
        sh(&repo, &format!("git worktree lock '{}'", folder.display()));
    }
    // git still lists it, by its real path rather than the symlinked one.
    std::fs::remove_dir_all(&folder).unwrap();
    (app.sel, repo, folder)
}

/// What Claude Code prints, and ends with, for a conversation that runs in the background.
const BACKGROUND: &str = "That session is running in the background (a1b2c3d4). Run `claude attach a1b2c3d4` to open it, or `claude stop a1b2c3d4` first to resume it here.";

// ---- `taskman add` through the inbox -------------------------------------------------------

/// The approval dialog as if it had been open a while: all of it on screen, the keyboard quiet.
fn armed(app: &mut App) {
    draw(app, 120, 60);
    let Mode::ConfirmAgent(ask) = &mut app.mode else { panic!("no dialog") };
    ask.guard.quiet();
}

/// Leaves a request in the inbox as `taskman add` does.
fn request(id: &str, req: &serde_json::Value) {
    let path = store::state_dir().join("inbox").join(format!("{id}.json"));
    store::write_atomic(&path, req.to_string().as_bytes()).unwrap();
}

fn reply(id: &str) -> Vec<add::Line> {
    let path = store::state_dir().join("inbox").join(format!("{id}.reply.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

// ---- forms ---------------------------------------------------------------------------------

/// The open form's field `label`.
fn field(app: &App, label: &str) -> String {
    match &app.mode {
        Mode::Form(f) => f.value(label),
        Mode::Settings(s) => s.form.value(label),
        _ => panic!("no form open"),
    }
}

fn focused(app: &App) -> &'static str {
    match &app.mode {
        Mode::Settings(s) => s.form.fields[s.form.focus].label,
        Mode::Form(f) => f.fields[f.focus].label,
        _ => panic!("no form open"),
    }
}

/// Moves the open form's focus to its field `label`, as Tab does.
fn focus(app: &mut App, label: &str) {
    let mut passed = Vec::new();
    for _ in 0..20 {
        if focused(app) == label {
            return;
        }
        passed.push(focused(app));
        app.on_key(key(KeyCode::Tab));
    }
    panic!("no field {label} among {passed:?}");
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
}

fn switch_to_ticket(app: &mut App) {
    focus(app, "Type");
    app.on_key(key(KeyCode::Left));
    assert_eq!(field(app, "Type"), "Ticket");
    focus(app, "Ticket");
}

/// The Add form as `ctrl+a n` opens it, on Type, switched to Ticket with the Ticket field focused.
fn open_ticket_form_on_ticket(app: &mut App, project: usize) {
    app.open_ticket_form(Some(project));
    switch_to_ticket(app);
}

/// The open issues listed under the Add form's Ticket field.
fn listed(app: &App) -> Vec<String> {
    let Mode::Form(f) = &app.mode else { panic!("no form open") };
    f.field("Ticket").unwrap().list.lines.clone()
}

/// The Settings form.
fn settings_form(app: &App) -> &crate::app::Form {
    let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
    &s.form
}

/// Moves to the Settings form's field `label` and types `text` over its value.
fn fill(app: &mut App, label: &str, text: &str) {
    for n in 0.. {
        if settings_form(app).fields[settings_form(app).focus].label == label {
            break;
        }
        assert!(n < 20, "no field {label} shown");
        app.on_key(key(KeyCode::Tab));
    }
    app.on_key(ctrl('u'));
    type_text(app, text);
}

/// Moves to the Settings form's choice `label` and cycles it to `value`.
fn choose(app: &mut App, label: &str, value: &str) {
    while settings_form(app).fields[settings_form(app).focus].label != label {
        app.on_key(key(KeyCode::Tab));
    }
    for _ in 0..10 {
        if settings_form(app).value(label) == value {
            return;
        }
        app.on_key(key(KeyCode::Right));
    }
    panic!("{label} has no {value}");
}

/// Enter, and wait for the check it starts, if any (a connection test, which sends the token it
/// read and then its verdict).
fn submit(app: &mut App) {
    app.on_key(key(KeyCode::Enter));
    // What a save opens over Settings, such as Sandbox's offer, ends the wait.
    while matches!(&app.mode, Mode::Settings(s) if s.form.checking.is_some()) {
        settle(app);
    }
}

/// The open Settings form's error.
fn form_error(app: &App) -> Option<String> {
    let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
    s.form.error.clone()
}

/// Waits for the account form's connection check and answers it with `found`, as the tracker
/// would. The check's own thread only reads the token, which these tests make fail before any
/// request: no test reaches a tracker.
fn answer_check(app: &mut App, found: Result<(&str, &str), &str>) {
    let found = found.map(|(n, w)| (n.to_string(), w.to_string())).map_err(String::from);
    let mut before = Vec::new();
    loop {
        let msg = app.rx.recv_timeout(std::time::Duration::from_secs(10)).expect("no check");
        if let Msg::Checked(id, _) = msg {
            before.into_iter().for_each(|m| app.tx.send(m).unwrap());
            app.tx.send(Msg::Checked(id, Ok(crate::app::forms::Check::Account(found)))).unwrap();
            app.drain_messages();
            return;
        }
        before.push(msg);
    }
}

/// A keychain for the App: the stub in this test's scratch folder (`keychain::stub`). Returns
/// the stub's folder, where it logs its calls.
fn with_keychain(app: &mut App) -> std::path::PathBuf {
    let dir = crate::keychain::stub();
    app.keychain = Some(crate::keychain::Keychain::os());
    dir
}

/// Sets a cap of `dollars` a month on what Claude sessions cost, resetting on a day two weeks
/// off, so a cost noted now is inside the period on whatever day the test runs. On a login known
/// to count in dollars: a response's cost was seen (and no limits, unless the test reads some).
fn cap(app: &mut App, dollars: f64) {
    app.config.set_claude_cap(crate::spend::micros(dollars));
    app.config.set_cap_day(crate::spend::day_away(crate::util::now()));
    app.cost_seen = true;
}

/// Notes in the record of `key`'s session that its conversation, in start `launch` of the
/// session, has cost `dollars` so far: as its status line does with what Claude Code reports.
fn costs(app: &App, key: &str, launch: &str, dollars: f64) {
    let t = &app.tickets[index(app, key)].t;
    let status = store::status_file(&t.repo, &t.key);
    let cost = crate::spend::micros(dollars).unwrap();
    crate::spend::save(&status, launch, "conversation", cost, crate::util::now()).unwrap();
}

/// A reading of the week's limit, confirmed `ago` seconds ago and resetting in two days and a
/// half: saved as the latest of `key`'s session, as its status line or its hooks save it.
fn reads(app: &App, key: &str, cli: crate::store::Cli, used: f64, ago: i64) {
    let now = crate::util::now();
    let week = crate::limits::Window { minutes: 10080, resets_at: Some(now + 216_000), used };
    let reading = crate::limits::Reading {
        at: now - ago,
        cli: cli.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    let t = &app.tickets[index(app, key)].t;
    crate::limits::save(&store::status_file(&t.repo, &t.key), reading).unwrap();
}

/// The footer's usage line, with all the room it could want.
fn usage(app: &App) -> Option<String> {
    app.usage_line(crate::util::now(), 200)
}

/// As if a minute had passed since the ledger of what sessions cost was last saved or tried: the
/// next poll saves it if it's unsaved (`App::save_spend_due`).
fn a_minute_on(app: &mut App) {
    let minute = std::time::Duration::from_secs(61);
    app.spend_tried = std::time::Instant::now().checked_sub(minute);
}

/// The ledger of what Claude sessions cost as saved, or "" before the first save.
fn spend_file() -> String {
    std::fs::read_to_string(store::state_dir().join("spend.json")).unwrap_or_default()
}

/// config.json as saved, or "" before the first save.
fn config_file() -> String {
    std::fs::read_to_string(store::config_path()).unwrap_or_default()
}

/// `ctrl+a P` on a folder of this test's, with `tracker` picked; returns the folder.
fn new_project(app: &mut App, tracker: &str) -> std::path::PathBuf {
    let dir = store::state_dir().join("web");
    std::fs::create_dir_all(&dir).unwrap();
    prefix(app, KeyCode::Char('P'));
    fill(app, "Path", &dir.display().to_string());
    choose(app, "Tracker", tracker);
    dir
}

const ENG_OPS: [(&str, &str); 2] = [("ENG", "Engineering"), ("OPS", "Operations")];
