use super::*;
use crate::app::folders::listing;
use std::path::{Path, PathBuf};

// ---- the folders listed under a new project's Path ------------------------------------------

fn open() -> App {
    let mut app = offline(Saved::default());
    new_project_form(&mut app);
    // The one read as the form opened, on the folder it was filled in with.
    app.folder_reads.clear();
    app
}

/// The rows listed under Path, without the marks' column.
fn rows(app: &App) -> Vec<String> {
    let list = &settings_form(app).field("Path").unwrap().list;
    list.lines.iter().map(|l| l.trim_start().to_string()).collect()
}

fn highlighted(app: &App) -> Option<String> {
    let list = &settings_form(app).field("Path").unwrap().list;
    list.highlighted().map(|n| list.lines[n].trim_start().to_string())
}

fn hint(app: &App) -> &str {
    &settings_form(app).field("Path").unwrap().hint
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(key(code));
}

/// The names in the home folder's `path` come in, and the read goes on.
fn so_far(app: &mut App, path: &str, names: &[&str]) {
    let dir = store::home().join(path).components().collect();
    app.tx.send(Msg::Folders(dir, Ok(listing(names).so_far()), false)).unwrap();
    app.drain_messages();
}

#[test]
fn a_folder_is_chosen_with_the_arrows_and_tab_goes_into_it() {
    let mut app = open();
    app.on_key(ctrl('u'));
    assert_eq!(rows(&app), ["Reading ~…"]);
    answer_folders(&mut app, "~", Ok(&["src", "*tools", ".config"]));
    assert_eq!(rows(&app), ["repo  tools", "src"]);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(highlighted(&app).as_deref(), Some("src"));
    press(&mut app, KeyCode::Tab);
    assert_eq!((field(&app, "Path").as_str(), focused(&app)), ("~/src/", "Path"));
    // Its own folders, read in turn.
    assert_eq!(rows(&app), ["Reading ~/src…"]);
    answer_folders(&mut app, "~/src", Ok(&["*acme", "*web"]));
    assert_eq!(rows(&app), ["repo  acme", "repo  web"]);
    assert_eq!(highlighted(&app), None);
    // Typing narrows them, with nothing read again.
    type_text(&mut app, "W");
    assert_eq!(rows(&app), ["repo  web"]);
    assert!(app.folder_reads.is_empty());
    // The only one left needs no highlight.
    press(&mut app, KeyCode::Tab);
    assert_eq!(field(&app, "Path"), "~/src/web/");
    answer_folders(&mut app, "~/src/web", Ok(&[]));
    assert_eq!(hint(&app), "Enter adds this folder; it has none in it to choose");
    // Nothing to fill in: on to the next field, and the list goes.
    press(&mut app, KeyCode::Tab);
    assert_eq!((field(&app, "Path").as_str(), focused(&app)), ("~/src/web/", "Tracker"));
    assert!(rows(&app).is_empty());
}

#[test]
fn enter_fills_in_the_highlighted_folder_and_the_next_one_adds_it() {
    let mut app = open();
    let src = store::state_dir().join("src");
    std::fs::create_dir_all(src.join("acme")).unwrap();
    let src = src.canonicalize().unwrap();
    let typed = format!("{}/", src.display());
    type_text(&mut app, &typed);
    answer_folders(&mut app, &typed, Ok(&["acme"]));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(field(&app, "Path"), format!("{typed}acme/"));
    assert!(app.projects.is_empty(), "added before the field showed it");
    press(&mut app, KeyCode::Enter);
    assert_eq!(saved().projects[0].repo, src.join("acme"));
}

#[test]
fn a_path_typed_in_full_tabs_on_and_is_added_as_before() {
    for (typed, folders) in [
        // Beside another that starts the same, alone, and in another case, as macOS takes it.
        ("~/src", &["src", "src-old"][..]),
        ("~/src", &["src"]),
        ("~/SRC", &["src"]),
        // A folder with only one in it: nothing of its name is typed.
        ("~/", &["src"]),
        // Several, and none.
        ("~/s", &["src", "sites"]),
        ("~/x", &["src"]),
        ("", &["src"]),
    ] {
        let mut app = open();
        type_text(&mut app, typed);
        answer_folders(&mut app, "~", Ok(folders));
        press(&mut app, KeyCode::Tab);
        assert_eq!((field(&app, "Path").as_str(), focused(&app)), (typed, "Tracker"));
        press(&mut app, KeyCode::BackTab);
        assert_eq!(focused(&app), "Path");
    }
    // Whatever the list says, or before it says anything, Enter takes the path in the field.
    for listed in [false, true] {
        let mut app = open();
        let dir = store::state_dir().join(format!("full-{listed}"));
        std::fs::create_dir_all(dir.join("inside")).unwrap();
        type_text(&mut app, &dir.display().to_string());
        if listed {
            let above = store::state_dir().display().to_string();
            let name = format!("full-{listed}");
            answer_folders(&mut app, &above, Ok(&[&name, &format!("{name}-old")]));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(saved().projects.last().unwrap().repo, dir.canonicalize().unwrap());
    }
}

/// The list shows `acme` in the home folder; saved as typed it would be one in the folder taskman
/// was started in (tests/new_project.rs has both).
#[test]
fn a_name_alone_is_filled_in_from_the_home_folder() {
    for code in [KeyCode::Enter, KeyCode::Tab] {
        let mut app = open();
        type_text(&mut app, "acme");
        answer_folders(&mut app, "~", Ok(&["*acme", "*acme-web"]));
        assert_eq!(hint(&app), "Enter or Tab fills in ~/acme");
        press(&mut app, code);
        assert_eq!((field(&app, "Path").as_str(), focused(&app)), ("~/acme/", "Path"));
        assert!(app.projects.is_empty());
    }
    // Not in the list, or not listed yet: as typed.
    for listed in [false, true] {
        let mut app = open();
        type_text(&mut app, "no-such-folder");
        if listed {
            answer_folders(&mut app, "~", Ok(&["*acme"]));
            assert_eq!(hint(&app), "no folder in ~ starts with no-such-folder");
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(field(&app, "Path"), "no-such-folder");
        assert_eq!(
            settings_form(&app).error.as_deref(),
            Some("no-such-folder isn't there"),
            "listed: {listed}"
        );
    }
}

#[test]
fn leaving_the_list_with_a_folder_highlighted_changes_nothing() {
    for code in [KeyCode::BackTab, KeyCode::Down] {
        let mut app = open();
        type_text(&mut app, "~/s");
        answer_folders(&mut app, "~", Ok(&["src", "sites"]));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(highlighted(&app).as_deref(), Some("src"));
        press(&mut app, code);
        assert_ne!(focused(&app), "Path");
        assert_eq!(field(&app, "Path"), "~/s");
    }
    // ↑ goes back to what's typed, and stops there: Path is the form's first field.
    let mut app = open();
    answer_folders(&mut app, "~", Ok(&["src"]));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert_eq!((highlighted(&app), focused(&app)), (None, "Path"));
    press(&mut app, KeyCode::Up);
    assert_eq!(focused(&app), "Path");
}

/// The names come before the marks and the links, which can move and add to them.
#[test]
fn the_highlight_stays_on_its_folder_as_the_rest_comes_in() {
    let mut app = open();
    type_text(&mut app, "~/s");
    so_far(&mut app, "", &["scratch", "sites", "src"]);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(highlighted(&app).as_deref(), Some("sites"));
    answer_folders(&mut app, "~", Ok(&["scratch", "sites", "*src"]));
    assert_eq!(rows(&app), ["repo  src", "scratch", "sites"]);
    assert_eq!(highlighted(&app).as_deref(), Some("sites"));
    press(&mut app, KeyCode::Tab);
    assert_eq!(field(&app, "Path"), "~/sites/");

    // Until the links are in, the only match isn't known to be: `~/s` may be a link itself.
    let mut app = open();
    type_text(&mut app, "~/s");
    so_far(&mut app, "", &["src"]);
    press(&mut app, KeyCode::Tab);
    assert_eq!((field(&app, "Path").as_str(), focused(&app)), ("~/s", "Tracker"));
}

#[test]
fn a_folder_no_longer_typed_is_not_listed_when_it_answers() {
    let mut app = open();
    type_text(&mut app, "~/src/");
    answer_folders(&mut app, "~", Ok(&["src"]));
    assert_eq!(rows(&app), ["Reading ~/src…"]);
    answer_folders(&mut app, "~/src", Err("~/src isn't there"));
    assert!(rows(&app).is_empty());
    assert_eq!(hint(&app), "~/src isn't there");
    // With no form open it changes nothing.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    answer_folders(&mut app, "~/src", Ok(&["acme"]));
    assert!(matches!(app.mode, Mode::Normal));
}

/// Folders that hang: a few reads at most, however much is typed and however often the form is
/// opened, and the folder typed last is read as soon as one of them ends.
#[test]
fn folders_that_hang_hold_up_neither_typing_nor_more_than_a_few_reads() {
    let mut app = open();
    type_text(&mut app, "/a/b/c/d/e");
    let reading =
        |app: &App| -> Vec<PathBuf> { app.folder_reads.iter().map(|r| r.dir.clone()).collect() };
    let hung = reading(&app);
    assert_eq!(hung.len(), 3);
    assert_eq!(rows(&app), ["Reading /a/b/c/d…"]);
    // The same folder again, and the form again: none are added.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    new_project_form(&mut app);
    type_text(&mut app, "/a/b/c/d/e");
    assert_eq!(reading(&app), hung);
    let first = hung[0].display().to_string();
    answer_folders(&mut app, &first, Ok(&["x"]));
    assert_eq!(app.folder_reads.len(), 3);
    assert_eq!(app.folder_reads.last().map(|r| r.dir.as_path()), Some(Path::new("/a/b/c/d")));
    answer_folders(&mut app, "/a/b/c/d", Ok(&["east", "west"]));
    assert_eq!(rows(&app), ["east"]);
}

/// A mount in the folder whose server is gone: the read hangs looking into it, after the names.
#[test]
fn a_folder_whose_read_hangs_after_the_names_is_listed_each_time_it_is_typed() {
    let mut app = open();
    app.on_key(ctrl('u'));
    so_far(&mut app, "", &["acme", "nas", "src"]);
    let listed = ["acme", "nas", "src", "Reading ~…"];
    assert_eq!(rows(&app), listed);
    // Focus leaves Path and comes back.
    press(&mut app, KeyCode::Tab);
    assert!(rows(&app).is_empty());
    press(&mut app, KeyCode::BackTab);
    assert_eq!(rows(&app), listed);
    // Another folder is typed, then this one again.
    type_text(&mut app, "~/src/");
    answer_folders(&mut app, "~/src", Ok(&["web"]));
    assert_eq!(rows(&app), ["web"]);
    app.on_key(ctrl('u'));
    assert_eq!(rows(&app), listed);
    // The form is closed and opened.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    new_project_form(&mut app);
    assert_eq!(rows(&app), listed);
    let home = store::home();
    assert_eq!(app.folder_reads.iter().filter(|r| r.dir == home).count(), 1);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Tab);
    assert_eq!(field(&app, "Path"), "~/acme/");
}

/// What isn't known is never said: a link typed may not be listed yet, nor a folder past where the
/// read stopped.
#[test]
fn a_list_in_part_says_so() {
    let mut app = open();
    type_text(&mut app, "~/x");
    so_far(&mut app, "", &["acme"]);
    assert_eq!(rows(&app), ["Reading ~…"]);
    assert_eq!(hint(&app), "the folder you work in: a repository, or any folder");
    let stops = |app: &mut App, cut, unmarked| {
        let got = listing(&["acme", "web"]).stopped(cut, unmarked);
        app.tx.send(Msg::Folders(store::home(), Ok(got), true)).unwrap();
        app.drain_messages();
    };
    stops(&mut app, true, false);
    assert_eq!(
        hint(&app),
        "no folder read in ~ starts with x. Some may not be listed: type the name in full if it isn't here"
    );
    app.on_key(ctrl('u'));
    type_text(&mut app, "~/");
    stops(&mut app, false, true);
    assert_eq!(
        hint(&app),
        "Enter adds this folder, or ↑/↓ to choose one in it. Some repositories may not be marked"
    );
    press(&mut app, KeyCode::Down);
    assert!(hint(&app).starts_with("Enter or Tab fills in the highlighted folder."));
    // The line that says how many more there are says it's still reading, not one under it.
    let mut app = open();
    app.on_key(ctrl('u'));
    so_far(&mut app, "", &["a", "b", "c", "d", "e", "f", "g"]);
    assert_eq!(rows(&app), ["a", "b", "c", "d", "e", "↓ 2 more; still reading…"]);
}

#[test]
fn a_pasted_path_is_listed_as_a_typed_one_is() {
    let mut app = open();
    app.on_paste("~/src/a\n");
    assert_eq!(rows(&app), ["Reading ~/src…"]);
    answer_folders(&mut app, "~/src", Ok(&["*acme", "web"]));
    assert_eq!(rows(&app), ["repo  acme"]);
}

/// Back in Settings' list Enter edits the form again, so the form says nothing of adding.
#[test]
fn going_back_to_the_settings_list_drops_the_folders() {
    let mut app = open();
    type_text(&mut app, "~/");
    answer_folders(&mut app, "~", Ok(&["src"]));
    assert_eq!(hint(&app), "Enter adds this folder, or ↑/↓ to choose one in it");
    press(&mut app, KeyCode::Esc);
    assert!(rows(&app).is_empty());
    assert_eq!(hint(&app), "the folder you work in: a repository, or any folder");
    press(&mut app, KeyCode::Enter);
    assert_eq!(rows(&app), ["Reading ~…"]);
}

#[test]
fn project_settings_list_no_folders() {
    let mut app = acme_app();
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    assert!(settings_form(&app).folders.is_none() && app.folder_reads.is_empty());
}
