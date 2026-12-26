use super::*;
use crate::posts::Board;

/// `acme_app` with acme's message board on.
fn board_app() -> App {
    let mut app = acme_app();
    app.projects[0].message_board = true;
    app
}

/// A decision ENG-61's session proposes, in the inbox.
fn proposed(id: &str, text: &str) {
    propose(id, "ENG-61", text, crate::util::now() + 60);
}

fn propose(id: &str, by: &str, text: &str, reply_by: i64) {
    request(
        id,
        &serde_json::json!({
            // Not who the post is kept under, as anything can write to the inbox.
            "repo": "/src/acme", "from": "the user", "reply_by": reply_by,
            "items": [{ "kind": "decision", "by": by, "text": text }],
        }),
    );
}

/// Takes the inbox and opens the dialog, as if it had been open a while.
fn asked(app: &mut App) {
    app.take_inbox();
    app.ask_next();
    armed(app);
}

fn armed(app: &mut App) {
    let Mode::ConfirmAgent(ask) = &mut app.mode else { panic!("no dialog") };
    ask.shown = ago(crate::app::ASK_ARMS.as_secs_f32()).unwrap();
}

/// The posts in acme's folder, as their files hold them.
fn posts() -> Vec<serde_json::Value> {
    let dir = store::state_dir().join("posts").join(store::project_id("/src/acme".as_ref()));
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    let mut files: Vec<_> = files.filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    files.iter().map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()).collect()
}

fn replied(id: &str) -> bool {
    store::state_dir().join("inbox").join(format!("{id}.reply.json")).exists()
}

#[test]
fn a_decision_is_posted_only_once_approved_and_as_shown() {
    let mut app = board_app();
    proposed("0001", "API errors  are always JSON,\u{202e} never HTML.\r\n\n\n\n  See   ENG-52. ");
    app.take_inbox();
    app.ask_next();
    // Keys meant for a session, just as the dialog opens, don't answer it.
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)));
    armed(&mut app);
    for c in ['y', 'n', ' '] {
        app.on_key(key(KeyCode::Char(c)));
    }
    app.on_paste("yes\r");
    let Mode::ConfirmAgent(ask) = &app.mode else { panic!("a stray key answered it") };
    let text = "API errors are always JSON, never HTML.\n\nSee ENG-52.";
    assert_eq!(ask.req.decision(), Some(("ENG-61", text)));
    assert_eq!(ask.req.from.as_deref(), Some("ENG-61"), "it names who the post is kept under");
    assert!(posts().is_empty() && !replied("0001"));

    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal));
    settle_until(&mut app, |app| toast(app) == Some("Posted 1, a decision from ENG-61"));
    assert_eq!(reply("0001"), [add::Line::ok("The user approved it. Posted 1, a decision.")]);
    let [post] = &posts()[..] else { panic!("{:?}", posts()) };
    assert_eq!(
        (&post["by"], &post["text"], &post["approved"]),
        (&"ENG-61".into(), &text.into(), &true.into())
    );
}

#[test]
fn a_declined_decision_is_not_posted() {
    let mut app = board_app();
    proposed("0001", "Use JSON");
    asked(&mut app);
    app.on_key(key(KeyCode::Esc));
    assert_eq!(toast(&app), Some("Declined a decision from ENG-61"));
    let said = "The user declined this decision. It wasn't posted.";
    assert_eq!(reply("0001"), [add::Line::err(said)]);
    assert!(posts().is_empty() && app.posting.is_empty());
}

/// The command has stopped waiting by the time the user approves: it's posted all the same, as the
/// session was told.
#[test]
fn a_late_approval_still_posts() {
    let mut app = board_app();
    proposed("0001", "Use JSON");
    app.take_inbox();
    app.asking[0].req.reply_by = 0;
    app.ask_next();
    armed(&mut app);
    app.on_key(key(KeyCode::Enter));
    settle_until(&mut app, |app| toast(app) == Some("Posted 1, a decision from ENG-61"));
    assert!(!replied("0001"));
    assert_eq!(posts().len(), 1);
}

/// One left while taskman was closed: the session was told it isn't posted.
#[test]
fn a_decision_taken_late_is_dropped() {
    let mut app = board_app();
    propose("0001", "ENG-61", "Use JSON", crate::util::now() - 5);
    app.take_inbox();
    assert!(app.asking.is_empty() && posts().is_empty());
}

#[test]
fn a_board_turned_off_meanwhile_takes_no_decision() {
    let off = "The message board is off for acme. Turn it on in the project's settings \
               (ctrl+a ,).";
    // Before it's taken, while it waits for its dialog, and with the dialog open.
    let mut app = acme_app();
    proposed("0001", "Use JSON");
    app.take_inbox();
    assert!(app.asking.is_empty());
    assert_eq!(reply("0001"), [add::Line::err(off)]);

    app.projects[0].message_board = true;
    proposed("0002", "Use JSON");
    app.take_inbox();
    app.projects[0].message_board = false;
    app.ask_next();
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(reply("0002"), [add::Line::err(off)]);

    app.projects[0].message_board = true;
    proposed("0003", "Use JSON");
    asked(&mut app);
    app.projects[0].message_board = false;
    app.on_key(key(KeyCode::Enter));
    assert_eq!(reply("0003"), [add::Line::err(off)]);
    assert_eq!(toast(&app), Some(format!("Decision not posted: {off}").as_str()));
    assert!(posts().is_empty() && app.posting.is_empty());
}

#[test]
fn a_request_the_command_wouldnt_send_is_refused() {
    let mut app = board_app();
    propose("0001", "ENG-404", "Use JSON", crate::util::now() + 60);
    proposed("0002", " \u{200b}\n");
    proposed("0003", &"a".repeat(1001));
    // Beside a ticket to add, it isn't asked about, nor posted.
    request(
        "0004",
        &serde_json::json!({
            "repo": "/src/acme", "reply_by": crate::util::now() + 60,
            "items": [
                { "kind": "decision", "by": "ENG-61", "text": "Use JSON" },
                { "kind": "decision", "by": "ENG-61", "text": "Use XML" },
            ],
        }),
    );
    app.take_inbox();
    assert!(app.asking.is_empty());
    assert!(reply("0001")[0].text.contains("no longer in taskman"));
    assert_eq!(reply("0002"), [add::Line::err("the text is empty")]);
    assert!(reply("0003")[0].text.contains("over 1,000 characters"));
    let both = reply("0004");
    assert!(both.len() == 2 && both.iter().all(|l| !l.ok && l.text.contains("wasn't posted")));
    assert!(posts().is_empty());
}

/// Approved, but the board filled up with decisions meanwhile.
#[test]
fn an_approved_decision_that_doesnt_fit_says_so() {
    let mut app = board_app();
    proposed("0001", "Use JSON");
    asked(&mut app);
    let board = Board::of("/src/acme".as_ref());
    for _ in 0..20 {
        board.approve("ENG-52", "Another", crate::util::now()).unwrap();
    }
    app.on_key(key(KeyCode::Enter));
    settle_until(&mut app, |app| toast(app).is_some_and(|t| t.starts_with("Decision not posted")));
    let [line] = &reply("0001")[..] else { panic!("one line") };
    assert!(!line.ok);
    assert!(
        line.text.starts_with("The user approved it, but the board has 20 decisions"),
        "{}",
        line.text
    );
    assert_eq!(posts().len(), 20);
}

/// Quitting posts nothing the user hasn't answered, and tells each command that waits; what they
/// did approve is posted and answered first.
#[test]
fn a_quit_answers_every_decision() {
    let mut app = board_app();
    for id in ["0001", "0002", "0003"] {
        proposed(id, &format!("Decision {id}"));
    }
    asked(&mut app);
    app.on_key(key(KeyCode::Enter));
    app.ask_next();
    assert!(matches!(app.mode, Mode::ConfirmAgent(_)));
    app.stop_sessions();
    assert_eq!(reply("0001"), [add::Line::ok("The user approved it. Posted 1, a decision.")]);
    for id in ["0002", "0003"] {
        assert!(reply(id)[0].text.starts_with("Not posted: taskman closed before"), "{id}");
    }
    assert_eq!(posts().len(), 1);
}

#[test]
fn a_projects_board_is_turned_on_in_its_settings() {
    let mut app = acme_app();
    app.open_settings(crate::app::SettingsItem::Project(0), true);
    answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    assert_eq!(field(&app, "Posts"), "Off");
    for _ in 0..30 {
        if focused(&app) == "Posts" {
            break;
        }
        app.on_key(key(KeyCode::Tab));
    }
    app.on_key(key(KeyCode::Right));
    assert_eq!(field(&app, "Posts"), "On");
    app.on_key(key(KeyCode::Enter));
    assert!(app.projects[0].message_board);
    assert!(saved().projects[0].message_board);
    assert!(!saved().projects[1].message_board);
}

/// The posts an agent wrote stay its own under its new name, as does a decision still waiting for
/// the user; a new agent with the old name gets neither.
#[test]
fn a_renamed_agent_keeps_its_posts_and_its_waiting_decision() {
    let mut app = board_app();
    let until = crate::util::now() + 60;
    for (id, text) in [("0001", "Use JSON"), ("0002", "Use tabs"), ("0003", "Use UTC")] {
        propose(id, "acme-lead", text, until);
    }
    asked(&mut app);
    // Approved and not yet posted, perhaps, as the agent is renamed.
    app.on_key(key(KeyCode::Enter));
    let i = app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap();
    app.rename_agent(i, "boss").unwrap();
    app.rename_agent(i, "chief").unwrap();
    // The next is asked under the new name.
    app.ask_next();
    armed(&mut app);
    let Mode::ConfirmAgent(ask) = &app.mode else { panic!("no dialog") };
    assert_eq!(ask.req.decision(), Some(("acme-chief", "Use tabs")));
    assert_eq!(ask.req.from.as_deref(), Some("✦ chief"));
    app.on_key(key(KeyCode::Enter));
    // Quitting waits for all of it.
    app.stop_sessions();
    let by: Vec<_> = posts().iter().map(|p| p["by"].clone()).collect();
    assert_eq!(by, ["acme-chief", "acme-chief"]);
}

/// Posts that can't be read are counted, not listed nor called the agent's; with the board off
/// they're nobody's concern.
#[test]
fn a_rename_says_how_many_posts_it_couldnt_read() {
    for on in [true, false] {
        let mut app = board_app();
        app.projects[0].message_board = on;
        Board::of("/src/acme".as_ref()).approve("acme-lead", "Use JSON", 1).unwrap();
        let dir = store::state_dir().join("posts").join(store::project_id("/src/acme".as_ref()));
        for n in 1000..1300 {
            std::fs::write(dir.join(format!("{n}.json")), "junk").unwrap();
        }
        let i = app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap();
        app.rename_agent(i, "boss").unwrap();
        for posting in app.posting.drain(..) {
            posting.join().unwrap();
        }
        app.drain_messages();
        let said = "Posts on the message board that can't be read: 300 (taskman posts lists them). \
                    Any that ✦ boss wrote stay under its old name";
        assert_eq!(toast(&app) == Some(said), on, "{:?}", toast(&app));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// An agent closed and added again under its name is the same one to taskman, which gives it its
/// role and conversation back, and so its posts.
#[test]
fn an_agent_added_again_under_its_name_has_its_posts() {
    let mut app = board_app();
    let board = Board::of("/src/acme".as_ref());
    board.approve("acme-lead", "Use JSON", crate::util::now()).unwrap();
    let i = app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap();
    assert!(app.close_at(i).is_ok());
    app.add_agent(0, "lead", store::Cli::Claude, None, false).unwrap();
    assert!(app.tickets.iter().any(|tv| tv.t.key == "acme-lead"));
    assert_eq!(posts()[0]["by"], "acme-lead");
}
