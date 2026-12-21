//! The new project form's Path against real folders: the home folder listed as it opens, a name
//! typed on its own filled in from there, and the folder the field shows added, not one of the same
//! name in the folder taskman was started in.

mod common;

use common::{Tui, scratch_dir, stubbed};
use std::time::Duration;

#[test]
fn a_name_typed_alone_adds_the_folder_listed_in_the_home_folder() {
    let dir = scratch_dir("new-project").canonical();
    let started_in = dir.join("started-in");
    for d in ["home/acme/.git", "home/notes", "home/.hidden", "started-in/acme"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let mut cmd = stubbed(&dir);
    cmd.current_dir(&started_in);
    let mut tui = Tui::start(
        "a_name_typed_alone_adds_the_folder_listed_in_the_home_folder",
        &dir,
        cmd,
        Duration::from_secs(60),
    );
    tui.wait_text("Welcome to taskman");

    tui.step("the home folder is listed");
    tui.send(b"\x01P");
    tui.wait_text("repo  acme");
    tui.wait_text("notes");
    assert!(!tui.text().contains(".hidden"));

    tui.step("Enter fills in the name typed, and adds nothing yet");
    tui.send(b"acme");
    tui.wait_text("Enter or Tab fills in ~/acme");
    tui.send(b"\r");
    tui.wait_text("~/acme/");
    tui.wait_text("Enter adds this folder");
    let saved = dir.join("state/taskman/tickets.json");
    let repo = || -> Option<String> {
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&saved).ok()?).ok()?;
        saved["projects"][0]["repo"].as_str().map(String::from)
    };
    assert_eq!(repo(), None);

    tui.step("the next Enter adds it");
    tui.send(b"\r");
    let home = dir.join("home/acme").display().to_string();
    tui.wait_until("the project to be saved", || repo().is_some());
    assert_eq!(repo(), Some(home));
    // The Add form opens on the new project.
    tui.wait_text("Esc cancel");
    tui.send(b"\x1b");
    tui.wait_until("the Add form to close", || !tui.text().contains("Esc cancel"));
    tui.quit();
}
