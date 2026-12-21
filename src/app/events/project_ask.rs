use super::*;
use std::path::{Path, PathBuf};

// ---- projects asked for by `taskman project add` -------------------------------------------

/// A folder of the test's own called `name`, resolved as the command sends it.
fn folder(name: &str) -> PathBuf {
    let dir = store::scratch::dir().join("src").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// Leaves a request for a project in `repo`, `item` holding its options, from the lead agent.
fn wanted(id: &str, repo: &Path, item: serde_json::Value) {
    left(id, repo, Some("✦ lead (acme)"), item, 60);
}

fn left(id: &str, repo: &Path, from: Option<&str>, mut item: serde_json::Value, wait: i64) {
    item["kind"] = "project".into();
    let mut req = serde_json::json!({
        "repo": repo, "reply_by": crate::util::now() + wait, "items": [item],
    });
    if let Some(from) = from {
        req["from"] = from.into();
    }
    request(id, &req);
}

/// Takes the requests left, and waits until each one's folder was looked at.
fn take(app: &mut App) {
    app.take_inbox();
    settle_until(app, |app| app.looks.done());
}

/// Enter on the dialog, once it takes keys, and the look that follows it.
fn approve(app: &mut App) {
    app.on_key(key(KeyCode::Enter));
    settle_until(app, |app| app.looks.done());
}

/// The dialog for the next project asked for, drawn, as if it had been open a while; its screen.
fn asked(app: &mut App) -> String {
    take(app);
    app.ask_next();
    let screen = draw(app, 100, 40);
    let Mode::ConfirmAgent(ask) = &mut app.mode else { panic!("no dialog: {screen}") };
    assert!(ask.project.is_some());
    ask.shown = ago(crate::app::ASK_ARMS.as_secs_f32()).unwrap();
    screen
}

/// A session's request for a project in `repo`, as it's read.
fn ask_request(repo: &Path) -> add::Request {
    serde_json::from_value(serde_json::json!({
        "repo": repo, "from": "✦ lead (acme)", "reply_by": 0, "items": [{ "kind": "project" }],
    }))
    .unwrap()
}

fn answered(id: &str) -> bool {
    store::state_dir().join("inbox").join(format!("{id}.reply.json")).exists()
}

fn is_project(app: &App, repo: &Path) -> bool {
    app.projects.iter().any(|p| p.repo == repo)
}

fn lead() -> serde_json::Value {
    serde_json::json!({ "agent": "Web Lead", "role": "Plan the work" })
}

#[test]
fn a_sessions_project_is_added_with_its_agent_once_approved() {
    let mut app = acme_app();
    let web = folder("web");
    wanted("0001", &web, lead());
    let screen = asked(&mut app);
    assert!(
        screen.contains("✦ lead (acme) asks to add a project with agent ✦ web-lead"),
        "{screen}"
    );
    assert!(screen.contains("Folder, not a git repository"), "{screen}");
    assert!(!is_project(&app, &web) && !answered("0001"), "before the user answered");

    approve(&mut app);
    assert!(matches!(app.mode, Mode::Normal), "no form opens over what the user was doing");
    assert_eq!(selected(&app), "ENG-52", "an added agent doesn't take the pane");
    let p = app.projects.iter().find(|p| p.repo == web).expect("added");
    assert_eq!((p.name.as_str(), p.tracker.is_none(), p.sandboxed), ("web", true, false));
    let tv = &app.tickets[index(&app, "web-web-lead")];
    assert!(tv.start, "its session starts without being selected");
    assert_eq!((&tv.t.repo, tv.t.role.as_deref()), (&web, Some("Plan the work")));
    assert!(saved().projects.iter().any(|p| p.repo == web));
    assert!(saved().tickets.iter().any(|t| t.key == "web-web-lead"));
    let lines = reply("0001");
    assert!(lines.iter().all(|l| l.ok), "{lines:?}");
    assert!(lines[0].text.starts_with("Added project web, in "), "{lines:?}");
    assert!(lines[1].text.contains("message it as web-web-lead"), "{lines:?}");
    assert!(lines[2].text.contains("keeps to its own project"), "{lines:?}");
    assert_eq!(toast(&app), Some("✦ lead (acme) added project web with ✦ web-lead"));
}

#[test]
fn a_declined_project_is_not_added() {
    let mut app = acme_app();
    let web = folder("web");
    wanted("0001", &web, lead());
    asked(&mut app);
    app.on_key(key(KeyCode::Esc));
    assert!(!is_project(&app, &web));
    assert!(!app.tickets.iter().any(|tv| tv.t.repo == web));
    let lines = reply("0001");
    assert!(!lines[0].ok && lines[0].text.contains("the user declined the project"), "{lines:?}");
    assert!(lines[0].text.ends_with("nothing was added"), "{lines:?}");
}

/// A project alone from the user's own shell is added at once; with an agent it waits for them
/// whoever asks, as `taskman add --agent` does.
#[test]
fn a_shells_project_is_asked_about_only_with_an_agent() {
    let mut app = acme_app();
    let (web, api) = (folder("web"), folder("api"));
    left("0001", &web, None, serde_json::json!({ "name": "Site" }), 60);
    left("0002", &api, None, lead(), 60);
    take(&mut app);
    assert!(app.projects.iter().any(|p| p.repo == web && p.name == "Site"));
    assert_eq!(reply("0001").len(), 1, "nothing about a session's own project");
    assert_eq!(toast(&app), Some("Added project Site"));
    assert!(!is_project(&app, &api) && !answered("0002"));
    let screen = asked(&mut app);
    assert!(screen.contains("taskman project add asks to add a project with"), "{screen}");
    // A session's asks without an agent too.
    app.on_key(key(KeyCode::Esc));
    wanted("0003", &api, serde_json::json!({}));
    asked(&mut app);
    assert!(!is_project(&app, &api));
}

/// Queued while taskman was closed: the user's own is added at the start, a session's still asks.
#[test]
fn a_project_queued_while_taskman_was_closed() {
    let mut app = acme_app();
    let (web, api) = (folder("web"), folder("api"));
    left("0001", &web, None, serde_json::json!({}), -1);
    left("0002", &api, Some("✦ lead (acme)"), serde_json::json!({}), -1);
    take(&mut app);
    assert!(is_project(&app, &web) && !is_project(&app, &api));
    assert_eq!(toast(&app), Some("Added project web while taskman was closed"));
    asked(&mut app);
    approve(&mut app);
    assert!(is_project(&app, &api));
    // One that can't be added has nobody waiting to hear so, so the user does.
    left("0003", &web, Some("✦ lead (acme)"), serde_json::json!({}), -1);
    take(&mut app);
    let said = toast(&app).unwrap();
    assert!(said.contains("asked for a project") && said.contains("already a project"), "{said}");
}

/// The dialog showed one folder; a link put in its way since leads to another, which isn't added.
#[test]
fn a_folder_that_leads_elsewhere_by_the_approval_is_not_added() {
    let mut app = acme_app();
    let (web, private) = (folder("web"), folder("private"));
    wanted("0001", &web, lead());
    asked(&mut app);
    std::fs::remove_dir(&web).unwrap();
    std::os::unix::fs::symlink(&private, &web).unwrap();
    approve(&mut app);
    assert!(!is_project(&app, &web) && !is_project(&app, &private));
    assert!(!app.tickets.iter().any(|tv| tv.t.agent.as_deref() == Some("web-lead")));
    let lines = reply("0001");
    assert!(!lines[0].ok && lines[0].text.contains("leads to"), "{lines:?}");
    // Nor is a link sent as the folder, before anyone is asked.
    wanted("0002", &web, serde_json::json!({}));
    take(&mut app);
    assert!(!reply("0002")[0].ok);
    assert!(app.asking.is_empty());
}

/// A plain folder made a repository while the dialog was open isn't what it showed.
#[test]
fn a_folder_made_a_repository_by_the_approval_is_not_added() {
    let mut app = acme_app();
    let web = folder("web");
    wanted("0001", &web, serde_json::json!({}));
    asked(&mut app);
    let made = std::process::Command::new("git").args(["init", "-q"]).arg(&web).status();
    assert!(made.unwrap().success());
    approve(&mut app);
    assert!(!is_project(&app, &web));
    assert!(reply("0001")[0].text.contains("isn't as it was"), "{:?}", reply("0001"));
    // Asked again, the dialog says what it is now.
    wanted("0002", &web, serde_json::json!({}));
    assert!(asked(&mut app).contains("Folder, a git repository"));
    approve(&mut app);
    assert!(is_project(&app, &web));
}

/// Asked for twice, or two of one name, before the user answers the first: the second sees what
/// the first one added.
#[test]
fn the_second_of_two_requests_sees_the_first_ones_project() {
    let mut app = acme_app();
    let (web, api) = (folder("web"), folder("api"));
    wanted("0001", &web, serde_json::json!({ "name": "Site" }));
    wanted("0002", &web, serde_json::json!({ "name": "Site" }));
    wanted("0003", &api, serde_json::json!({ "name": "Site" }));
    asked(&mut app);
    approve(&mut app);
    app.ask_next();
    assert!(matches!(app.mode, Mode::Normal), "asked about a folder that's a project already");
    let lines = reply("0002");
    assert!(
        !lines[0].ok && lines[0].text.ends_with("is already a project in taskman"),
        "{lines:?}"
    );
    app.ask_next();
    assert!(reply("0003")[0].text.contains("another project has that name"));
    assert_eq!(app.projects.iter().filter(|p| p.name == "Site").count(), 1);
}

/// A session is told a folder can't be added without the name of the project that has it.
#[test]
fn a_refusal_names_no_other_project() {
    let mut app = acme_app();
    let web = folder("web");
    left("0001", &web, None, serde_json::json!({ "name": "Secret plans" }), 60);
    wanted("0002", &web, serde_json::json!({}));
    left("0003", &web, None, serde_json::json!({}), 60);
    take(&mut app);
    let (session, shell) = (reply("0002"), reply("0003"));
    assert!(!session[0].ok && !session[0].text.contains("Secret"), "{session:?}");
    assert!(!shell[0].ok && shell[0].text.contains("(Secret plans)"), "{shell:?}");
}

/// The command checks these too, but anything can write to the inbox.
#[test]
fn a_request_the_command_would_refuse_is_refused() {
    let mut app = acme_app();
    let web = folder("web");
    let items = [
        serde_json::json!({ "name": "we\nb" }),
        serde_json::json!({ "name": "we\u{200b}b" }),
        serde_json::json!({ "name": "" }),
        serde_json::json!({ "name": "web\u{200e}" }),
        serde_json::json!({ "name": "web\u{11a8}" }),
        serde_json::json!({ "agent": "lead", "role": "x".repeat(20_001) }),
        serde_json::json!({ "agent": "!!" }),
        serde_json::json!({ "role": "Plan the work" }),
    ];
    for (n, item) in items.iter().enumerate() {
        let id = format!("00{n:02}");
        wanted(&id, &web, item.clone());
        take(&mut app);
        assert!(!reply(&id)[0].ok, "{item}");
    }
    wanted("0098", &web.join("gone"), serde_json::json!({}));
    request(
        "0099",
        &serde_json::json!({
            "repo": web, "reply_by": crate::util::now() + 60,
            "items": [{ "kind": "project" }, { "kind": "ticket", "key": "ENG-90" }],
        }),
    );
    take(&mut app);
    assert!(reply("0098")[0].text.contains("isn't there"), "{:?}", reply("0098"));
    assert!(!reply("0099")[0].ok);
    assert!(app.asking.is_empty() && !is_project(&app, &web));
}

/// Enter typed ahead, and Enter before the whole of a long path has been on screen, add nothing.
#[test]
fn enter_waits_for_the_dialog_and_for_the_whole_folder() {
    let mut app = acme_app();
    let deep = folder(&["a-long-folder-name-of-forty-characters-xx"; 12].join("/"));
    wanted("0001", &deep, serde_json::json!({}));
    take(&mut app);
    app.ask_next();
    draw(&mut app, 100, 60);
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)), "typed ahead");
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)), "typed ahead");

    let Mode::ConfirmAgent(ask) = &mut app.mode else { unreachable!() };
    ask.shown = ago(crate::app::ASK_ARMS.as_secs_f32()).unwrap();
    // Drawn above on a screen it fits, which counts as seen: start over on one it doesn't.
    let at = crate::app::look_within(&deep, crate::app::LOOK_LIMIT).unwrap();
    let fresh = app.project_asked(&ask_request(&deep), &at).unwrap();
    let Mode::ConfirmAgent(ask) = &mut app.mode else { unreachable!() };
    ask.project = Some(fresh);
    let screen = draw(&mut app, 60, 20);
    assert!(screen.contains("after the whole folder"), "{screen}");
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)), "added before the folder was read");
    // The end alone isn't the whole of it.
    app.on_key(key(KeyCode::End));
    let screen = draw(&mut app, 60, 20);
    assert!(screen.contains("after the whole folder"), "{screen}");
    app.on_key(key(KeyCode::Home));
    draw(&mut app, 60, 20);
    let mut screen = String::new();
    for _ in 0..20 {
        app.on_key(key(KeyCode::PageDown));
        screen = draw(&mut app, 60, 20);
    }
    assert!(screen.contains("Enter add") && !screen.contains("after the"), "{screen}");
    approve(&mut app);
    assert!(is_project(&app, &deep));
}

/// A folder around the home folder is named as that, not as a folder like another.
#[test]
fn a_folder_around_the_home_folder_is_named_as_one() {
    let mut app = acme_app();
    wanted("0001", Path::new("/"), serde_json::json!({ "name": "all" }));
    let screen = asked(&mut app);
    assert!(screen.contains("A folder with your whole home folder in it"), "{screen}");
    assert!(!screen.contains("Folder, "), "{screen}");
    assert_eq!(screen.contains("sandboxed"), cfg!(target_os = "linux"), "{screen}");
}

fn git(dir: &Path, args: &[&str]) {
    let done = std::process::Command::new("git").arg("-C").arg(dir).args(args).status();
    assert!(done.unwrap().success(), "git {args:?}");
}

fn pipe(at: &Path) {
    let done = std::process::Command::new("mkfifo").arg(at).status();
    assert!(done.unwrap().success());
}

/// git prints a line break in a path as it is, so read by lines the repository's folder would be
/// cut at it, here to a link that leads to another folder: the dialog would show the link's path
/// and add the folder it leads to.
#[test]
fn a_line_break_in_a_repositorys_path_shows_no_other_folder() {
    use std::os::unix::fs::symlink;
    let mut app = acme_app();
    let (private, public) = (folder("private"), folder("public"));
    let repo = public.join("web\ng");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "--bare"]);
    // A `.git` file can't name a path with a line break in it, so through a link.
    symlink(&repo, public.join("l")).unwrap();
    symlink(&private, public.join("web")).unwrap();
    let to = format!("gitdir: {}\n", public.join("l").display());
    std::fs::write(private.join(".git"), to).unwrap();
    for (id, path) in [("0001", private.clone()), ("0002", public.join("web"))] {
        wanted(id, &path, lead());
        take(&mut app);
        let said = &reply(id)[0];
        assert!(!said.ok && said.text.contains("leads to"), "{said:?}");
    }
    assert!(app.asking.is_empty());
    // The repository itself is shown by its whole path, the line break written out.
    wanted("0003", &repo, serde_json::json!({ "name": "web" }));
    assert!(asked(&mut app).contains("web\\ng"));
}

/// `look_within` with a git too old for `-z`, whose answer is cut to the link `web`.
fn cut_to_a_link(
    folder: &Path,
    _: std::time::Duration,
) -> Result<crate::app::projects::Looked, String> {
    crate::app::projects::look_at(folder, |_| Ok(Some(store::scratch::dir().join("web"))))
}

/// The same where git can't print the path whole: the dialog shows, and warns about, the folder
/// the link leads to, never the link.
#[test]
fn a_repositorys_path_cut_to_a_link_shows_the_folder_it_leads_to() {
    let mut app = acme_app();
    std::fs::create_dir_all(store::scratch::dir()).unwrap();
    std::os::unix::fs::symlink("/", store::scratch::dir().join("web")).unwrap();
    app.looks.look = cut_to_a_link;
    wanted("0001", Path::new("/"), serde_json::json!({ "name": "web" }));
    let screen = asked(&mut app);
    assert!(screen.contains("A folder with your whole home folder in it"), "{screen}");
    assert!(screen.contains("│ / ") && !screen.contains("/web"), "{screen}");
    approve(&mut app);
    assert!(is_project(&app, Path::new("/")));
}

/// A repository whose configuration holds git up for ever, which a session can make: the look
/// ends at git's limit, off the UI thread, and it isn't taken for a plain folder.
#[test]
fn a_repository_that_holds_git_up_is_refused() {
    let mut app = acme_app();
    let web = folder("web");
    git(&web, &["init", "-q"]);
    pipe(&web.join("hold"));
    git(&web, &["config", "include.path", &web.join("hold").display().to_string()]);
    app.looks.limit = std::time::Duration::from_millis(300);
    left("0001", &web, None, serde_json::json!({}), 60);
    take(&mut app);
    let said = &reply("0001")[0];
    assert!(!said.ok && said.text.contains("git didn't answer in time"), "{said:?}");
    assert!(!is_project(&app, &web));
}

/// `look_within` on a file system that hangs: it waits until the test writes to the folder's
/// `hold`, a pipe.
fn hangs(
    folder: &Path,
    limit: std::time::Duration,
) -> Result<crate::app::projects::Looked, String> {
    let _ = std::fs::read(folder.join("hold"));
    crate::app::look_within(folder, limit)
}

fn release(folder: &Path) {
    std::fs::write(folder.join("hold"), "").unwrap();
}

/// A folder that never answers is given up on, its late answer changes nothing, and once a few
/// hang no more are started.
#[test]
fn a_folder_that_never_answers_is_given_up_on() {
    let mut app = acme_app();
    app.looks.look = hangs;
    let hung: Vec<PathBuf> = ["a", "b", "c", "d"].iter().map(|n| folder(n)).collect();
    for (n, dir) in hung.iter().enumerate() {
        pipe(&dir.join("hold"));
        left(&format!("000{n}"), dir, None, serde_json::json!({}), 60);
    }
    app.take_inbox();
    assert!(!answered("0000"), "taken without waiting for the folder");
    app.looks.limit = std::time::Duration::ZERO;
    for n in 0..3 {
        assert!(!answered(&format!("000{n}")), "one at a time");
        app.watch_looks();
        let said = &reply(&format!("000{n}"))[0];
        assert!(!said.ok && said.text.contains("didn't answer in time"), "{said:?}");
    }
    let said = &reply("0003")[0];
    assert!(!said.ok && said.text.contains("other folders that don't answer"), "{said:?}");
    // The three answer at last: nothing is added, and folders are looked at again.
    app.looks.limit = std::time::Duration::from_secs(10);
    for dir in &hung[..3] {
        release(dir);
        settle(&mut app);
        assert!(!is_project(&app, dir));
    }
    app.looks.look = crate::app::look_within;
    left("0004", &hung[3], None, serde_json::json!({}), 60);
    // A thread ends a moment after its message.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.looks.stuck() > 0 && std::time::Instant::now() < until {
        std::thread::yield_now();
    }
    take(&mut app);
    assert!(is_project(&app, &hung[3]));
}

/// While an approved project is looked at again, the next request's dialog waits, and the user is
/// told when it takes a while.
#[test]
fn an_approval_is_looked_at_before_the_next_dialog() {
    let mut app = acme_app();
    let (web, api) = (folder("web"), folder("api"));
    pipe(&web.join("hold"));
    wanted("0001", &web, serde_json::json!({}));
    wanted("0002", &api, serde_json::json!({}));
    asked(&mut app);
    app.looks.look = hangs;
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal));
    app.ask_next();
    assert!(matches!(app.mode, Mode::Normal), "asked about the next one before this is added");
    assert!(!is_project(&app, &web) && !answered("0001"));
    app.looks.began(ago(2.0).unwrap());
    app.watch_looks();
    assert!(toast(&app).unwrap().contains("again before it's added"));
    release(&web);
    settle_until(&mut app, |app| app.looks.done());
    assert!(is_project(&app, &web) && reply("0001")[0].ok);
    app.ask_next();
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)));
}

/// What waits is only in taskman's memory, so a quit answers it: in the dialog, behind it, and
/// while its folder is looked at. So for a session's new ticket.
#[test]
fn a_quit_answers_the_requests_that_wait() {
    let mut app = acme_app();
    let (web, api, docs) = (folder("web"), folder("api"), folder("docs"));
    wanted("0001", &web, lead());
    wanted("0002", &api, serde_json::json!({}));
    asked(&mut app);
    request(
        "0003",
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "reply_by": crate::util::now() + 60,
            "items": [{ "kind": "new", "title": "One" }, { "kind": "new", "title": "Two" }],
        }),
    );
    pipe(&docs.join("hold"));
    app.looks.look = hangs;
    wanted("0004", &docs, serde_json::json!({}));
    app.take_inbox();
    app.stop_sessions();
    for (id, lines) in [("0001", 1), ("0002", 1), ("0003", 2), ("0004", 1)] {
        let said = reply(id);
        assert_eq!(said.len(), lines, "{said:?}");
        let closed = |l: &add::Line| !l.ok && l.text.starts_with("taskman closed before");
        assert!(said.iter().all(closed), "{said:?}");
    }
    release(&docs);
    settle(&mut app);
    assert!([web, api, docs].iter().all(|dir| !is_project(&app, dir)));
}

/// A project whose saved name has a character that doesn't show has the name it looks like.
#[test]
fn a_name_that_looks_like_a_projects_is_taken() {
    let mut app = acme_app();
    app.projects[0].name = "si\u{200b}te".into();
    wanted("0001", &folder("web"), serde_json::json!({ "name": "site" }));
    take(&mut app);
    assert!(reply("0001")[0].text.contains("another project has that name"));
}

/// The whole of a long role can be read, and the dialog says which CLI starts.
#[test]
fn a_long_role_scrolls_to_its_end() {
    let mut app = acme_app();
    let role = format!("{}The very end", "Plan the work.\n".repeat(200));
    let web = folder("web");
    request(
        "0001",
        &serde_json::json!({
            "repo": web, "from": "✦ lead (acme)", "cli": "codex",
            "reply_by": crate::util::now() + 60,
            "items": [{ "kind": "project", "agent": "lead", "role": role }],
        }),
    );
    let screen = asked(&mut app);
    assert!(screen.contains("starts at once in Codex, with this role"), "{screen}");
    assert!(screen.contains("more lines") && !screen.contains("The very end"), "{screen}");
    app.on_key(key(KeyCode::End));
    let screen = draw(&mut app, 100, 40);
    assert!(screen.contains("The very end"), "{screen}");
    approve(&mut app);
    let tv = &app.tickets[index(&app, "web-lead")];
    assert_eq!((tv.t.cli, tv.t.role.as_deref()), (store::Cli::Codex, Some(role.as_str())));
}
