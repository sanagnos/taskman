use super::*;
use crate::app::SettingsItem;
use crate::app::test_support::many_projects;

fn cursor(app: &App) -> SettingsItem {
    let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
    s.items[s.cursor]
}

#[test]
fn the_settings_list_wraps_around_and_keeps_the_cursor_in_view() {
    let mut app = many_projects(30);
    app.open_settings(SettingsItem::General, false);
    assert!(draw(&mut app, 80, 24).contains("▸ General"));
    // ↑ from the first item goes to the last, scrolled into view.
    app.on_key(key(KeyCode::Up));
    assert_eq!(cursor(&app), SettingsItem::Help);
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("▸ Help & feedback"), "{screen}");
    assert!(!screen.contains("General"), "{screen}");
    // ↓ from the last goes back to the first, at the top of the list again.
    app.on_key(key(KeyCode::Down));
    assert_eq!(cursor(&app), SettingsItem::General);
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("│ GENERAL"), "{screen}");
    assert!(screen.contains("▸ General"), "{screen}");
    // Stepping down the projects, each one shows as it's reached.
    for p in 0..30 {
        app.on_key(key(KeyCode::Down));
        assert_eq!(cursor(&app), SettingsItem::Project(p));
        let name = app.projects[p].name.clone();
        let screen = draw(&mut app, 80, 24);
        assert!(screen.contains(&format!("▸ {name} ")), "{name} not shown:\n{screen}");
    }
}

#[test]
fn the_settings_list_scrolls_only_as_far_as_the_cursor_needs() {
    let top = |app: &App| match &app.mode {
        Mode::Settings(s) => s.top,
        _ => panic!("Settings closed"),
    };
    let mut app = many_projects(30);
    app.open_settings(SettingsItem::Project(29), false);
    draw(&mut app, 80, 24);
    let scrolled = top(&app);
    assert!(scrolled > 0);
    // Back up one: that row was in view already, so the list stays put.
    app.on_key(key(KeyCode::Up));
    assert_eq!(cursor(&app), SettingsItem::Project(28));
    let screen = draw(&mut app, 80, 24);
    assert_eq!(top(&app), scrolled);
    assert!(screen.contains("▸ acme-28 ") && screen.contains("  acme-29 "), "{screen}");
}

// ---- Settings → General ---------------------------------------------------------------------

#[test]
fn settings_save_the_scrollback() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    for _ in 0..4 {
        app.on_key(key(KeyCode::Down));
    }
    assert_eq!(field(&app, "Scrollback"), "10,000 rows");
    app.on_key(key(KeyCode::Left));
    assert_eq!(field(&app, "Scrollback"), "5,000 rows");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(app.config.scrollback, 5_000);
    assert_eq!(store::load_config().unwrap().scrollback, 5_000);
    // Saving the other settings leaves it be.
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.config.scrollback, 5_000);
}

#[test]
fn settings_turn_voice_on_and_say_who_can_listen() {
    const VOICE: &str = "Voice on remote boxes";
    let mut app = acme_app();
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(field(&app, VOICE), "Off");
    assert!(hint(&app, VOICE).contains("any program running as you on the box can listen"));
    app.on_key(key(KeyCode::Up));
    app.on_key(key(KeyCode::Right));
    app.on_key(key(KeyCode::Enter));
    assert!(app.config.voice && store::load_config().unwrap().voice);
}

/// Whether the Settings form has a row `label`.
fn has_row(app: &App, label: &str) -> bool {
    settings_form(app).field(label).is_some()
}

/// The line under the Settings form's row `label`.
fn hint(app: &App, label: &str) -> String {
    settings_form(app).field(label).unwrap().hint.clone()
}

/// Settings → General, editing.
fn general(app: &mut App) {
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
}

/// The limit on a login that reports no usage limits: dollars a month, and once one is set, the
/// day it resets and what's spent so far, which the user corrects from `/usage`.
#[test]
fn settings_take_a_limit_in_dollars_and_the_day_it_resets() {
    use crate::store::Cli;
    let mut app = acme_app();
    // A response's cost was seen, and no limits.
    app.cost_seen = true;
    // A percent set under another login: not in use here, and no save touches it.
    Cli::Claude.set_limit(&mut app.config, Some(80));
    general(&mut app);
    assert_eq!(
        (field(&app, "Claude limit"), hint(&app, "Claude limit").as_str()),
        ("".into(), "$ a month; empty for no limit")
    );
    // With no limit set, its row is all there is.
    assert!(!has_row(&app, "Resets on day") && !has_row(&app, "Spent so far"));
    assert!(!has_row(&app, "Monthly cap"));
    // An amount that isn't one changes nothing, and says what one is: digits, with no separator
    // for thousands, as other countries write those the other way round.
    let form = "The limit is an amount in dollars, like 2800 or 2800.50, with no separator for thousands; empty for no limit";
    for (odd, said) in [
        ("five hundred", form),
        ("2.800,00", form),
        ("2,800.00", form),
        ("-5", form),
        ("12.345", form),
        ("80%", form),
        ("0", "The limit is above zero; empty for no limit"),
        ("5000000000", "The limit is at most 1000000000 dollars; empty for no limit"),
    ] {
        fill(&mut app, "Claude limit", odd);
        submit(&mut app);
        assert_eq!(form_error(&app).unwrap(), said, "{odd}");
        assert_eq!(app.config.claude_cap(), None, "{odd}");
        assert!(!config_file().contains("claude_cap"), "{odd}");
    }
    fill(&mut app, "Claude limit", "499.50");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!((app.config.claude_cap(), app.config.cap_day()), (Some(499_500_000), 1));
    // Set, it shows as it was typed, with the rows a limit in dollars needs under it: amounts
    // the same way in both, with the `$`.
    assert_eq!(field(&app, "Claude limit"), "$499.50");
    assert_eq!(hint(&app, "Claude limit"), "$ a month; sessions stop at the limit");
    assert_eq!(field(&app, "Resets on day"), "1");
    assert_eq!(field(&app, "Spent so far"), "$0");
    assert_eq!(hint(&app, "Resets on day"), "of the month, at local midnight");
    assert_eq!(hint(&app, "Spent so far"), "taskman's count; set it from /usage");
    general(&mut app);
    fill(&mut app, "Claude limit", "$600");
    for odd in ["0", "32", "first", ""] {
        fill(&mut app, "Resets on day", odd);
        submit(&mut app);
        assert_eq!(form_error(&app).unwrap(), "The reset day is a day of the month, 1 to 31");
        assert_eq!(
            app.config.claude_cap(),
            Some(499_500_000),
            "nothing is saved when something is wrong"
        );
    }
    fill(&mut app, "Resets on day", "31");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!((app.config.claude_cap(), app.config.cap_day()), (Some(600_000_000), 31));
    let saved = store::load_config().unwrap();
    assert_eq!((saved.claude_cap(), saved.cap_day()), (Some(600_000_000), 31));
    // A whole amount shows without its cents.
    assert_eq!(field(&app, "Claude limit"), "$600");
    assert_eq!(field(&app, "Resets on day"), "31");
    assert!(config_file().contains(r#""claude_cap_usd": 600.0"#), "{}", config_file());
    // Emptied, there's no limit, and the rows under it go; the first of the month isn't written,
    // being what's assumed.
    general(&mut app);
    fill(&mut app, "Claude limit", "");
    fill(&mut app, "Resets on day", "1");
    submit(&mut app);
    assert_eq!(app.config.claude_cap(), None);
    assert!(!config_file().contains("claude_cap"), "{}", config_file());
    assert!(!has_row(&app, "Resets on day") && !has_row(&app, "Spent so far"));
    // The row still takes dollars, so another amount can be entered: here, and when Settings is
    // opened again.
    assert!(settings_form(&app).field("Claude limit").unwrap().is_text());
    general(&mut app);
    fill(&mut app, "Claude limit", "700");
    submit(&mut app);
    assert_eq!(
        (app.config.claude_cap(), field(&app, "Claude limit").as_str()),
        (Some(700_000_000), "$700")
    );
    // None of that touched the ledger, or the limit in the other unit.
    assert_eq!(spend_file(), "");
    assert_eq!(Cli::Claude.limit(&app.config), Some(80));
    assert!(config_file().contains(r#""claude_limit_percent": 80"#), "{}", config_file());
}

/// A limit saved in Settings holds from that save, and one removed there holds nothing from its
/// save: both said at once, with no wait for the next status poll, in which a session would
/// start past the one or be said to wait on the other.
#[test]
fn a_limit_saved_in_settings_holds_from_the_save() {
    use crate::store::Cli;
    let mut app = acme_app();
    reads(&app, "ENG-52", Cli::Claude, 83.0, 60);
    app.poll_status();
    general(&mut app);
    choose(&mut app, "Claude limit", "80% of the week");
    submit(&mut app);
    assert!(app.limited(Cli::Claude));
    assert_eq!(
        toast(&app),
        Some(
            "Claude limit reached (80% of the week): sessions stop after their turn · Enter in \
             one to carry on"
        )
    );
    general(&mut app);
    choose(&mut app, "Claude limit", "no limit");
    submit(&mut app);
    assert!(!app.limited(Cli::Claude));
    assert_eq!(
        toast(&app),
        Some("Claude is under its limit again · stopped sessions start when selected")
    );
}

/// Where a CLI's login reports usage limits, its limit is a percent of the week's, with where the
/// week stands now under it, and no row takes dollars. A cap from before isn't in use: its reset
/// day and a correction are neither shown nor touched by a save, and the cap has a row only to
/// say it's there and remove it.
#[test]
fn settings_take_a_limit_as_a_percent_of_the_week() {
    use crate::store::Cli;
    let mut app = acme_app();
    app.config.set_claude_cap(Some(500_000_000));
    app.config.set_cap_day(15);
    let now = crate::util::now();
    let period = crate::spend::Period::at(now, 15).unwrap();
    app.spend.correct(&period, 150_000_000, now);
    reads(&app, "ENG-52", Cli::Claude, 41.0, 60);
    app.poll_status();
    general(&mut app);
    assert_eq!(field(&app, "Claude limit"), "no limit");
    assert_eq!(hint(&app, "Claude limit"), "now 41%; sessions stop at the limit");
    assert!(!has_row(&app, "Resets on day") && !has_row(&app, "Spent so far"));
    assert_eq!(field(&app, "Monthly cap"), "keep $500");
    assert_eq!(hint(&app, "Monthly cap"), "not in use now");
    assert!(!settings_form(&app).field("Monthly cap").unwrap().is_text());
    choose(&mut app, "Claude limit", "80% of the week");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(Cli::Claude.limit(&app.config), Some(80));
    assert!(config_file().contains(r#""claude_limit_percent": 80"#), "{}", config_file());
    assert_eq!(field(&app, "Claude limit"), "80% of the week");
    // Kept, the cap and what goes with it are as they were.
    assert_eq!((app.config.claude_cap(), app.config.cap_day()), (Some(500_000_000), 15));
    assert!(config_file().contains(r#""claude_cap_day": 15"#), "{}", config_file());
    assert_eq!(app.spend.spent(&period), 150_000_000);
    assert_eq!(field(&app, "Monthly cap"), "keep $500");
    // Codex's limit is its own: ENG-61 runs in it, and nothing has come from it yet.
    assert_eq!(field(&app, "Codex limit"), "no limit");
    assert_eq!(hint(&app, "Codex limit"), "no reading yet");
    assert_eq!(Cli::Codex.limit(&app.config), None);
    general(&mut app);
    choose(&mut app, "Codex limit", "95% of the week");
    submit(&mut app);
    assert_eq!(
        (Cli::Claude.limit(&app.config), Cli::Codex.limit(&app.config)),
        (Some(80), Some(95))
    );
    // Back to no limit, it isn't written.
    general(&mut app);
    choose(&mut app, "Claude limit", "no limit");
    submit(&mut app);
    assert_eq!(Cli::Claude.limit(&app.config), None);
    assert!(!config_file().contains("claude_limit_percent"), "{}", config_file());
    assert!(config_file().contains(r#""codex_limit_percent": 95"#), "{}", config_file());
    // A percent set by hand in the config file is offered among the steps, and a save keeps it.
    Cli::Claude.set_limit(&mut app.config, Some(85));
    general(&mut app);
    assert_eq!(field(&app, "Claude limit"), "85% of the week");
    choose(&mut app, "Claude limit", "90% of the week");
    app.on_key(key(KeyCode::Left));
    assert_eq!(field(&app, "Claude limit"), "85% of the week");
    submit(&mut app);
    assert_eq!(Cli::Claude.limit(&app.config), Some(85));
    // Removed, the cap is gone from the config file and its row from the form; the percent
    // stays.
    general(&mut app);
    choose(&mut app, "Monthly cap", "remove");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(app.config.claude_cap(), None);
    assert!(!config_file().contains("claude_cap_usd"), "{}", config_file());
    assert!(!has_row(&app, "Monthly cap"));
    assert_eq!(Cli::Claude.limit(&app.config), Some(85));
}

/// What a limit is counted in goes by what the login reports, never by asking: a percent until a
/// response's cost is seen with no limits, dollars from then, and a percent for good once limits
/// are reported. A login that reports limits is never shown a row that takes dollars, with a cap
/// set or not, and the footer shows the spend only where the row is in dollars.
#[test]
fn a_limits_unit_follows_what_the_login_reports() {
    use crate::store::Cli;
    // Claude's row as Settings → General has it when opened now: whether it's typed, and the
    // line under it.
    let row = |app: &mut App| {
        app.open_settings(SettingsItem::General, false);
        let row = settings_form(app).field("Claude limit").unwrap();
        (row.is_text(), row.hint.clone())
    };
    let percent = |hint: &str| (false, hint.to_string());
    let dollars = (true, "$ a month; sessions stop at the limit".to_string());
    let mut app = acme_app();
    // Nothing known yet, as on a fresh install.
    assert_eq!(row(&mut app), percent("no reading yet"));
    // A cap alone says nothing of the login: the first version of the cap showed its fields to
    // everyone. The row stays a percent, the cap can only be kept or removed, and the footer
    // shows no spend against it.
    app.config.set_claude_cap(Some(500_000_000));
    app.config.set_cap_day(crate::spend::day_away(crate::util::now()));
    assert_eq!(row(&mut app), percent("no reading yet"));
    assert_eq!(field(&app, "Monthly cap"), "keep $500");
    assert!(!has_row(&app, "Resets on day") && !has_row(&app, "Spent so far"));
    assert_eq!(usage(&app), None);
    // Every start notes its cost once before its first response: no news of the login. Nor is
    // the cost a resumed conversation is given back, which is where that start begins.
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-53", "41-2", 215.0);
    app.poll_status();
    assert!(!app.cost_seen);
    assert_eq!(row(&mut app), percent("no reading yet"));
    assert_eq!(usage(&app), None);
    // A response's cost, and no limits with it: dollars, and the footer's estimate.
    costs(&app, "ENG-52", "41-1", 0.25);
    app.poll_status();
    assert_eq!(row(&mut app), dollars);
    assert!(!has_row(&app, "Monthly cap") && has_row(&app, "Spent so far"));
    assert_eq!(usage(&app).unwrap(), "Claude: ~0%");
    // (The $215 given back to ENG-53 is where its start began, so none of it is spend.)
    // Codex reports no cost: its limit is a percent whatever Claude's is.
    assert!(!settings_form(&app).field("Codex limit").unwrap().is_text());
    // The ledger a taskman saved says it of sessions long closed too, so the next taskman goes
    // by its listed sessions' records, not by the ledger.
    a_minute_on(&mut app);
    app.poll_status();
    assert!(spend_file().contains("counters"), "{}", spend_file());
    let mut next = crate::app::test_support::offline(crate::app::test_support::acme());
    next.load_spend();
    assert_eq!(row(&mut next), percent("no reading yet"));
    next.poll_status();
    // (With no cap: this one's was set in memory only, and the config file has none.)
    assert_eq!(row(&mut next), (true, "$ a month; empty for no limit".to_string()));
    // Limits reported: a percent from then on, the cap kept but not in use.
    reads(&app, "ENG-52", Cli::Claude, 41.0, 60);
    app.poll_status();
    assert_eq!(row(&mut app), percent("now 41%; sessions stop at the limit"));
    assert!(!has_row(&app, "Resets on day") && !has_row(&app, "Spent so far"));
    assert_eq!(field(&app, "Monthly cap"), "keep $500");
    assert_eq!(usage(&app).unwrap(), "Claude: 41%");

    // Limits once reported are the truth for good, live or not: a week that has reset since,
    // with no response yet, leaves a percent with no reading, never dollars or the estimate.
    let mut app = acme_app();
    cap(&mut app, 500.0);
    assert_eq!(row(&mut app), (true, "$ a month; sessions stop at the limit".to_string()));
    let now = crate::util::now();
    let week = crate::limits::Window { minutes: 10080, resets_at: Some(now - 3600), used: 62.0 };
    let reading = crate::limits::Reading {
        at: now - 7200,
        cli: Cli::Claude.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
    assert_eq!(app.limits.week(Cli::Claude, now), None, "the reading isn't live");
    assert_eq!(row(&mut app), percent("no reading yet"));
    assert_eq!(usage(&app), None);
}

/// A response's cost in any listed session's record is the evidence, whichever the poll reads
/// last: the records read after it, of sessions with no response yet, don't take it back.
#[test]
fn a_cost_seen_in_one_record_stays_seen_after_the_others_are_read() {
    use crate::store::Cli;
    let mut app = acme_app();
    let keys: Vec<String> = (app.tickets.iter())
        .filter(|tv| tv.t.cli == Cli::Claude)
        .map(|tv| tv.t.key.clone())
        .collect();
    assert!(keys.len() > 2, "the poll must read records after the first");
    // The first listed has had a response; the rest only started.
    costs(&app, &keys[0], "41-1", 0.0);
    costs(&app, &keys[0], "41-1", 0.25);
    for key in &keys[1..] {
        costs(&app, key, "41-1", 0.0);
    }
    app.poll_status();
    assert!(app.cost_seen);
    app.open_settings(SettingsItem::General, false);
    assert!(settings_form(&app).field("Claude limit").unwrap().is_text());
    // Nor does a poll that reads nothing new.
    app.poll_status();
    assert!(app.cost_seen);
}

/// Whether Claude's limit row in the Settings form takes dollars.
fn takes_dollars(app: &App) -> bool {
    settings_form(app).field("Claude limit").unwrap().is_text()
}

/// A limit's row keeps its form from when Settings opens until it closes: news of the login
/// that comes meanwhile, or a save, doesn't change it under the user, and a value just entered
/// is never hidden under the other unit's row. Here it opens in dollars, and limits are reported
/// while it's open.
#[test]
fn a_limit_row_in_dollars_keeps_its_form_while_settings_is_open() {
    use crate::store::Cli;
    let typed = takes_dollars;
    let mut app = acme_app();
    app.cost_seen = true;
    general(&mut app);
    assert!(typed(&app));
    reads(&app, "ENG-52", Cli::Claude, 41.0, 60);
    app.poll_status();
    fill(&mut app, "Claude limit", "500");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    // Saved, and still shown as it was entered.
    assert_eq!(app.config.claude_cap(), Some(500_000_000));
    assert!(typed(&app));
    assert_eq!(field(&app, "Claude limit"), "$500");
    // Moving through the list and back doesn't change it either.
    app.on_key(key(KeyCode::Down));
    assert!(!has_row(&app, "Claude limit"), "another item's form");
    app.on_key(key(KeyCode::Up));
    assert!(typed(&app));
    // Opened again, it's the percent the login counts in, with the cap kept under it.
    general(&mut app);
    assert!(!typed(&app));
    assert_eq!(hint(&app, "Claude limit"), "now 41%; sessions stop at the limit");
    assert_eq!(field(&app, "Monthly cap"), "keep $500");
}

/// The same the other way: opened as a percent with nothing known, and a response's cost is seen
/// while it's open.
#[test]
fn a_limit_row_in_percent_keeps_its_form_while_settings_is_open() {
    use crate::store::Cli;
    let typed = takes_dollars;
    let mut app = acme_app();
    general(&mut app);
    assert!(!typed(&app));
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 0.25);
    app.poll_status();
    assert!(app.cost_seen);
    choose(&mut app, "Claude limit", "80% of the week");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(Cli::Claude.limit(&app.config), Some(80));
    assert_eq!(field(&app, "Claude limit"), "80% of the week");
    general(&mut app);
    assert!(typed(&app));
}

/// Which CLIs have a row is kept too: a limit set to no limit for a CLI with no session keeps
/// its row until Settings closes.
#[test]
fn a_limit_row_stays_until_settings_closes() {
    use crate::store::Cli;
    let mut app = acme_app();
    app.tickets.retain(|tv| tv.t.cli == Cli::Claude);
    app.sel = 0;
    Cli::Codex.set_limit(&mut app.config, Some(80));
    general(&mut app);
    choose(&mut app, "Codex limit", "no limit");
    submit(&mut app);
    assert_eq!(Cli::Codex.limit(&app.config), None);
    assert!(has_row(&app, "Codex limit"));
    general(&mut app);
    assert!(!has_row(&app, "Codex limit"));
}

/// A limit in the config file that isn't a value for it is read as not set, and said at start:
/// one notice for all of them, shown by the first tick. The rows show none, and a save of the
/// form, of whatever row, then takes each out of the file: also those with no row of their own.
#[test]
fn a_limit_that_is_not_one_is_said_at_start_and_read_as_not_set() {
    use crate::store::Cli;
    let mut app = acme_app();
    app.say_odd_limits();
    app.expire_toast();
    assert_eq!(toast(&app), None);
    app.config.claude_limit_percent = Some(serde_json::json!("80"));
    app.config.codex_limit_percent = Some(serde_json::json!(250));
    app.config.claude_cap_usd = Some(serde_json::json!("$500"));
    app.config.claude_cap_day = Some(serde_json::json!(256));
    app.save_config();
    app.say_odd_limits();
    assert_eq!(toast(&app), None, "it waits for the tick");
    app.expire_toast();
    // What to do first, then the keys, by name alone: a narrow footer cuts those.
    let said = toast(&app).unwrap().to_string();
    assert!(said.starts_with("Limits in "), "{said}");
    assert!(
        said.ends_with(
            "config.json not valid, so not in force · fix them in the file, or save Settings \
             (ctrl+a ,) → General to drop them: claude_limit_percent, codex_limit_percent, \
             claude_cap_usd, claude_cap_day"
        ),
        "{said}"
    );
    // Said once.
    app.toast = None;
    app.expire_toast();
    assert_eq!(toast(&app), None);
    general(&mut app);
    assert_eq!(field(&app, "Claude limit"), "no limit");
    assert_eq!(field(&app, "Codex limit"), "no limit");
    assert!(!has_row(&app, "Monthly cap"), "a cap that isn't one is none");
    // A save of other rows: Claude's own is left as it's shown.
    choose(&mut app, "Theme", "Dark");
    choose(&mut app, "Codex limit", "70% of the week");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!((Cli::Claude.limit(&app.config), Cli::Codex.limit(&app.config)), (None, Some(70)));
    // The file says what the form showed: the row that was set, and nothing of the rest.
    assert!(config_file().contains(r#""codex_limit_percent": 70"#), "{}", config_file());
    for key in ["claude_limit_percent", "claude_cap_usd", "claude_cap_day"] {
        assert!(!config_file().contains(key), "{key} is still in {}", config_file());
    }
    assert!(app.config.odd_limits().is_empty());
    // So the next start has nothing to say.
    let mut app = acme_app();
    Cli::Codex.set_limit(&mut app.config, Some(70));
    app.say_odd_limits();
    app.expire_toast();
    assert_eq!(toast(&app), None);
}

/// A save that's refused changes nothing: a value the config file has that isn't a limit stays
/// in it, as the rest does.
#[test]
fn a_refused_save_leaves_an_odd_limit_in_the_config_file() {
    let mut app = acme_app();
    app.cost_seen = true;
    app.config.claude_cap_day = Some(serde_json::json!("15"));
    app.save_config();
    general(&mut app);
    fill(&mut app, "Claude limit", "five hundred");
    submit(&mut app);
    assert!(form_error(&app).is_some());
    assert!(config_file().contains(r#""claude_cap_day": "15""#), "{}", config_file());
    assert_eq!(app.config.odd_limits().len(), 1);
}

/// Each CLI the user has sessions in has a row for its limit, and no other has.
#[test]
fn settings_have_a_limit_row_for_each_cli_in_use() {
    use crate::store::Cli;
    let rows = |app: &mut App| -> Vec<&'static str> {
        app.open_settings(SettingsItem::General, false);
        let labels = settings_form(app).fields.iter().map(|f| f.label);
        labels.filter(|label| label.ends_with(" limit")).collect()
    };
    // `acme_app` with only the sessions that run in `cli`.
    let only = |cli: Cli| {
        let mut app = acme_app();
        app.tickets.retain(|tv| tv.t.cli == cli);
        app.sel = 0;
        app
    };
    // ENG-61 runs in Codex, the rest in Claude.
    assert_eq!(rows(&mut acme_app()), ["Claude limit", "Codex limit"]);
    assert_eq!(rows(&mut only(Cli::Claude)), ["Claude limit"]);
    let mut app = only(Cli::Codex);
    assert_eq!(rows(&mut app), ["Codex limit"]);
    // Codex's limit is a percent, whatever is known of Claude's spend.
    app.cost_seen = true;
    app.open_settings(SettingsItem::General, false);
    assert!(!settings_form(&app).field("Codex limit").unwrap().is_text());
    // A limit set for the other CLI stays in reach with none of its sessions listed.
    Cli::Claude.set_limit(&mut app.config, Some(80));
    assert_eq!(rows(&mut app), ["Claude limit", "Codex limit"]);
    Cli::Claude.set_limit(&mut app.config, None);
    assert_eq!(rows(&mut app), ["Codex limit"]);
    app.config.set_claude_cap(Some(500_000_000));
    assert_eq!(rows(&mut app), ["Claude limit", "Codex limit"]);
    app.config.set_claude_cap(None);
    // And one set in the config file to what isn't a limit: with a row in Settings, a save
    // there is in reach, which takes it out of the file.
    app.config.claude_limit_percent = Some(serde_json::json!(250));
    assert_eq!(rows(&mut app), ["Claude limit", "Codex limit"]);
    app.config.claude_limit_percent = None;
    assert_eq!(rows(&mut app), ["Codex limit"]);
    // So does a CLI whose limits were read: a closed ticket's reading stays merged.
    let mut app = only(Cli::Claude);
    let week = crate::limits::Window { minutes: 10080, resets_at: None, used: 14.0 };
    let now = crate::util::now();
    let reading = crate::limits::Reading {
        at: now,
        cli: Cli::Codex.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
    assert_eq!(rows(&mut app), ["Claude limit", "Codex limit"]);
    assert_eq!(hint(&app, "Codex limit"), "now 14%; sessions stop at the limit");
    // With no session at all, the CLI new sessions start in.
    let mut app = acme_app();
    app.tickets.clear();
    assert_eq!(rows(&mut app), ["Claude limit"]);
}

#[test]
fn settings_correct_what_is_spent_so_far_and_taskman_counts_on_from_it() {
    let mut app = acme_app();
    cap(&mut app, 500.0);
    // Another reset day, as far from today as the first.
    let day = app.config.cap_day();
    let other = crate::spend::day_away(crate::util::now() + 86_400);
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    // The field opens with taskman's own count, and saving the form as it is corrects nothing.
    general(&mut app);
    assert_eq!(field(&app, "Spent so far"), "$100");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert!(!spend_file().contains(r#""correction""#), "{}", spend_file());
    // What `/usage` says: more than taskman saw, as some was spent outside it.
    general(&mut app);
    fill(&mut app, "Spent so far", "2.800,00");
    submit(&mut app);
    assert_eq!(
        form_error(&app).unwrap(),
        "Spent so far is an amount in dollars, like 2800 or 2800.50, with no separator for thousands; empty to go by taskman's own count"
    );
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    fill(&mut app, "Spent so far", "180");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(usage(&app).unwrap(), "Claude: ~36%");
    assert_eq!(field(&app, "Spent so far"), "$180");
    assert!(spend_file().contains(r#""correction""#), "{}", spend_file());
    // Saving the form for something else keeps it.
    general(&mut app);
    choose(&mut app, "Scrollback", "5,000 rows");
    submit(&mut app);
    assert_eq!((toast(&app), usage(&app).unwrap().as_str()), (Some("Saved"), "Claude: ~36%"));
    assert!(spend_file().contains(r#""correction""#), "{}", spend_file());
    // It counts on from there.
    costs(&app, "ENG-52", "41-1", 110.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~38%");
    // A taskman started after it has the correction too.
    let mut next = crate::app::test_support::offline(crate::app::test_support::acme());
    cap(&mut next, 500.0);
    next.load_spend();
    next.poll_status();
    assert_eq!(usage(&next).unwrap(), "Claude: ~38%");
    // Emptied, taskman's own count shows again.
    general(&mut app);
    assert_eq!(field(&app, "Spent so far"), "$190");
    fill(&mut app, "Spent so far", "");
    submit(&mut app);
    assert_eq!(usage(&app).unwrap(), "Claude: ~22%");
    assert_eq!(field(&app, "Spent so far"), "$110");
    assert!(!spend_file().contains(r#""correction""#), "{}", spend_file());
    // Less than taskman counted, as when a session's cost is at list prices and the bill isn't.
    general(&mut app);
    fill(&mut app, "Spent so far", "$55.5");
    submit(&mut app);
    assert_eq!(usage(&app).unwrap(), "Claude: ~11%");
    // Another reset day is another period: the correction was of the old one, and goes, and the
    // toast says so.
    general(&mut app);
    fill(&mut app, "Resets on day", &other.to_string());
    submit(&mut app);
    assert_eq!(app.config.cap_day(), other);
    assert_eq!(
        toast(&app),
        Some("Saved · the correction to what's spent was for the old reset day, and is dropped")
    );
    assert!(!spend_file().contains(r#""correction""#), "{}", spend_file());
    // Back on the day it was, the count is taskman's own again.
    general(&mut app);
    fill(&mut app, "Resets on day", &day.to_string());
    submit(&mut app);
    assert_eq!(usage(&app).unwrap(), "Claude: ~22%");
    // A day and a correction changed together: the correction is of the new period.
    general(&mut app);
    fill(&mut app, "Resets on day", &other.to_string());
    fill(&mut app, "Spent so far", "250");
    submit(&mut app);
    assert_eq!(usage(&app).unwrap(), "Claude: ~50%");
}

/// A reset day set by hand to what isn't one is read as the first, which the form shows, and
/// saving the form isn't taken for a change of it: a correction made under it stays, and the
/// file no longer has the value.
#[test]
fn settings_keep_a_correction_with_a_reset_day_set_by_hand() {
    let mut app = acme_app();
    cap(&mut app, 500.0);
    app.config.claude_cap_day = Some(serde_json::json!("15"));
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    app.poll_status();
    // A correction made before, under that day: the period is the first's.
    let now = crate::util::now();
    let period = crate::spend::Period::at(now, app.config.cap_day()).unwrap();
    assert_eq!(Some(period), crate::spend::Period::at(now, 1));
    app.spend.correct(&period, 150_000_000, now);
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(field(&app, "Resets on day"), "1");
    assert_eq!(field(&app, "Spent so far"), "$150");
    submit(&mut app);
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!((app.spend.spent(&period), app.config.cap_day()), (150_000_000, 1));
    assert!(app.config.claude_cap_day.is_none() && !config_file().contains("claude_cap_day"));
}

/// A correction that can't be saved says so: never just "Saved".
#[test]
fn settings_say_when_a_correction_is_not_saved() {
    let mut app = acme_app();
    cap(&mut app, 500.0);
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    // A folder where the ledger goes: it can't be written.
    let path = store::state_dir().join("spend.json");
    std::fs::create_dir_all(path.join("in-the-way")).unwrap();
    general(&mut app);
    fill(&mut app, "Spent so far", "180");
    submit(&mut app);
    let said = toast(&app).unwrap().to_string();
    assert!(said.starts_with("Couldn't save ") && said.contains("spend.json"), "{said}");
    assert!(
        said.ends_with(
            "; the correction is kept until taskman quits, and taskman tries again each minute"
        ),
        "{said}"
    );
    // It's in force meanwhile, and the next try, a minute on, saves it without a word.
    assert_eq!(usage(&app).unwrap(), "Claude: ~36%");
    std::fs::remove_dir_all(&path).unwrap();
    app.toast = None;
    a_minute_on(&mut app);
    app.poll_status();
    assert_eq!(toast(&app), None);
    assert!(spend_file().contains(r#""correction""#), "{}", spend_file());

    // A ledger a newer taskman saved: the correction is in force till taskman quits, and the
    // file is left as it is.
    let newer = r#"{"format":2,"counters":{}}"#;
    std::fs::write(&path, newer).unwrap();
    let mut app = crate::app::test_support::offline(crate::app::test_support::acme());
    cap(&mut app, 500.0);
    app.load_spend();
    app.poll_status();
    general(&mut app);
    fill(&mut app, "Spent so far", "90");
    submit(&mut app);
    let said = toast(&app).unwrap().to_string();
    assert!(
        said.starts_with("Saved; the correction is kept only until taskman quits: ")
            && said.ends_with("spend.json couldn't be read, and isn't written over"),
        "{said}"
    );
    assert_eq!(usage(&app).unwrap(), "Claude: ~18%");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
}

/// A number set by hand in the config file is kept, and offered among the presets.
#[test]
fn settings_keep_a_scrollback_set_by_hand() {
    let mut app = acme_app();
    app.config.scrollback = 3_000;
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    for _ in 0..4 {
        app.on_key(key(KeyCode::Down));
    }
    assert_eq!(field(&app, "Scrollback"), "3,000 rows");
    app.on_key(key(KeyCode::Right));
    assert_eq!(field(&app, "Scrollback"), "5,000 rows");
    app.on_key(key(KeyCode::Left));
    app.on_key(key(KeyCode::Left));
    assert_eq!(field(&app, "Scrollback"), "2,000 rows");
    app.on_key(key(KeyCode::Esc));
    assert_eq!(app.config.scrollback, 3_000);
}

#[test]
fn settings_save_how_to_notify() {
    let mut app = acme_app();
    assert_eq!(app.config.notify, crate::notify::Setting::Auto);
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    for _ in 0..7 {
        app.on_key(key(KeyCode::Down));
    }
    assert_eq!(field(&app, "Notify when you're away"), "Desktop or terminal");
    app.on_key(key(KeyCode::Right));
    assert_eq!(field(&app, "Notify when you're away"), "Terminal only (OSC 9)");
    app.on_key(key(KeyCode::Right));
    assert_eq!(field(&app, "Notify when you're away"), "Off");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(toast(&app), Some("Saved"));
    assert_eq!(app.config.notify, crate::notify::Setting::Off);
    let saved = std::fs::read_to_string(store::config_path()).unwrap();
    assert!(saved.contains(r#""notify": "off""#), "{saved}");
}

#[test]
fn the_focused_settings_field_and_its_keys_show_at_80x24() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    for _ in 0..7 {
        app.on_key(key(KeyCode::Down));
    }
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("Notify when you're away"), "focused field off screen:\n{screen}");
    assert!(screen.contains("Esc back to list"), "key hints off screen:\n{screen}");
}

/// However small the screen, the forms draw: the keys first, then what room is left.
#[test]
fn forms_draw_on_a_tiny_screen() {
    for (w, h) in [(40, 10), (30, 6), (20, 4), (10, 3)] {
        let mut app = acme_app();
        app.open_settings(SettingsItem::General, true);
        draw(&mut app, w, h);
        app.on_key(key(KeyCode::Up));
        draw(&mut app, w, h);
        let mut app = acme_app();
        app.on_key(ctrl('a'));
        app.on_key(key(KeyCode::Char('n')));
        draw(&mut app, w, h);
    }
}

/// What `take_input` hands on from `text`, read in one go, as the event loop does.
fn read(app: &mut App, text: &str) -> Vec<crossterm::event::Event> {
    let mut out = Vec::new();
    for ev in crate::theme::as_crossterm_reads(text) {
        app.take_input(ev, &mut out);
    }
    app.end_input(&mut out);
    out
}

/// In tmux, the focus coming back or a new size (a client attaching) asks the terminal again for
/// its colours; the reply redraws in them and is what sessions are told from then, and keys typed
/// meanwhile all arrive.
#[test]
fn in_tmux_the_focus_coming_back_asks_for_the_colours_again() {
    use crate::theme::Probe;
    use std::time::{Duration, Instant};
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-52", "");
    let told = |app: &App| {
        let tv = app.tickets.iter().find(|tv| tv.t.key == "ENG-52").unwrap();
        tv.session.as_ref().unwrap().parser.lock().unwrap().callbacks().colours.bg
    };
    app.in_tmux = true;
    let now = Instant::now();
    app.focus_gained(now);
    app.ask_colours_again(now + Duration::from_millis(50));
    assert!(!app.ask_colours, "tmux doesn't know them yet");
    app.ask_colours_again(now + Duration::from_millis(100));
    assert!(std::mem::take(&mut app.ask_colours));
    assert!(!app.theme.light);

    app.dirty.store(false, std::sync::atomic::Ordering::Relaxed);
    let typed = read(&mut app, "ab\x1b]11;rgb:ffff/ffff/ffff\x07c");
    assert_eq!(typed, crate::theme::as_crossterm_reads("abc"));
    assert!(app.theme.light);
    assert!(app.dirty.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(told(&app), [255; 3]);
    // Answered: no more queries.
    app.ask_colours_again(now + Duration::from_secs(5));
    assert!(!app.ask_colours);

    // A new size asks again too: a client attaching gives one.
    app.resized(now);
    app.ask_colours_again(now + Duration::from_millis(100));
    assert!(std::mem::take(&mut app.ask_colours));

    // A reply with no colour in it changes nothing; neither does an fg alone change the bg.
    let before = app.probe;
    app.focus_gained(now);
    app.ask_colours_again(now + Duration::from_millis(100));
    read(&mut app, "\x1b]11;rgb:zz/zz/zz\x07");
    assert_eq!(app.probe, before);
    read(&mut app, "\x1b]10;rgb:1010/2020/3030\x07");
    assert_eq!(app.probe, Probe { fg: Some([0x10, 0x20, 0x30]), ..before });
}

/// Run directly in a terminal, the focus coming back or a new size asks nothing, and Alt+] is a
/// key as ever.
#[test]
fn outside_tmux_the_focus_coming_back_asks_nothing() {
    use std::time::{Duration, Instant};
    let mut app = acme_app();
    let now = Instant::now();
    app.focus_gained(now);
    app.resized(now);
    app.ask_colours_again(now + Duration::from_secs(1));
    assert!(!app.ask_colours);
    let typed = "\x1b]11;rgb:ffff/ffff/ffff\x07";
    assert_eq!(read(&mut app, typed), crate::theme::as_crossterm_reads(typed));
    assert!(!app.theme.light);
}

/// What reaches the app from `events`, read in one go as main.rs's `read_input` hands them on
/// (keep the two alike): each as it comes, so a focus-in can change how what follows is read.
fn read_as_the_loop_does(
    app: &mut App,
    events: Vec<crossterm::event::Event>,
) -> Vec<crossterm::event::Event> {
    use crossterm::event::Event;
    let (mut input, mut reached) = (Vec::new(), Vec::new());
    let mut hand_on = |app: &mut App, input: &mut Vec<Event>| {
        for ev in input.drain(..) {
            if ev == Event::FocusGained {
                app.focus_gained(std::time::Instant::now());
            }
            reached.push(ev);
        }
    };
    for ev in events {
        app.take_input(ev, &mut input);
        hand_on(app, &mut input);
    }
    app.end_input(&mut input);
    hand_on(app, &mut input);
    reached
}

/// A client attaching at another size: the resize asks, and crossterm reads the focus-in that came
/// with it only with the answer, in the same read. The focus-in asks again, and the answer after
/// it is still taken, not typed; so is one after a resize between a query and its answer.
#[test]
fn an_answer_read_after_a_focus_in_or_a_resize_is_not_typed() {
    use crate::theme::as_crossterm_reads;
    use crossterm::event::Event;
    use std::time::{Duration, Instant};
    let mut app = acme_app();
    app.in_tmux = true;
    let now = Instant::now();
    app.resized(now);
    app.ask_colours_again(now + Duration::from_millis(100));
    assert!(std::mem::take(&mut app.ask_colours));

    let mut events = vec![Event::FocusGained];
    events.extend(as_crossterm_reads(
        "\x1b]10;rgb:0000/0000/0000\x07\x1b]11;rgb:ffff/ffff/ffff\x07x",
    ));
    let reached = read_as_the_loop_does(&mut app, events);
    let mut want = vec![Event::FocusGained];
    want.extend(as_crossterm_reads("x"));
    assert_eq!(reached, want);
    assert!(app.theme.light);

    app.resized(Instant::now());
    let reached = read_as_the_loop_does(&mut app, as_crossterm_reads("\x1b]11;rgb:0/0/0\x07"));
    assert_eq!(reached, vec![]);
    assert!(!app.theme.light);
}

/// The fields a form shows.
fn shown_fields(form: &crate::app::Form) -> usize {
    form.fields.iter().filter(|f| !f.hidden).count()
}

/// Tabbing through a form, or going from Settings' list into its form, keeps the dialog where it
/// is and as big, though one field's keys (a choice's ←/→) wrap onto a row more than another's
/// and another lists presets or choices under it while it's focused.
#[test]
fn tabbing_through_a_form_keeps_the_dialog_still() {
    use SettingsItem::*;
    let h = 80;
    for w in [80, 100, 160] {
        // A project twice: its team's name short, and long enough to wrap if its hint changed
        // with the focus.
        let long = "Platform Engineering and Developer Tools";
        let items = [General, Project(0), Project(0), Account(0), NewProject, NewAccount];
        for (n, item) in items.into_iter().enumerate() {
            let mut app = acme_app();
            app.open_settings(item, false);
            let listed = draw(&mut app, w, h);
            app.on_key(key(KeyCode::Enter));
            // A project's form lists the tracker's teams and gh's accounts once it's edited, and
            // its hints change with what they find: from there on it keeps its size.
            if item == Project(0) {
                let team = if n == 1 { "Engineering" } else { long };
                answer_choices(&mut app, Ok(&[("ENG", team)]));
                gh_lists(&mut app, "github.com", &["you", "you-work"]);
            }
            let first = draw(&mut app, w, h);
            let at = dialog_at(&first, "Settings");
            if item != Project(0) {
                let both = format!("{listed}{first}");
                let from = dialog_at(&listed, "Settings");
                assert_eq!(at, from, "{item:?} at {w} columns, from the list:\n{both}");
            }
            for _ in 0..=shown_fields(settings_form(&app)) {
                let screen = draw(&mut app, w, h);
                let form = settings_form(&app);
                let on = form.fields[form.focus].label;
                let both = format!("{first}{screen}");
                let now = dialog_at(&screen, "Settings");
                assert_eq!(now, at, "{item:?} at {w} columns, on {on}:\n{both}");
                app.on_key(key(KeyCode::Tab));
            }
        }
        // The Add form, for an agent and for a ticket: Type changes the fields, so each has its
        // own.
        for ticket in [false, true] {
            let mut app = acme_app();
            app.on_key(ctrl('a'));
            app.on_key(key(KeyCode::Char('n')));
            if ticket {
                switch_to_ticket(&mut app);
            }
            let Mode::Form(form) = &app.mode else { panic!("no form open") };
            let fields = shown_fields(form);
            let first = dialog_at(&draw(&mut app, w, h), "Add");
            for _ in 0..=fields {
                let screen = draw(&mut app, w, h);
                let Mode::Form(form) = &app.mode else { panic!("no form open") };
                let on = form.fields[form.focus].label;
                assert_eq!(dialog_at(&screen, "Add"), first, "at {w} columns, on {on}:\n{screen}");
                app.on_key(key(KeyCode::Tab));
            }
        }
    }
}

/// `taskman remote login` saves the service's address while a taskman runs: its next save keeps
/// what the file says, not what it read at start.
#[test]
fn a_save_keeps_the_service_address_set_meanwhile() {
    let mut app = acme_app();
    let set = |url: Option<&str>| {
        let config = store::Config { remote_url: url.map(String::from), ..Default::default() };
        store::save_config(&config).unwrap();
    };
    let saved = || store::load_config().unwrap().remote_url;
    set(Some("https://api.example.com"));
    app.save_config();
    assert_eq!(saved().as_deref(), Some("https://api.example.com"));
    assert!(!store::load_config().unwrap().accounts.is_empty(), "the rest is the app's");
    // With the file gone, the last one known is kept; taken out of the file, it stays out.
    std::fs::remove_file(store::config_path()).unwrap();
    app.save_config();
    assert_eq!(saved().as_deref(), Some("https://api.example.com"));
    set(None);
    app.save_config();
    assert_eq!(saved(), None);
}
