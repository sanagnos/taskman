use super::*;
use crate::app::projects::{FirstAgent, NotNew};

// ---- the project forms: sign in, then pick the project or team -----------------------------

/// The labels of the Settings form's fields shown.
fn shown(app: &App) -> Vec<&'static str> {
    settings_form(app).fields.iter().filter(|f| !f.hidden).map(|f| f.label).collect()
}

fn hint_of(app: &App, label: &str) -> String {
    settings_form(app).field(label).unwrap().hint.clone()
}

fn listed_under(app: &App, label: &str) -> Vec<String> {
    settings_form(app).field(label).unwrap().list.lines.clone()
}

/// The project saved last, as tickets.json has it.
fn saved_tracker() -> store::Tracker {
    saved().projects.last().and_then(|p| p.tracker.clone()).unwrap()
}

#[test]
fn a_new_jira_project_signs_in_then_lists_the_projects_to_pick_from() {
    let mut app = offline(Saved::default());
    let stub = with_keychain(&mut app);
    new_project(&mut app, "Jira");
    // The site, then a new account's own fields in the same form: no second form.
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Site", "Account", "Email", "Keep in", "Token", "Project"]
    );
    assert_eq!(field(&app, "Account"), "+ new account");
    assert!(hint_of(&app, "Account").starts_with("taskman never saves your token in its files"));
    assert!(hint_of(&app, "Project").starts_with("listed once taskman can sign in"));
    fill(&mut app, "Site", "example.atlassian.net");
    fill(&mut app, "Email", "dana@example.com");
    fill(&mut app, "Token", "ATATT-mock-1");
    // Nothing is asked while the sign-in is typed; leaving the token lists the projects.
    assert!(settings_form(&app).choices.is_none());
    app.on_key(key(KeyCode::Tab));
    assert_eq!(settings_form(&app).fields[settings_form(&app).focus].label, "Project");
    assert_eq!(listed_under(&app, "Project"), ["Listing the projects this account can see…"]);
    answer_choices(&mut app, Ok(&ENG_OPS));
    assert_eq!(listed_under(&app, "Project"), ["ENG  Engineering", "OPS  Operations"]);
    // Typing narrows them, by key or name; ↓ picks.
    type_text(&mut app, "oper");
    assert_eq!(listed_under(&app, "Project"), ["OPS  Operations"]);
    app.on_key(ctrl('u'));
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    assert!(config_file().is_empty());

    // Enter: the token goes to the keychain, read back and tested; then both are saved.
    app.on_key(key(KeyCode::Enter));
    answer_check(&mut app, Ok(("Dana Reyes", "")));
    assert_eq!(
        toast(&app),
        Some("Added project web · ✓ Connected to example.atlassian.net as Dana Reyes")
    );
    let a = &store::load_config().unwrap().accounts[0];
    assert_eq!(
        (a.id.as_str(), a.email.as_str(), a.site.as_str(), a.token.as_str()),
        ("jira-1", "dana@example.com", "https://example.atlassian.net", "keychain:jira-1")
    );
    assert_eq!(crate::keychain::Keychain::os().read("jira-1"), Ok("ATATT-mock-1".into()));
    assert!(!config_file().contains("ATATT"));
    let calls = std::fs::read_to_string(stub.join("calls")).unwrap();
    assert!(!calls.contains("ATATT"), "the token was an argument: {calls}");
    let t = saved_tracker();
    assert_eq!(
        (t.provider, t.site.as_str(), t.key.as_str(), t.account.as_deref()),
        (store::Provider::Jira, "https://example.atlassian.net", "OPS", Some("jira-1"))
    );
    // And the Add form opens on it.
    assert!(matches!(&app.mode, Mode::Form(f) if f.value("Project") == "web"));
}

#[test]
fn a_saved_account_that_fits_is_picked_and_lists_at_once() {
    let mut app = acme_app();
    new_project(&mut app, "Linear");
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Workspace", "Account", "Keep in", "Token", "Team"]
    );
    fill(&mut app, "Workspace", "acme");
    // acme's key is for this workspace: picked, and its fields go.
    assert_eq!(field(&app, "Account"), "acme · env:ACME_LINEAR_TOKEN");
    assert_eq!(shown(&app), ["Path", "Tracker", "Workspace", "Account", "Team"]);
    app.on_key(key(KeyCode::Tab));
    answer_choices(&mut app, Ok(&ENG_OPS));
    fill(&mut app, "Team", "ops");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(toast(&app), Some("Added project web"));
    let t = saved_tracker();
    assert_eq!(
        (t.site.as_str(), t.key.as_str(), t.account.as_deref()),
        ("acme", "OPS", Some("linear-1"))
    );
    assert_eq!(app.config.accounts.len(), 1);
}

/// A new account in a project form waits for the keychain check too, then offers what it found.
#[test]
fn a_new_account_in_a_project_form_waits_for_the_keychain_check() {
    let mut app = offline(Saved::default());
    app.keychain_probed = false;
    new_project(&mut app, "Jira");
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Site", "Account", "Email", "Read from", "Project"]
    );
    app.tx.send(Msg::Keychain(None)).unwrap();
    app.drain_messages();
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Site", "Account", "Email", "Keep in", "Token", "Project"]
    );
    assert_eq!(field(&app, "Keep in"), "File");
    assert!(hint_of(&app, "Account").starts_with("taskman never saves your token in config.json"));
}

#[test]
fn a_saved_account_picked_brings_its_workspace() {
    let mut app = acme_app();
    new_project(&mut app, "Linear");
    assert_eq!(field(&app, "Account"), "+ new account");
    choose(&mut app, "Account", "acme · env:ACME_LINEAR_TOKEN");
    assert_eq!(field(&app, "Workspace"), "acme");
}

#[test]
fn a_list_that_fails_says_why_and_takes_a_key_typed() {
    let mut app = offline(Saved::default());
    new_project(&mut app, "Jira");
    fill(&mut app, "Site", "example.atlassian.net");
    fill(&mut app, "Email", "dana@example.com");
    choose(&mut app, "Keep in", "Variable or command");
    fill(&mut app, "Read from", "env:TASKMAN_TEST_UNSET_TOKEN");
    app.on_key(key(KeyCode::Tab));
    answer_choices(&mut app, Err("Jira request failed: network unreachable"));
    let hint = hint_of(&app, "Project");
    assert!(
        hint.starts_with("Couldn't list the projects: Jira request failed: network unreachable.")
            && hint.contains("Type its key (ENG for ENG-12) to save without the list"),
        "{hint}"
    );
    assert!(listed_under(&app, "Project").is_empty());
    type_text(&mut app, "eng");
    app.on_key(key(KeyCode::Enter));
    answer_check(&mut app, Ok(("Dana Reyes", "")));
    assert_eq!(saved_tracker().key, "ENG");
    assert_eq!(store::load_config().unwrap().accounts[0].token, "env:TASKMAN_TEST_UNSET_TOKEN");
}

#[test]
fn a_connection_that_fails_saves_on_a_second_enter() {
    let mut app = offline(Saved::default());
    new_project(&mut app, "Jira");
    fill(&mut app, "Site", "example.atlassian.net");
    fill(&mut app, "Email", "dana@example.com");
    choose(&mut app, "Keep in", "Variable or command");
    fill(&mut app, "Read from", "env:TASKMAN_TEST_UNSET_TOKEN");
    fill(&mut app, "Project", "ENG");
    app.on_key(key(KeyCode::Enter));
    answer_check(&mut app, Err("Jira rejected the credentials (check the email and API token)"));
    assert_eq!(
        form_error(&app).as_deref(),
        Some(
            "Jira rejected the credentials (check the email and API token). Or pick File under Keep in and paste the token there. Fix it, or press Enter again to save anyway."
        )
    );
    assert!(config_file().is_empty(), "saved before the second Enter");
    app.on_key(key(KeyCode::Enter));
    let t = toast(&app).unwrap();
    assert!(
        t.starts_with("Added project web · Saved the account without a working connection"),
        "{t}"
    );
    assert_eq!(saved_tracker().account.as_deref(), Some("jira-1"));
}

#[test]
fn a_key_none_of_the_listed_is_saved_on_a_second_enter() {
    let mut app = acme_app();
    new_project(&mut app, "Linear");
    fill(&mut app, "Workspace", "acme");
    app.on_key(key(KeyCode::Tab));
    answer_choices(&mut app, Ok(&ENG_OPS));
    fill(&mut app, "Team", "QA");
    assert_eq!(
        hint_of(&app, "Team"),
        "none of the teams this account can see; Enter saves QA as typed"
    );
    submit(&mut app);
    assert_eq!(
        form_error(&app).as_deref(),
        Some(
            "QA isn't one of the 2 teams this account can see. Pick one from the list, or press Enter again to save anyway."
        )
    );
    app.on_key(key(KeyCode::Enter));
    assert_eq!(saved_tracker().key, "QA");
}

#[test]
fn the_linear_token_page_follows_the_workspace_typed() {
    let page = |app: &App| settings_form(app).field("Read from").unwrap().links[0].2.clone();
    // In a project form, from its Workspace.
    let mut app = acme_app();
    new_project(&mut app, "Linear");
    assert_eq!(page(&app), "https://linear.app/<workspace>/settings/account/security");
    fill(&mut app, "Workspace", "globex");
    assert_eq!(page(&app), "https://linear.app/globex/settings/account/security");
    app.on_key(key(KeyCode::Backspace));
    assert_eq!(page(&app), "https://linear.app/globe/settings/account/security");
    // In an account form, from its Site.
    let mut app = acme_app();
    prefix(&mut app, KeyCode::Char('A'));
    app.on_key(key(KeyCode::Up));
    app.on_key(key(KeyCode::Right));
    assert_eq!(page(&app), "https://linear.app/<workspace>/settings/account/security");
    fill(&mut app, "Site", "globex");
    assert_eq!(page(&app), "https://linear.app/globex/settings/account/security");
}

#[test]
fn a_new_linear_account_is_the_workspaces_and_lists_its_teams() {
    let mut app = acme_app();
    new_project(&mut app, "Linear");
    fill(&mut app, "Workspace", "globex");
    assert_eq!(field(&app, "Account"), "+ new account");
    // No email for Linear, and a key of its own for a second workspace.
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Workspace", "Account", "Keep in", "Token", "Team"]
    );
    choose(&mut app, "Keep in", "Variable or command");
    assert_eq!(
        shown(&app),
        ["Path", "Tracker", "Workspace", "Account", "Keep in", "Read from", "Team"]
    );
    assert!(hint_of(&app, "Read from").starts_with("env:LINEAR_API_KEY reads"));
    fill(&mut app, "Read from", "env:TASKMAN_TEST_UNSET_KEY");
    app.on_key(key(KeyCode::Tab));
    answer_choices(&mut app, Ok(&[("WEB", "Website")]));
    // The only team is picked.
    assert_eq!(field(&app, "Team"), "WEB");
    assert_eq!(hint_of(&app, "Team"), "Website");
    app.on_key(key(KeyCode::Enter));
    answer_check(&mut app, Ok(("Dana Reyes", "initech")));
    assert_eq!(
        form_error(&app).as_deref(),
        Some(
            "This key belongs to the workspace initech, not globex. Or pick File under Keep in and paste the token there. Fix it, or press Enter again to save anyway."
        )
    );
    // Another key: the list was for the old one, so it goes, and the team typed stays.
    fill(&mut app, "Read from", "env:TASKMAN_TEST_UNSET_KEY_2");
    assert!(settings_form(&app).choices.is_none());
    app.on_key(key(KeyCode::Enter));
    answer_check(&mut app, Ok(("Dana Reyes", "globex")));
    assert_eq!(toast(&app), Some("Added project web · ✓ Connected to Linear globex as Dana Reyes"));
    let a = &store::load_config().unwrap().accounts[1];
    assert_eq!(
        (a.id.as_str(), a.site.as_str(), a.token.as_str()),
        ("linear-2", "globex", "env:TASKMAN_TEST_UNSET_KEY_2")
    );
    let t = saved_tracker();
    assert_eq!(
        (t.site.as_str(), t.key.as_str(), t.account.as_deref()),
        ("globex", "WEB", Some("linear-2"))
    );
}

#[test]
fn github_issues_and_local_files_suggest_a_prefix() {
    let mut app = offline(Saved::default());
    let dir = store::state_dir().join("web");
    std::fs::create_dir_all(&dir).unwrap();
    sh(&dir, "git init -q && git remote add origin git@github.com:acme/storefront.git");
    let board = crate::local::board(&dir, crate::local::FOLDER);
    crate::local::ensure_columns(&board).unwrap();
    std::fs::write(board.join("todo/OPS-3-fix-login.md"), "# Fix login\n").unwrap();
    prefix(&mut app, KeyCode::Char('P'));
    fill(&mut app, "Path", &dir.display().to_string());
    // GitHub Issues: from the repository's name; no account and nothing listed.
    choose(&mut app, "Tracker", "GitHub Issues");
    assert_eq!(field(&app, "Ticket prefix"), "STO");
    assert_eq!(shown(&app), ["Path", "Tracker", "Ticket prefix"]);
    // Local files: the prefix the board's tickets use already.
    choose(&mut app, "Tracker", "Local files");
    assert_eq!(field(&app, "Ticket prefix"), "OPS");
    // One typed stays.
    fill(&mut app, "Ticket prefix", "WP");
    choose(&mut app, "Tracker", "GitHub Issues");
    assert_eq!(field(&app, "Ticket prefix"), "WP");
}

#[test]
fn a_projects_settings_list_its_teams_and_change_the_prefix() {
    let mut app = acme_app();
    app.open_settings(crate::app::SettingsItem::Project(0), false);
    assert_eq!(field(&app, "Team"), "ENG");
    assert!(settings_form(&app).choices.is_none(), "listed before editing");
    // Editing: its account can sign in, so the teams are listed at once.
    app.on_key(key(KeyCode::Enter));
    answer_choices(&mut app, Ok(&ENG_OPS));
    assert_eq!(hint_of(&app, "Team"), "Engineering");
    focus(&mut app, "Team");
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    // Leaving the field takes the one highlighted.
    app.on_key(key(KeyCode::Tab));
    assert_eq!(field(&app, "Team"), "OPS");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved acme"));
    let t = saved().projects[0].tracker.clone().unwrap();
    assert_eq!((t.key.as_str(), t.account.as_deref()), ("OPS", Some("linear-1")));
}

/// A project's own gh account is picked among those gh is logged into on its host, saved by its
/// login, and shown when gh no longer lists it; gh's active account saves none.
#[test]
fn a_projects_gh_account_is_one_gh_is_logged_into() {
    let mut app = acme_app();
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    assert_eq!(field(&app, "gh account"), "gh's active account");
    // Listed only once the row is focused: gh checks each account with GitHub.
    assert!(hint_of(&app, "gh account").ends_with("gh's accounts on github.com are listed here"));
    assert!(app.gh_accounts.is_empty());
    focus(&mut app, "gh account");
    assert_eq!(hint_of(&app, "gh account"), "listing gh's accounts on github.com…");
    gh_lists(&mut app, "github.com", &["you", "you-work"]);
    let choices = &settings_form(&app).field("gh account").unwrap().choices;
    assert_eq!(choices, &["gh's active account", "you · active in gh", "you-work"]);
    assert!(hint_of(&app, "gh account").starts_with("←/→ to pick"));
    app.on_key(key(KeyCode::Right));
    app.on_key(key(KeyCode::Right));
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved acme"));
    assert_eq!(saved().projects[0].github_account.as_deref(), Some("you-work"));
    assert_eq!(field(&app, "gh account"), "you-work");
    // Whether the PR panel can show PRs as the new account is checked again: here, of a folder
    // that isn't there, so not a git repository (and gh isn't run).
    let acme = std::path::PathBuf::from("/src/acme");
    settle_until(&mut app, |a| a.gh(&acme) == crate::github::Gh::NotGit);
    app.github.insert(acme, crate::github::Gh::Ready);

    // Logged out of since: still the project's, and said to be logged out.
    gh_lists(&mut app, "github.com", &["you"]);
    assert_eq!(field(&app, "gh account"), "you-work · not logged in");
    // Another host's listing changes nothing here.
    gh_lists(&mut app, "git.acme.test", &["other"]);
    assert_eq!(field(&app, "gh account"), "you-work · not logged in");

    app.on_key(key(KeyCode::Enter));
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    focus(&mut app, "gh account");
    app.on_key(key(KeyCode::Right));
    assert_eq!(field(&app, "gh account"), "gh's active account");
    submit(&mut app);
    assert_eq!(saved().projects[0].github_account, None);
    let file = std::fs::read_to_string(store::state_dir().join("tickets.json")).unwrap();
    assert!(!file.contains("github_account"), "{file}");
}

/// Asking gh again keeps what it said last on show, so a pick isn't cut short; a project whose
/// remote isn't read for its PR panel reads it for the gh account only once the row is focused.
#[test]
fn gh_accounts_stay_listed_while_gh_is_asked_again() {
    let mut app = acme_app();
    let acme = std::path::PathBuf::from("/src/acme");
    // No GitHub remote as far as the check could tell: a GitHub Enterprise host gh isn't logged
    // into says that too, so its host is read as well.
    app.github.insert(acme.clone(), crate::github::Gh::NoRemote);
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    assert_eq!(settings_form(&app).gh_host, None);
    assert!(hint_of(&app, "gh account").ends_with("gh's accounts are listed here"));
    focus(&mut app, "gh account");
    assert_eq!(settings_form(&app).gh_host.as_deref(), Some("github.com"));
    // A folder that isn't a repository has its host with the form: it needs no git.
    app.github.insert(acme.clone(), crate::github::Gh::NotGit);
    assert_eq!(app.project_settings_form(0).gh_host.as_deref(), Some("github.com"));
    app.github.insert(acme.clone(), crate::github::Gh::NoRemote);
    gh_lists(&mut app, "github.com", &["you", "you-work"]);
    // Listed a while ago: focus coming back asks again, and the list stays meanwhile.
    app.gh_accounts.get_mut("github.com").unwrap().at = None;
    app.on_key(key(KeyCode::Tab));
    focus(&mut app, "gh account");
    assert!(app.gh_accounts["github.com"].listing);
    let choices = &settings_form(&app).field("gh account").unwrap().choices;
    assert_eq!(choices, &["gh's active account", "you · active in gh", "you-work"]);
    assert!(hint_of(&app, "gh account").starts_with("←/→ to pick"));
}

/// A saved gh account that isn't a GitHub login, edited in by hand, says so where the PR panel
/// would be.
#[test]
fn a_gh_account_that_isnt_a_login_says_so() {
    let mut app = acme_app();
    let acme = std::path::PathBuf::from("/src/acme");
    app.projects[0].github_account = Some("--you".into());
    app.github.insert(acme.clone(), crate::github::Gh::NotAccount);
    let why = "--you isn't a GitHub login: pick the project's gh account again in its settings";
    assert_eq!(app.no_pr_panel(&acme), why);
    let note = app.project_settings_form(0).note.unwrap_or_default();
    assert!(note.contains(&format!("No PR panel: {why}")), "{note}");
    app.projects[0].github_account = Some("you-gone".into());
    let why = format!("{}, then ctrl+a r", crate::github::Gh::NotAccount.why());
    assert_eq!(app.no_pr_panel(&acme), why);
}

/// A gh that can't list its accounts says why, and keeps the project's own.
#[test]
fn a_gh_that_cant_list_its_accounts_says_why() {
    let mut app = acme_app();
    app.projects[0].github_account = Some("you-work".into());
    app.open_settings(crate::app::SettingsItem::Project(0), false);
    assert_eq!(field(&app, "gh account"), "you-work");
    let e = crate::gh_auth::TOO_OLD.to_string();
    gh_lists_failed(&mut app, "github.com", &e);
    assert_eq!(field(&app, "gh account"), "you-work");
    assert_eq!(hint_of(&app, "gh account"), e);
    gh_lists(&mut app, "github.com", &[]);
    assert_eq!(
        hint_of(&app, "gh account"),
        "gh isn't logged in on github.com; run gh auth login --hostname github.com"
    );
}

/// A readiness check made for the account a project had before it changed is dropped: it says
/// nothing of the account it has now.
#[test]
fn a_check_for_a_projects_old_gh_account_is_dropped() {
    let mut app = acme_app();
    let acme = std::path::PathBuf::from("/src/acme");
    app.projects[0].github_account = Some("you-work".into());
    let check = |login: Option<&str>, gh| Msg::Gh(acme.clone(), login.map(String::from), None, gh);
    app.tx.send(check(None, crate::github::Gh::LoggedOut)).unwrap();
    app.drain_messages();
    assert_eq!(app.gh(&acme), crate::github::Gh::Ready);
    app.tx.send(check(Some("you-work"), crate::github::Gh::NotAccount)).unwrap();
    app.drain_messages();
    assert_eq!(app.gh(&acme), crate::github::Gh::NotAccount);
}

/// Fields a newer taskman wrote survive a project saved from its settings, which rebuilds the
/// project, and the save that writes the rest of tickets.json with it.
#[test]
fn saving_a_project_keeps_fields_this_build_doesnt_know() {
    use serde_json::{Value, json};
    let unknown = |v: Value| -> store::Extra { serde_json::from_value(v).unwrap() };
    let mut app = acme_app();
    app.unknown = unknown(json!({ "layout": { "sidebar": 30 } }));
    let acme = &mut app.projects[0];
    acme.extra = unknown(json!({ "colour": "teal" }));
    acme.note_closed("ENG-40");
    acme.worktrees.extra = unknown(json!({ "sparse": ["src"] }));
    acme.tracker.as_mut().unwrap().extra = unknown(json!({ "team_id": "t-1" }));
    app.tickets[2].t.extra = unknown(json!({ "priority": 2 }));
    app.prefs.extra = unknown(json!({ "theme": "light" }));
    app.open_settings(super::super::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved acme"));
    let file = std::fs::read_to_string(store::state_dir().join("tickets.json")).unwrap();
    let saved: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(saved["format"], 1);
    assert_eq!(saved["layout"], json!({ "sidebar": 30 }));
    let acme = &saved["projects"][0];
    assert_eq!((&acme["colour"], &acme["tracker"]["team_id"]), (&json!("teal"), &json!("t-1")));
    assert_eq!(acme["worktrees"], json!({ "sparse": ["src"] }));
    assert_eq!(acme["closed_tickets"], json!(["ENG-40"]));
    assert_eq!(saved["tickets"][2]["priority"], 2);
    assert_eq!(saved["ui"]["theme"], "light");
}

/// The Branch hint names whose branch names it takes, written as English does.
#[test]
fn the_branch_hint_names_the_trackers_own_names() {
    let mut app = acme_app();
    let local =
        serde_json::json!({ "provider": "local", "site": "", "folder": "workplan", "key": "WP" });
    app.projects[1].tracker = Some(serde_json::from_value(local).unwrap());
    for (p, own) in [(0, "(Linear's own)"), (1, "(Local files' own)")] {
        app.open_settings(crate::app::SettingsItem::Project(p), false);
        let hint = hint_of(&app, "Branch");
        assert!(hint.contains(own), "{hint}");
    }
}

/// A bug that panics the listing still ends it: the form says why and takes a key typed.
#[test]
fn a_list_that_panics_says_so() {
    let mut app = offline(Saved::default());
    new_project(&mut app, "Jira");
    fill(&mut app, "Site", "example.atlassian.net");
    fill(&mut app, "Email", "dana@example.com");
    choose(&mut app, "Keep in", "Variable or command");
    fill(&mut app, "Read from", "env:TASKMAN_TEST_UNSET_TOKEN");
    panicking(&mut app);
    app.on_key(key(KeyCode::Tab));
    let listing =
        |app: &App| listed_under(app, "Project") == ["Listing the projects this account can see…"];
    assert!(listing(&app));
    settle_until(&mut app, |app| !listing(app));
    let hint = hint_of(&app, "Project");
    assert!(hint.starts_with(&format!("Couldn't list the projects: {BUG}")), "{hint}");
}

/// Deleting a project removes what its tickets' sessions left in the state folder, except for a
/// session another terminal runs: its claim stays, so it can't start twice, and so does its
/// history.
#[test]
fn deleting_a_project_removes_its_sessions_files_but_not_a_held_ones() {
    let mut app = acme_app();
    let gone = left_behind("/src/acme", "ENG-52");
    let held = left_behind("/src/acme", "ENG-53");
    let other = left_behind("/src/notes", "ENG-52");
    let outside = held_outside("ENG-53");
    app.delete_project(0);
    assert!(!app.projects.iter().any(|p| p.name == "acme"));
    assert!(gone.iter().all(|f| !f.exists()));
    let [_, owner, history] = &held;
    assert!(owner.exists() && history.exists());
    assert!(other.iter().all(|f| f.exists()));
    drop(outside);
}

/// A project typed as a link into a sandboxed session's clone is refused: the folder is resolved
/// before git runs in it, and a folder at, in or around a clone is no project's.
#[test]
fn a_project_through_a_link_into_a_clone_is_refused() {
    let clone = store::state_dir().join("clones/ENG-52");
    std::fs::create_dir_all(&clone).unwrap();
    let made = std::process::Command::new("git").args(["init", "-q"]).arg(&clone).status();
    assert!(made.unwrap().success());
    let link = store::state_dir().join("link");
    std::os::unix::fs::symlink(&clone, &link).unwrap();
    let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
    (r.path, r.real) = (clone.clone(), std::fs::canonicalize(&clone).unwrap());
    crate::clone::hand_over(&[r]);
    // Projects whose `.git` leads into the clone, by a link or a `gitdir:` file.
    let by_link = store::state_dir().join("by-link");
    std::fs::create_dir_all(&by_link).unwrap();
    std::os::unix::fs::symlink(clone.join(".git"), by_link.join(".git")).unwrap();
    let by_file = store::state_dir().join("by-file");
    std::fs::create_dir_all(&by_file).unwrap();
    std::fs::write(by_file.join(".git"), format!("gitdir: {}\n", clone.join(".git").display()))
        .unwrap();
    let tried = [
        (link.clone(), "pick another folder"),
        // Its last part not there: never used as typed, which git would run in through the link.
        (link.join("new"), "isn't there"),
        (by_link, "pick another folder"),
        (by_file, "pick another folder"),
    ];
    for (path, said) in tried {
        let mut app = offline(Saved::default());
        prefix(&mut app, KeyCode::Char('P'));
        fill(&mut app, "Path", &path.display().to_string());
        app.on_key(key(KeyCode::Enter));
        let why = form_error(&app).unwrap_or_default();
        assert!(why.contains(said), "{}: {why:?}", path.display());
    }
    assert!(saved().projects.is_empty());
    crate::clone::forget_guard();
}

// ---- the Sessions section: Sandbox and what a sandboxed session may also reach ---------------

/// Sandbox shows for a project with git and a tracker; what its sandboxed sessions may also reach,
/// while it's on or the project has one; and the toolchain folders the last sandboxed start left
/// out, with why. A sandboxed project's tracker isn't taken away: there'd be no row to turn
/// Sandbox off.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_row_shows_with_git_and_a_tracker() {
    let mut app = acme_app();
    let why = "it holds a project's checkout, a worktree or a clone";
    app.left_out.insert(app.projects[0].repo.clone(), vec![("/opt".into(), why.into())]);
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    let rows = shown(&app);
    assert!(rows.contains(&"Sandbox") && !rows.contains(&"Also readable"), "{rows:?}");
    let i = index(&app, "ENG-70");
    app.tickets[i].t.sandboxed = true;
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    assert!(shown(&app).contains(&"Also readable"), "{:?}", shown(&app));
    app.tickets[i].t.sandboxed = false;
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    let said = format!("Not shown to its sessions: /opt, as {why}");
    assert!(hint_of(&app, "Sandbox").contains(&said), "{}", hint_of(&app, "Sandbox"));
    choose(&mut app, "Sandbox", "On");
    assert!(hint_of(&app, "Sandbox").contains(&said), "{}", hint_of(&app, "Sandbox"));
    let rows = shown(&app);
    assert!(rows.contains(&"Also readable") && rows.contains(&"Also reachable"), "{rows:?}");
    assert!(hint_of(&app, "Sandbox").contains("Your own hooks run outside Claude Code's sandbox"));
    // No tracker: agents only, which don't run sandboxed.
    app.open_settings(crate::app::SettingsItem::Project(1), true);
    assert!(!shown(&app).contains(&"Sandbox"));
    // Saved on, then the tracker taken away: refused.
    app.projects[0].sandboxed = true;
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    choose(&mut app, "Tracker", "None");
    assert!(!shown(&app).contains(&"Sandbox"));
    submit(&mut app);
    let why = form_error(&app).unwrap_or_default();
    assert!(why.contains("turn Sandbox off and save first"), "{why}");
    assert!(app.projects[0].tracker.is_some() && app.projects[0].sandboxed);
}

/// Turning Sandbox on is saved before anything goes by it, and refused with Folder inside the
/// checkout, on a Windows drive, or when it can't be saved. It's the default for new sessions
/// only, so a session running, in the pane or through `taskman resume`, doesn't refuse it, and
/// every session stays as it was chosen.
#[cfg(target_os = "linux")]
#[test]
fn turning_the_sandbox_on_is_saved_first_and_changes_no_session() {
    let mut app = acme_app();
    let on = |app: &mut App| {
        app.open_settings(crate::app::SettingsItem::Project(0), true);
        answer_choices(app, Ok(&[("ENG", "Engineering")]));
        choose(app, "Sandbox", "On");
        submit(app);
    };
    attach(&mut app, "ENG-52", "");
    let outside = held_outside("ENG-61");
    app.projects[0].worktrees.inside = true;
    on(&mut app);
    assert!(form_error(&app).unwrap_or_default().starts_with("Folder:"));
    app.projects[0].worktrees.inside = false;
    // A checkout on a Windows drive.
    let drives = Some(vec![std::path::PathBuf::from("/src")]);
    crate::sandbox::tests::DRIVES.set(drives);
    on(&mut app);
    crate::sandbox::tests::DRIVES.set(None);
    let why = form_error(&app).unwrap_or_default();
    assert!(why.contains("on a Windows drive"), "{why}");
    assert!(!app.projects[0].sandboxed && !saved().projects.iter().any(|p| p.sandboxed));
    // A save that fails changes nothing.
    let state = store::state_dir();
    std::fs::create_dir_all(&state).unwrap();
    if !skipped_as_root() {
        let closed = shut(&state);
        on(&mut app);
        drop(closed);
        assert!(form_error(&app).unwrap_or_default().starts_with("Not saved:"));
        assert!(!app.projects[0].sandboxed);
    }
    // Claude Code's folder, which the offer looks at once it's saved.
    std::fs::create_dir_all(store::Cli::Claude.home()).unwrap();
    on(&mut app);
    assert!(matches!(app.mode, Mode::OfferConfig(_)), "no offer made");
    assert!(app.projects[0].sandboxed && saved().projects[0].sandboxed);
    // Its sessions, running or not, stay unsandboxed, and none was claimed.
    assert!(app.tickets.iter().all(|tv| !app.sandboxed(&tv.t)));
    assert!(saved().tickets.iter().all(|t| !t.sandboxed));
    drop(outside);
    let file = std::fs::read_to_string(store::state_dir().join("tickets.json")).unwrap();
    assert!(file.starts_with(r#"{"format":3"#) || file.contains(r#""format": 3"#), "{file}");
}

/// Turning Sandbox on offers to make what Claude Code's folder lacks and to keep its links. Esc
/// does neither, and the Sandbox row says what the sessions' starts don't cover; a stray key
/// answers nothing. It's asked again as Sandbox is turned on again, and `y` then makes exactly
/// those, leaving what's there as it was, and keeps the links, and the row lists nothing.
#[cfg(target_os = "linux")]
#[test]
fn turning_the_sandbox_on_offers_to_make_what_claudes_folder_lacks() {
    let mut app = acme_app();
    let cfg = store::Cli::Claude.home();
    std::fs::create_dir_all(cfg.join("agents")).unwrap();
    std::fs::write(cfg.join("settings.json"), "{\"model\":\"opus\"}").unwrap();
    std::os::unix::fs::symlink("../dotfiles/skills", cfg.join("skills")).unwrap();
    let turn = |app: &mut App, to: &str| {
        app.open_settings(crate::app::SettingsItem::Project(0), true);
        answer_choices(app, Ok(&[("ENG", "Engineering")]));
        choose(app, "Sandbox", to);
        submit(app);
    };
    let absent = crate::sandbox::offer::absent(&cfg).unwrap();
    assert!(absent.contains(&"CLAUDE.md") && absent.contains(&"ide"));
    turn(&mut app, "On");
    let Mode::OfferConfig(offer) = &mut app.mode else { panic!("no offer: {:?}", toast(&app)) };
    assert_eq!(offer.absent, absent);
    // An Enter held or typed ahead on the form, as it opens, answers nothing.
    app.on_key(key(KeyCode::Enter));
    let Mode::OfferConfig(offer) = &mut app.mode else { panic!("answered as it opened") };
    offer.guard.quiet();
    draw(&mut app, 120, 40);
    // Nor do other keys, an Enter over links included: keeping them has a key of its own.
    for code in [KeyCode::Char('x'), KeyCode::Enter] {
        app.on_key(key(code));
        assert!(matches!(app.mode, Mode::OfferConfig(_)), "a stray key answered it");
    }
    // The Enter ended what x began, so the next key waits for a pause again.
    app.guard().unwrap().quiet();
    app.on_key(key(KeyCode::Esc));
    assert_eq!(crate::sandbox::offer::absent(&cfg).unwrap(), absent, "something was made");
    let links = vec![("skills".to_string(), "../dotfiles/skills".to_string())];
    assert!(app.projects[0].sandbox_links.is_empty(), "kept on a no");
    assert!(saved().projects[0].sandbox_links.is_empty(), "kept on a no");
    assert!(matches!(app.mode, Mode::Settings(_)));
    let hint = hint_of(&app, "Sandbox");
    assert!(hint.contains("Not in ") && hint.contains("CLAUDE.md, "), "{hint}");
    assert!(hint.contains("ide/") && hint.contains("under Claude Code's rules alone"), "{hint}");
    assert!(toast(&app).unwrap_or_default().starts_with("Not kept as yours: 1 link in "));
    // Off: no offer. On again: asked again, and y makes them.
    turn(&mut app, "Off");
    assert!(matches!(app.mode, Mode::Settings(_)));
    turn(&mut app, "On");
    let Mode::OfferConfig(offer) = &mut app.mode else { panic!("not asked again") };
    offer.guard.quiet();
    draw(&mut app, 120, 40);
    app.on_key(key(KeyCode::Char('y')));
    assert_eq!(crate::sandbox::offer::absent(&cfg).unwrap(), Vec::<&str>::new());
    assert_eq!(std::fs::read_to_string(cfg.join("settings.json")).unwrap(), "{\"model\":\"opus\"}");
    assert_eq!(std::fs::read_to_string(cfg.join("CLAUDE.md")).unwrap(), "");
    assert!(cfg.join("ide").is_dir() && cfg.join("todos").is_dir());
    let said = toast(&app).unwrap_or_default();
    assert!(said.starts_with("Kept 1 link in "), "{said}");
    assert!(said.contains(&format!("made {} empty there", absent.len())), "{said}");
    assert_eq!(app.projects[0].sandbox_links, links);
    assert!(!hint_of(&app, "Sandbox").contains("Not in "));
    // Nothing lacking now, and the link kept: nothing to ask. One that says something else is
    // asked about, and kept in its place.
    turn(&mut app, "Off");
    turn(&mut app, "On");
    assert!(matches!(app.mode, Mode::Settings(_)), "asked about nothing new");
    std::fs::remove_file(cfg.join("skills")).unwrap();
    std::os::unix::fs::symlink("../.ssh", cfg.join("skills")).unwrap();
    turn(&mut app, "Off");
    turn(&mut app, "On");
    let Mode::OfferConfig(offer) = &mut app.mode else { panic!("no offer of the links") };
    assert!(offer.absent.is_empty());
    offer.guard.quiet();
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("skills → ../.ssh (was ../dotfiles/skills)"), "{screen}");
    app.on_key(key(KeyCode::Char('y')));
    let said = toast(&app).unwrap_or_default();
    assert!(said.starts_with("Kept 1 link in ") && !said.contains("made"), "{said}");
    assert_eq!(app.projects[0].sandbox_links, [("skills".to_string(), "../.ssh".to_string())]);
    // One the user has removed since is kept no more: made again, by a session say, it's asked
    // about.
    std::fs::remove_file(cfg.join("skills")).unwrap();
    turn(&mut app, "Off");
    turn(&mut app, "On");
    assert!(saved().projects[0].sandbox_links.is_empty(), "a link that's gone is still kept");
}

/// An offer whose list doesn't fit the screen scrolls with the arrow and paging keys, which
/// answer nothing, even once it's armed; `y` still answers it, once all of it has been in view.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_offer_scrolls_a_list_that_doesnt_fit() {
    let mut app = acme_app();
    let links: Vec<_> =
        (0..20).map(|n| (format!("link{n}").into(), format!("../dotfiles/{n}").into())).collect();
    app.mode = Mode::OfferConfig(Box::new(crate::app::ConfigOffer {
        repo: "/src/acme".into(),
        cfg: store::Cli::Claude.home(),
        absent: Vec::new(),
        links,
        first: false,
        guard: {
            let mut guard = crate::app::ask::Guard::new(false);
            guard.quiet();
            guard
        },
        view: crate::app::Scroll::default(),
        seen: Default::default(),
    }));
    draw(&mut app, 80, 16);
    let view = |app: &App| match &app.mode {
        Mode::OfferConfig(offer) => offer.view,
        _ => panic!("answered by a key that scrolls"),
    };
    assert!(view(&app).max > 0, "the list fits");
    app.on_key(key(KeyCode::Down));
    assert_eq!(view(&app).top, 1);
    app.on_key(key(KeyCode::End));
    assert_eq!(view(&app).top, view(&app).max);
    app.on_key(key(KeyCode::PageUp));
    assert!(view(&app).top < view(&app).max);
    for _ in 0..20 {
        draw(&mut app, 80, 16);
        app.on_key(key(KeyCode::Char('y')));
        if !matches!(app.mode, Mode::OfferConfig(_)) {
            break;
        }
        assert!(app.projects[0].sandbox_links.is_empty());
    }
    assert!(!matches!(app.mode, Mode::OfferConfig(_)), "y didn't answer it");
    assert_eq!(app.projects[0].sandbox_links.len(), 20);
}

/// The Sandbox row names what Claude Code's folder lacked when the offer was answered and at the
/// start of each of the project's sessions still running, each once: an entry an earlier session
/// started without still shows after a later one started with it, until that session ends.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_row_names_what_each_running_session_started_without() {
    let mut app = acme_app();
    app.projects[0].sandboxed = true;
    let repo = app.projects[0].repo.clone();
    let hint = |app: &mut App| {
        app.open_settings(crate::app::SettingsItem::Project(0), true);
        hint_of(app, "Sandbox")
    };
    assert!(!hint(&mut app).contains("Not in "));
    app.offer_absent.insert(repo.clone(), vec!["CLAUDE.md".into()]);
    attach(&mut app, "ENG-52", "");
    attach(&mut app, "ENG-61", "");
    let (a, b) = (index(&app, "ENG-52"), index(&app, "ENG-61"));
    app.tickets[a].config_absent = vec!["ide".into(), "CLAUDE.md".into()];
    app.tickets[b].config_absent = Vec::new();
    assert_eq!(app.config_absent(&repo), ["CLAUDE.md", "ide"]);
    let said = hint(&mut app);
    assert!(said.contains("or when a session still running started: CLAUDE.md, ide/."), "{said}");
    // Its session ended: only what the offer's answer found.
    app.tickets[a].session.as_mut().unwrap().exit(0);
    assert_eq!(app.config_absent(&repo), ["CLAUDE.md"]);
    app.offer_absent.clear();
    assert!(!hint(&mut app).contains("Not in "));
}

/// At taskman's start, what Claude Code's folder lacks is looked at on a worker, so the Sandbox
/// row of each sandboxed project names it before any session starts; a project without Sandbox
/// gets nothing, and an answer to the offer since isn't replaced.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_row_names_what_claudes_folder_lacks_from_the_start() {
    let mut app = acme_app();
    let cfg = store::Cli::Claude.home();
    std::fs::create_dir_all(&cfg).unwrap();
    app.projects[0].sandboxed = true;
    let repo = app.projects[0].repo.clone();
    let others: Vec<_> = app.projects[1..].iter().map(|p| p.repo.clone()).collect();
    app.look_at_config();
    settle_until(&mut app, |app| app.offer_absent.contains_key(&repo));
    let absent = app.config_absent(&repo);
    assert!(absent.iter().any(|n| n == "CLAUDE.md") && absent.iter().any(|n| n == "ide"));
    assert!(others.iter().all(|r| !app.offer_absent.contains_key(r)));
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    let said = hint_of(&app, "Sandbox");
    assert!(said.contains("when taskman started or last asked about it"), "{said}");
    // An answer meanwhile is newer than what the start found.
    app.offer_absent.insert(repo.clone(), vec!["ide".into()]);
    app.config_looked_at(&["CLAUDE.md".into()]);
    assert_eq!(app.config_absent(&repo), ["ide"]);
}

/// Restarts `ticket`, put in the main checkout, sandboxed.
#[cfg(target_os = "linux")]
fn goes_sandboxed(app: &mut App, ticket: &str) {
    let i = index(app, ticket);
    let t = &mut app.tickets[i].t;
    t.cli = store::Cli::Claude;
    (t.cwd, t.created_worktree) = (t.repo.clone(), false);
    app.select(i);
    prefix(app, KeyCode::Char('S'));
    app.on_key(key(KeyCode::Enter));
    assert!(app.tickets[i].t.sandboxed, "{:?}", toast(app));
}

/// A project whose default is off asks about the links in Claude Code's folder as a session is
/// chosen sandboxed, as a start refuses at one that isn't kept. A sandboxed session could have made
/// one, so the dialog says so and Esc keeps none; asked again for the next, `y` keeps them; then
/// only a new one is asked about.
#[cfg(target_os = "linux")]
#[test]
fn a_session_chosen_sandboxed_asks_about_links_not_kept() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    let cfg = store::Cli::Claude.home();
    std::fs::create_dir_all(&cfg).unwrap();
    let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, cfg.join(name)).unwrap();
    link("../dotfiles/CLAUDE.md", "CLAUDE.md");
    let answer = |app: &mut App, code| {
        let Mode::OfferConfig(offer) = &mut app.mode else { panic!("no offer: {:?}", toast(app)) };
        offer.guard.quiet();
        draw(app, 120, 40);
        app.on_key(key(code));
        assert!(matches!(app.mode, Mode::Normal), "Settings opened");
    };
    goes_sandboxed(&mut app, "ENG-70");
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("only if you made them"), "{screen}");
    answer(&mut app, KeyCode::Esc);
    assert!(app.projects[0].sandbox_links.is_empty(), "kept on a no");
    assert!(toast(&app).unwrap_or_default().contains("Not kept"), "{:?}", toast(&app));

    goes_sandboxed(&mut app, "ENG-61");
    let Mode::OfferConfig(offer) = &app.mode else { panic!("not asked again") };
    assert!(offer.absent.is_empty(), "what it lacks is offered for the first session only");
    answer(&mut app, KeyCode::Char('y'));
    let claude = ("CLAUDE.md".to_string(), "../dotfiles/CLAUDE.md".to_string());
    assert_eq!(saved().projects[0].sandbox_links, std::slice::from_ref(&claude));
    assert!(!app.projects[0].sandboxed, "the default changed");

    // A new one: it alone is listed, and kept with the other.
    link("../.ssh", "skills");
    app.offer_first(index(&app, "ENG-61"));
    let Mode::OfferConfig(offer) = &app.mode else { panic!("not asked about a new one") };
    assert_eq!(offer.links, [("skills".into(), "../.ssh".into())]);
    answer(&mut app, KeyCode::Char('y'));
    let ssh = ("skills".to_string(), "../.ssh".to_string());
    assert_eq!(saved().projects[0].sandbox_links, [claude, ssh]);
    app.offer_first(index(&app, "ENG-61"));
    assert!(matches!(app.mode, Mode::Normal), "asked about links it keeps");
}

/// A session's links are kept only once they've all been in view: on a terminal too short for them,
/// Enter and `y` show more first, so one a session made can't hide below those before it. One kept
/// before that says something else now is marked. `y` then makes what the folder lacks too.
#[cfg(target_os = "linux")]
#[test]
fn a_sessions_links_are_kept_only_once_seen() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let cfg = store::Cli::Claude.home();
    std::fs::create_dir_all(&cfg).unwrap();
    for n in 0..20 {
        let name = cfg.join(format!("a{n:02}"));
        std::os::unix::fs::symlink(format!("../dotfiles/{n}"), name).unwrap();
    }
    std::os::unix::fs::symlink("../.ssh", cfg.join("skills")).unwrap();
    app.projects[0].sandbox_links = vec![("skills".into(), "../dotfiles/skills".into())];
    goes_sandboxed(&mut app, "ENG-70");
    let Mode::OfferConfig(offer) = &mut app.mode else { panic!("no offer: {:?}", toast(&app)) };
    assert!(!offer.absent.is_empty());
    offer.guard.quiet();
    let links = |app: &App| app.projects[0].sandbox_links.len();
    // Nothing drawn yet, then End, several keys before a frame, and a screen with no room for a
    // row: none shows them all, so none keeps them.
    app.on_key(key(KeyCode::Char('y')));
    draw(&mut app, 80, 24);
    for code in [KeyCode::End, KeyCode::Char('y')] {
        app.on_key(key(code));
    }
    draw(&mut app, 80, 24);
    for _ in 0..30 {
        app.on_key(key(KeyCode::Char('y')));
    }
    draw(&mut app, 80, 24);
    app.on_key(key(KeyCode::End));
    draw(&mut app, 80, 24);
    app.on_key(key(KeyCode::Char('y')));
    assert!(matches!(app.mode, Mode::OfferConfig(_)) && links(&app) == 1, "kept unseen");
    for _ in 0..60 {
        draw(&mut app, 80, 11);
        app.on_key(key(KeyCode::Char('y')));
    }
    assert!(matches!(app.mode, Mode::OfferConfig(_)) && links(&app) == 1, "kept with no room");
    assert!(toast(&app).unwrap_or_default().contains("larger"), "{:?}", toast(&app));
    // Opened again, with a frame for each Enter; a resize part-way starts over, as its rows wrap
    // otherwise.
    let Mode::OfferConfig(offer) = &mut app.mode else { unreachable!() };
    (offer.view, offer.seen) = Default::default();
    let mut seen = String::new();
    let mut resized = false;
    for _ in 0..20 {
        let screen = draw(&mut app, 80, 24);
        seen.push_str(&screen);
        let Mode::OfferConfig(offer) = &app.mode else { unreachable!() };
        if !offer.unseen() {
            if std::mem::replace(&mut resized, true) {
                break;
            }
            draw(&mut app, 60, 24);
            let Mode::OfferConfig(offer) = &app.mode else { unreachable!() };
            assert!(offer.unseen(), "rows wrapped otherwise taken as seen");
        }
        app.on_key(key(KeyCode::Enter));
    }
    assert!(draw(&mut app, 80, 24).contains("y make and keep"));
    // However often Enter is pressed, it keeps none.
    for _ in 0..3 {
        app.on_key(key(KeyCode::Enter));
        draw(&mut app, 80, 24);
    }
    assert!(matches!(app.mode, Mode::OfferConfig(_)) && links(&app) == 1, "kept by Enter");
    // Nor does a y straight after one, which did nothing: the wait starts again.
    app.on_key(key(KeyCode::Char('y')));
    assert!(matches!(app.mode, Mode::OfferConfig(_)) && links(&app) == 1, "kept without a pause");
    // That y was text, so an Enter ends it first, as the hint says.
    app.guard().unwrap().quiet();
    assert!(draw(&mut app, 80, 24).contains("first, as you were typing"));
    app.on_key(key(KeyCode::Enter));
    app.guard().unwrap().quiet();
    app.on_key(key(KeyCode::Char('y')));
    assert!(matches!(app.mode, Mode::Normal), "never answered");
    for n in 0..20 {
        assert!(seen.contains(&format!("a{n:02} → ../dotfiles/{n}")), "a{n:02} never in view");
    }
    assert!(seen.contains("skills → ../.ssh (was ../dotfiles/skills)"), "{seen}");
    let links = &saved().projects[0].sandbox_links;
    assert_eq!(links.len(), 21);
    assert!(links.contains(&("skills".into(), "../.ssh".into())));
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("Kept 21 links") && said.contains("empty there"), "{said}");
    assert!(cfg.join("ide").is_dir(), "nothing made");
}

/// Links kept when not all the folder lacks could be made: the toast says both.
#[cfg(target_os = "linux")]
#[test]
fn links_kept_with_not_all_made_says_both() {
    let mut app = acme_app();
    let offer = crate::app::ConfigOffer {
        repo: app.projects[0].repo.clone(),
        cfg: store::Cli::Claude.home().join("missing"),
        absent: vec!["ide"],
        links: vec![("skills".into(), "../dotfiles/skills".into())],
        first: true,
        guard: crate::app::ask::Guard::new(false),
        view: Default::default(),
        seen: Default::default(),
    };
    app.answer_offer(offer, true);
    assert_eq!(saved().projects[0].sandbox_links.len(), 1);
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("Kept 1 link as yours, but not all made"), "{said}");
}

/// With a project's agent running, its ticket sessions start by themselves, but for a sandboxed one
/// waiting for the offer's answer, which doesn't hold up the others.
#[cfg(target_os = "linux")]
#[test]
fn a_session_waiting_for_the_offer_holds_up_no_other() {
    let mut app = acme_app();
    lay_out(&mut app, 120, 40);
    attach(&mut app, "acme-lead", "");
    app.select(index(&app, "acme-lead"));
    let repo = app.projects[0].repo.clone();
    let keys = ["ENG-52", "ENG-70"].map(|k| index(&app, k));
    for tv in app.tickets.iter_mut().filter(|tv| tv.t.agent.is_none()) {
        tv.status.state = AgentState::Exited;
    }
    let (held, other) = (keys[0].min(keys[1]), keys[0].max(keys[1]));
    for i in [held, other] {
        let tv = &mut app.tickets[i];
        (tv.t.cli, tv.status.state) = (store::Cli::Claude, AgentState::NotStarted);
        (tv.session, tv.end) = (None, None);
    }
    app.tickets[held].t.sandboxed = true;
    let cfg = store::Cli::Claude.home();
    let (absent, links) = (vec!["ide"], Vec::new());
    let guard = crate::app::ask::Guard::new(false);
    let (view, seen) = Default::default();
    let offer =
        crate::app::ConfigOffer { repo, cfg, absent, links, first: true, guard, view, seen };
    app.mode = Mode::OfferConfig(Box::new(offer));
    app.ensure_selected_session();
    let tv = &app.tickets[held];
    assert!(tv.status.state == AgentState::NotStarted && tv.end.is_none(), "started unanswered");
    // Tried: its folder isn't there in a test, which it says.
    let tv = &app.tickets[other];
    assert!(tv.gone.is_some() || tv.end.is_some(), "held up: {:?}", tv.status.state);
}

/// With Sandbox off, what a project's sandboxed sessions may also reach is still its to set, and
/// checked as it's saved.
#[cfg(target_os = "linux")]
#[test]
fn what_sandboxed_sessions_reach_is_set_with_the_default_off() {
    let mut app = acme_app();
    let i = index(&app, "ENG-70");
    app.tickets[i].t.sandboxed = true;
    let save = |app: &mut App, hosts: &str| {
        app.open_settings(crate::app::SettingsItem::Project(0), true);
        answer_choices(app, Ok(&[("ENG", "Engineering")]));
        let Mode::Settings(s) = &mut app.mode else { panic!("not in settings") };
        s.form.set("Also reachable", hosts);
        submit(app);
    };
    save(&mut app, "http://example.com/x");
    assert!(form_error(&app).unwrap_or_default().starts_with("Also reachable:"));
    save(&mut app, "registry.example.com");
    let p = &saved().projects[0];
    assert!(!p.sandboxed, "{:?}", toast(&app));
    assert_eq!(p.sandbox_hosts, ["registry.example.com"]);
}

/// A Claude Code folder that isn't there yet makes no offer, and says what to do.
#[cfg(target_os = "linux")]
#[test]
fn turning_the_sandbox_on_before_claude_has_a_folder_says_so() {
    let mut app = acme_app();
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    choose(&mut app, "Sandbox", "On");
    submit(&mut app);
    assert!(app.projects[0].sandboxed && matches!(app.mode, Mode::Settings(_)));
    let said = toast(&app).unwrap_or_default();
    assert!(said.contains("isn't there yet: start Claude Code once"), "{said}");
}

/// What a sandboxed session may also reach: exact hosts, a port allowed, and folders outside
/// the checkout, each said when it isn't one.
#[cfg(target_os = "linux")]
#[test]
fn a_sandboxed_project_takes_exact_hosts_and_folders_outside_its_checkout() {
    let mut app = acme_app();
    app.projects[0].sandboxed = true;
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    fill(&mut app, "Also reachable", "*.example.com");
    submit(&mut app);
    let why = form_error(&app).unwrap_or_default();
    assert!(why.starts_with("Also reachable:") && why.contains("wildcards"), "{why}");
    fill(&mut app, "Also reachable", "Example.com:8080, api.example.com");
    fill(&mut app, "Also readable", "/src/acme/docs");
    submit(&mut app);
    let why = form_error(&app).unwrap_or_default();
    assert!(why.starts_with("Also readable:") && why.contains("checkout"), "{why}");
    fill(&mut app, "Also readable", "~/notes, /opt/docs");
    submit(&mut app);
    assert_eq!(form_error(&app), None);
    let acme = &saved().projects[0];
    assert_eq!(acme.sandbox_hosts, ["example.com:8080", "api.example.com"]);
    assert_eq!(acme.sandbox_readable, ["~/notes", "/opt/docs"]);
}

/// A project sandboxed by default takes its agents normal, and nothing stacks on a sandboxed
/// ticket.
#[cfg(target_os = "linux")]
#[test]
fn a_sandboxed_project_takes_normal_agents_and_no_stack() {
    let mut app = acme_app();
    assert!(!app.base_candidates(0, None).is_empty());
    crate::app::test_support::sandbox_all(&mut app, 0);
    let added = app.add_agent(0, "helper", crate::store::Cli::Claude, None, false);
    assert!(added.is_ok(), "{:?}", added.err());
    let agent = app.tickets.iter().find(|tv| tv.t.agent.as_deref() == Some("helper")).unwrap();
    assert!(!app.sandboxed(&agent.t));
    assert!(app.base_candidates(0, None).is_empty());
    let why = app.base_named(0, "ENG-52").unwrap_err();
    assert!(why.contains("nothing stacks on it"), "{why}");
}

// ---- a project and its first agent, added in one go ---------------------------------------------

/// A folder of the test's own, resolved as a project's is, with nothing in it.
fn folder(name: &str) -> std::path::PathBuf {
    let dir = store::scratch::dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

fn first(name: &str) -> Option<FirstAgent<'_>> {
    Some(FirstAgent { name, cli: store::Cli::Codex, role: Some("Review PRs".into()) })
}

#[test]
fn adds_a_project_with_its_first_agent() {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    let web = folder("web");
    let new = app.check_new_project(&web, None).unwrap();
    assert_eq!((new.repo.as_path(), new.name.as_str()), (web.as_path(), "web"));
    // Checked, nothing is added yet; in the background, the selection stays.
    assert_eq!(app.projects.len(), 2);
    let i = app.add_new_project(new, first("Release Lead"), false).unwrap().unwrap();
    assert_eq!(selected(&app), "ENG-52");
    let t = &app.tickets[i].t;
    assert_eq!((t.key.as_str(), t.agent.as_deref()), ("web-release-lead", Some("release-lead")));
    assert_eq!((t.cli, t.role.as_deref()), (store::Cli::Codex, Some("Review PRs")));
    assert_eq!((t.repo.as_path(), t.cwd.as_path(), t.sandboxed), (&*web, &*web, false));
    // No form opens, and both are saved.
    assert!(matches!(app.mode, Mode::Normal));
    let saved = saved();
    assert_eq!(saved.projects.last().unwrap().name, "web");
    assert_eq!(saved.tickets.last().unwrap().key, "web-release-lead");

    // Without an agent: the project alone.
    let new = app.check_new_project(&folder("docs"), Some("handbook")).unwrap();
    assert_eq!(app.add_new_project(new, None, true), Ok(None));
    assert_eq!(app.projects.last().unwrap().name, "handbook");
    assert_eq!(app.tickets.len(), saved.tickets.len());
}

/// The path git gives for the repository is resolved, so one that's a link, as a path cut at a
/// line break can be, is checked, shown and added as the folder it leads to.
#[test]
fn a_repository_reached_through_a_link_is_the_folder_it_leads_to() {
    let (web, link) = (folder("web"), store::scratch::dir().join("link"));
    std::os::unix::fs::symlink(&web, &link).unwrap();
    let look = |main: &std::path::Path| {
        crate::app::projects::look_at(&web, |_| Ok(Some(main.to_path_buf())))
    };
    assert_eq!(look(&web).unwrap().repo, web);
    assert_eq!(look(&link).unwrap().repo, web);
    let e = look(&web.join("gone")).unwrap_err();
    assert!(e.starts_with("couldn't resolve"), "{e}");
}

#[test]
fn a_project_that_cant_be_added_leaves_nothing_behind() {
    let mut app = acme_app();
    let web = folder("web");
    let new = app.check_new_project(&web, None).unwrap();
    // The agent's name is looked at before the project is added.
    let e = app.add_new_project(new.clone(), first("--"), true).unwrap_err();
    assert_eq!(e, "Use letters or digits in the name");
    assert_eq!((app.projects.len(), app.tickets.len()), (2, 7));

    // Each reason apart, in the form's words.
    let taken = app.check_new_project(&web, Some("acme")).unwrap_err();
    assert_eq!(taken, NotNew::NameTaken("Another project is already called acme".into()));
    let gone = app.check_new_project(&web.join("gone"), None).unwrap_err();
    assert!(matches!(&gone, NotNew::Folder(e) if e.ends_with("isn't there")), "{gone}");
    app.add_new_project(new.clone(), None, true).unwrap();
    let again = app.check_new_project(&web, None).unwrap_err();
    assert!(matches!(&again, NotNew::Already(e) if e.ends_with("(web)")), "{again}");
    // Added meanwhile, by the form say: what was checked before is refused too.
    let e = app.add_new_project(new, first("main"), true).unwrap_err();
    assert!(e.contains("is already a project"), "{e}");
    assert_eq!((app.projects.len(), app.tickets.len()), (3, 7));
}
