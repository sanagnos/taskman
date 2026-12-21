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

/// The dialog for the next project asked for, drawn, as if it had been open a while; its screen.
fn asked(app: &mut App) -> String {
    app.take_inbox();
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

    app.on_key(key(KeyCode::Enter));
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
    app.take_inbox();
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
    app.take_inbox();
    assert!(is_project(&app, &web) && !is_project(&app, &api));
    assert_eq!(toast(&app), Some("Added project web while taskman was closed"));
    asked(&mut app);
    app.on_key(key(KeyCode::Enter));
    assert!(is_project(&app, &api));
    // One that can't be added has nobody waiting to hear so, so the user does.
    left("0003", &web, Some("✦ lead (acme)"), serde_json::json!({}), -1);
    app.take_inbox();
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
    app.on_key(key(KeyCode::Enter));
    assert!(!is_project(&app, &web) && !is_project(&app, &private));
    assert!(!app.tickets.iter().any(|tv| tv.t.agent.as_deref() == Some("web-lead")));
    let lines = reply("0001");
    assert!(!lines[0].ok && lines[0].text.contains("leads to"), "{lines:?}");
    // Nor is a link sent as the folder, before anyone is asked.
    wanted("0002", &web, serde_json::json!({}));
    app.take_inbox();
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
    app.on_key(key(KeyCode::Enter));
    assert!(!is_project(&app, &web));
    assert!(reply("0001")[0].text.contains("isn't as it was"), "{:?}", reply("0001"));
    // Asked again, the dialog says what it is now.
    wanted("0002", &web, serde_json::json!({}));
    assert!(asked(&mut app).contains("Folder, a git repository"));
    app.on_key(key(KeyCode::Enter));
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
    app.on_key(key(KeyCode::Enter));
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
    app.take_inbox();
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
        serde_json::json!({ "agent": "!!" }),
        serde_json::json!({ "role": "Plan the work" }),
    ];
    for (n, item) in items.iter().enumerate() {
        let id = format!("000{n}");
        wanted(&id, &web, item.clone());
        app.take_inbox();
        assert!(!reply(&id)[0].ok, "{item}");
    }
    wanted("0008", &web.join("gone"), serde_json::json!({}));
    request(
        "0009",
        &serde_json::json!({
            "repo": web, "reply_by": crate::util::now() + 60,
            "items": [{ "kind": "project" }, { "kind": "ticket", "key": "ENG-90" }],
        }),
    );
    app.take_inbox();
    assert!(reply("0008")[0].text.contains("isn't there"), "{:?}", reply("0008"));
    assert!(!reply("0009")[0].ok);
    assert!(app.asking.is_empty() && !is_project(&app, &web));
}

/// Enter typed ahead, and Enter before the whole of a long path has been on screen, add nothing.
#[test]
fn enter_waits_for_the_dialog_and_for_the_whole_folder() {
    let mut app = acme_app();
    let deep = folder(&["a-long-folder-name-of-forty-characters-xx"; 12].join("/"));
    wanted("0001", &deep, serde_json::json!({}));
    app.take_inbox();
    app.ask_next();
    draw(&mut app, 100, 60);
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)), "typed ahead");
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)), "typed ahead");

    let Mode::ConfirmAgent(ask) = &mut app.mode else { unreachable!() };
    ask.shown = ago(crate::app::ASK_ARMS.as_secs_f32()).unwrap();
    // Drawn above on a screen it fits, which counts as seen: start over on one it doesn't.
    let fresh = app.project_asked(&ask_request(&deep)).unwrap();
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
    app.on_key(key(KeyCode::Enter));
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
