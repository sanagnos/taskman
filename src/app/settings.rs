//! The Settings popover (`prefix ,`): its list of General, projects, accounts and Help & feedback,
//! the keys that move through it, and the General form (the prefix key, updates, notifications).
//! Also the tip, once, when tmux or GNU screen has taskman's prefix too.

use super::accounts::first_account_provider;
use super::folders;
use super::limit::Unit;
use super::sleep::{after_choices, after_label, cap_choices, cap_label};
use super::sync::Msg;
use super::{App, Field, Form, FormKind, Mode};
use crate::store::{Cli, Layout};
use crate::{keys, limits, notify, spend, store, theme};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// One row of the Settings list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SettingsItem {
    General,
    Project(usize),
    NewProject,
    Account(usize),
    NewAccount,
    Help,
}

/// The Settings popover: updates, projects, accounts and Help & feedback on the left, the selected
/// one's form on the right.
pub struct Settings {
    pub items: Vec<SettingsItem>,
    pub cursor: usize,
    pub form: Box<Form>,
    /// Keys go to the form (true) or move through the list (false).
    pub editing: bool,
    /// The list row at the top of the view, moved as it's drawn to keep the cursor in view.
    pub top: usize,
    /// The General form's limit rows, as found when Settings opened (`App::limit_rows`): which
    /// CLIs, and what each limit is counted in. Kept while the user is in Settings, so a row
    /// never changes its form under them: not for a reading that comes meanwhile, and not for
    /// a save, after which a value just entered would be hidden under the other unit's row.
    /// They're found again on the way back from a dialog over Settings (removing an account or
    /// a project), where no form is being filled in.
    pub limits: Vec<(Cli, Unit)>,
}

/// The tip for a user whose multiplexer has taskman's prefix too: `tmux` is tmux's `prefix`
/// option, `screen` whether taskman runs in GNU screen, whose escape key is ctrl+a unless changed
/// (which can't be asked).
pub(super) fn prefix_tip(prefix: keys::Prefix, tmux: Option<&str>, screen: bool) -> Option<String> {
    let host = if tmux.and_then(keys::Prefix::parse) == Some(prefix) {
        "tmux"
    } else if screen && prefix == keys::Prefix::CtrlA {
        "GNU screen"
    } else {
        return None;
    };
    Some(format!(
        "{host}'s prefix is {prefix} too: pick another for taskman in Settings ({prefix} ,)"
    ))
}

/// How to leave the service's taskman running, said once as a terminal first attaches.
pub(super) fn detach_tip(prefix: keys::Prefix) -> String {
    format!(
        "Detach with {prefix} q, then d (or tmux's prefix, then d): taskman and its sessions keep \
         running"
    )
}

/// What else the prefix key is used for, under its field in Settings.
pub(super) fn prefix_hint(p: keys::Prefix) -> String {
    format!("{}. {p} a sends {p} itself to the session", p.conflict())
}

/// The General form's rows under a limit in dollars (`Unit::Dollars`), once one is set: the day
/// its month starts, and what's spent of it so far (`spend`).
const CAP_DAY: &str = "Resets on day";
const SPENT: &str = "Spent so far";

/// The General form's row under a limit in percent (`Unit::Percent`) while a cap in dollars is
/// set too: the cap isn't in use there, and nothing else would show it's set or take it away.
const CAP_KEPT: &str = "Monthly cap";
const REMOVE: &str = "remove";

/// What a limit row says when no limit is set, as "Keep awake at most" does.
const NO_LIMIT: &str = "no limit";

/// What happens at a limit, under its row: the rest is in the guide.
const AT_LIMIT: &str = "sessions stop at the limit";

/// The steps a limit's row offers, in percent of the week's limit; None for no limit.
const PERCENTS: [Option<u8>; 7] =
    [None, Some(50), Some(60), Some(70), Some(80), Some(90), Some(95)];

pub(super) fn percent_label(percent: Option<u8>) -> String {
    percent.map_or_else(|| NO_LIMIT.into(), |p| format!("{p}% of the week"))
}

/// The values a limit's row cycles through: the steps, and `current` when it's none of them (set
/// by hand in the config file).
fn percent_choices(current: Option<u8>) -> Vec<Option<u8>> {
    let mut v = PERCENTS.to_vec();
    if !v.contains(&current) {
        v.push(current);
        v.sort_unstable();
    }
    v
}

/// What's wrong with an amount typed in `field`, and what's taken instead: digits, with no
/// separator for thousands, as "2.800,00" and "2,800.00" mean other amounts in other countries.
fn not_amount(field: &str, why: spend::NotAmount, otherwise: &str) -> String {
    match why {
        spend::NotAmount::Form => format!(
            "{field} is an amount in dollars, like 2800 or 2800.50, with no separator for thousands; {otherwise}"
        ),
        spend::NotAmount::Large => {
            format!("{field} is at most {} dollars; {otherwise}", spend::MOST_DOLLARS)
        }
    }
}

/// An amount in dollars as the General form's rows show it: with the `$` one may be typed with,
/// and whole dollars without the cents.
pub(super) fn dollars_text(micros: u64) -> String {
    let text = spend::in_dollars(micros);
    format!("${}", text.strip_suffix(".00").unwrap_or(&text))
}

const AUTO_INSTALL: &str = "Install automatically";
const NOTIFY_ONLY: &str = "Only notify";

const VOICE: &str = "Voice on remote boxes";
const ON: &str = "On";
const OFF: &str = "Off";

/// The scrollback setting's presets, in rows.
const SCROLLBACK: [usize; 6] = [1_000, 2_000, 5_000, 10_000, 20_000, 50_000];

fn rows_label(rows: usize) -> String {
    let digits = rows.to_string();
    let mut s = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(d);
    }
    format!("{s} rows")
}

/// The values the scrollback field cycles through: the presets, and `current` when it's none of
/// them (set by hand in the config file).
fn rows_choices(current: usize) -> Vec<usize> {
    let mut v = SCROLLBACK.to_vec();
    if !v.contains(&current) {
        v.push(current);
        v.sort_unstable();
    }
    v
}

fn theme_label(t: theme::Setting) -> &'static str {
    match t {
        theme::Setting::Auto => "Follow the terminal",
        theme::Setting::Light => "Light",
        theme::Setting::Dark => "Dark",
    }
}

fn notify_label(n: notify::Setting) -> &'static str {
    match n {
        notify::Setting::Auto => "Desktop or terminal",
        notify::Setting::Terminal => "Terminal only (OSC 9)",
        notify::Setting::Off => "Off",
    }
}

impl App {
    /// Asks, once, whether the tmux or GNU screen taskman runs in has its prefix too; tmux off the
    /// UI thread. Sessions don't see `TMUX`, but taskman's own environment has it.
    pub fn check_prefix_tip(&self) {
        let (tmux, screen) =
            (std::env::var_os("TMUX").is_some(), std::env::var_os("STY").is_some());
        if self.prefs.prefix_tip_shown || !(tmux || screen) {
            return;
        }
        let (prefix, tx) = (self.config.prefix, self.tx.clone());
        std::thread::spawn(move || {
            let mut show = std::process::Command::new("tmux");
            show.args(["show", "-gv", "prefix"]);
            let tmux_prefix = tmux
                .then(|| crate::proc::run(&mut show, Duration::from_secs(2)).ok())
                .flatten()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
            if let Some(tip) = prefix_tip(prefix, tmux_prefix.as_deref(), screen) {
                let _ = tx.send(Msg::PrefixTip(tip));
            }
        });
    }

    fn settings_items(&self) -> Vec<SettingsItem> {
        let mut v = vec![SettingsItem::General];
        v.extend((0..self.projects.len()).map(SettingsItem::Project));
        v.push(SettingsItem::NewProject);
        v.extend((0..self.config.accounts.len()).map(SettingsItem::Account));
        v.push(SettingsItem::NewAccount);
        v.push(SettingsItem::Help);
        v
    }

    fn form_for(&self, item: SettingsItem) -> Box<Form> {
        match item {
            SettingsItem::General => self.general_form(),
            SettingsItem::Project(p) => self.project_settings_form(p),
            SettingsItem::NewProject => self.new_project_form(),
            SettingsItem::Account(i) => self.account_settings_form(i),
            SettingsItem::NewAccount => {
                self.new_account_form(first_account_provider(), String::new())
            }
            SettingsItem::Help => self.help_form(),
        }
    }

    /// Opens Settings on `item` (a project or account that is gone falls back to adding one);
    /// `editing` sends keys to its form.
    pub fn open_settings(&mut self, item: SettingsItem, editing: bool) {
        let item = match item {
            SettingsItem::Project(p) if p >= self.projects.len() => SettingsItem::NewProject,
            SettingsItem::Account(i) if i >= self.config.accounts.len() => SettingsItem::NewAccount,
            _ => item,
        };
        if item == SettingsItem::Help {
            self.ask_machine();
        }
        // Opened, Settings finds its limit rows anew (`Settings::limits`), whatever was open.
        if matches!(self.mode, Mode::Settings(_)) {
            self.mode = Mode::Normal;
        }
        self.settings_show(item, self.form_for(item), editing);
        if editing {
            self.project_form_opened();
        }
    }

    /// Shows `form` in Settings with `item` selected in the list.
    pub(super) fn settings_show(&mut self, item: SettingsItem, form: Box<Form>, editing: bool) {
        let items = self.settings_items();
        let cursor = items.iter().position(|x| *x == item).unwrap_or(0);
        // Shown again after a save or a delete: the list stays where it was scrolled, and the
        // limit rows as they were.
        let top = match &self.mode {
            Mode::Settings(s) => s.top,
            _ => 0,
        };
        let limits = self.settings_limits();
        self.mode =
            Mode::Settings(Box::new(Settings { items, cursor, form, editing, top, limits }));
    }

    /// The General form's limit rows: as Settings found them when it opened, while it's open
    /// (`Settings::limits`).
    fn settings_limits(&self) -> Vec<(Cli, Unit)> {
        match &self.mode {
            Mode::Settings(s) => s.limits.clone(),
            _ => self.limit_rows(),
        }
    }

    pub(super) fn settings_key(&mut self, key: KeyEvent) {
        let Mode::Settings(s) = &mut self.mode else { return };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if s.editing {
            match key.code {
                KeyCode::Esc => {
                    s.editing = false;
                    s.form.error = None;
                    s.form.checking = None;
                    folders::left(&mut s.form);
                }
                KeyCode::Char('d') if ctrl => self.delete_selected_setting(),
                _ => self.form_key(key),
            }
            return;
        }
        let step = |s: &Settings, d: isize| {
            (s.cursor.cast_signed() + d).rem_euclid(s.items.len().cast_signed()) as usize
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') => {
                let up = matches!(key.code, KeyCode::Up | KeyCode::Char('k'));
                let cursor = step(s, if up { -1 } else { 1 });
                let item = s.items[cursor];
                if item == SettingsItem::Help {
                    self.ask_machine();
                }
                let form = self.form_for(item);
                if let Mode::Settings(s) = &mut self.mode {
                    s.cursor = cursor;
                    s.form = form;
                }
            }
            KeyCode::Enter | KeyCode::Tab | KeyCode::Right | KeyCode::Char('e') => {
                s.editing = true;
                self.project_form_opened();
            }
            KeyCode::Char('d') if ctrl => self.delete_selected_setting(),
            _ => {}
        }
    }

    fn delete_selected_setting(&mut self) {
        let Mode::Settings(s) = &self.mode else { return };
        match s.items[s.cursor] {
            SettingsItem::Project(p) => self.mode = Mode::ConfirmDeleteProject(p),
            SettingsItem::Account(i) => {
                let users = self.account_users(i);
                if users.is_empty() {
                    self.mode = Mode::ConfirmDeleteAccount(i);
                } else if let Mode::Settings(s) = &mut self.mode {
                    s.form.error = Some(format!(
                        "Used by {}. Pick another account in their settings first.",
                        users.join(", ")
                    ));
                }
            }
            _ => {}
        }
    }

    /// Takes what the terminal said about its colours, at start or since (`end_input`).
    pub fn set_probe(&mut self, probe: theme::Probe) {
        self.probe = probe;
        self.apply_theme();
    }

    /// The focus came back: in tmux, perhaps a client attaching (`maybe_attached`).
    pub fn focus_gained(&mut self, now: Instant) {
        self.focused = Some(true);
        self.maybe_attached(now);
        // The service's tmux sends taskman's pane the focus only while a terminal is attached.
        self.say_how_to_detach();
    }

    /// The terminal's size changed: in tmux, perhaps a client attaching (`maybe_attached`).
    pub fn resized(&mut self, now: Instant) {
        self.maybe_attached(now);
    }

    /// In the service, as a focus or a key says a terminal is attached: says how to detach, once
    /// ever, as its keys stay in the quit dialog. The service's taskman starts with none attached,
    /// so a tip at start would go unseen, and a new size can come with none. The focus an attach
    /// brings comes with a new size, which crossterm reads only with the next input: so the tip
    /// may come with the first key.
    pub(super) fn say_how_to_detach(&mut self) {
        // An error stays until a key, and would hide the tip: it waits for that key.
        if self.toast.as_ref().is_some_and(|t| t.level == super::Level::Error) {
            return;
        }
        if self.in_service && !self.prefs.detach_tip_shown {
            self.prefs.detach_tip_shown = true;
            self.save();
            self.toast_for(detach_tip(keys::prefix()), Duration::from_secs(8));
        }
    }

    /// In tmux, a client attaching gives the pane the focus and, unless it's the same size, a new
    /// size; tmux answers the colour queries with its terminal's from about 50 ms later, so ask
    /// again until it does. Both, as crossterm reads the focus report that comes with a resize
    /// only with the next input, which the answer is.
    /// The welcome screen's Enter counts from then too: taskman may have drawn it long before.
    fn maybe_attached(&mut self, now: Instant) {
        if self.in_tmux {
            self.welcome.seen_from(now);
            self.asking_again = Some(theme::Again::new(now));
        }
    }

    /// Asks for the colours on the next pass if it's time (`maybe_attached`).
    pub(crate) fn ask_colours_again(&mut self, now: Instant) {
        if self.asking_again.as_mut().is_some_and(|a| a.take_due(now)) {
            self.ask_colours = true;
        }
    }

    /// Puts `ev`, read from the terminal, in `out` as input, unless it's part of a colour reply
    /// (`theme::Catch`). In tmux only, and there whenever one comes: tmux may answer late, and
    /// crossterm may read an answer only with later input, past any time a query could allow.
    pub fn take_input(&mut self, ev: Event, out: &mut Vec<Event>) {
        if !self.in_tmux {
            out.push(ev);
            return;
        }
        let Some(replies) = self.catch.push(ev, out) else { return };
        if replies.bg.is_some()
            && let Some(again) = &mut self.asking_again
        {
            again.answered();
        }
        self.replied.fg = replies.fg.or(self.replied.fg);
        self.replied.bg = replies.bg.or(self.replied.bg);
    }

    /// The end of what the terminal had to read: what `take_input` held is input after all, and
    /// the colours it took apply, both at once, so no session is told a new one with an old one.
    pub fn end_input(&mut self, out: &mut Vec<Event>) {
        self.catch.flush(out);
        let replied = std::mem::take(&mut self.replied);
        let probe = theme::Probe {
            fg: replied.fg.or(self.probe.fg),
            bg: replied.bg.or(self.probe.bg),
            ..self.probe
        };
        if probe != self.probe {
            self.set_probe(probe);
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// The theme from the setting and the terminal, drawn from the next frame on; running
    /// sessions are told its colours when they next ask.
    fn apply_theme(&mut self) {
        self.theme = theme::Theme::new(self.config.theme, &self.probe);
        for s in self.tickets.iter().filter_map(|tv| tv.session.as_ref()) {
            s.parser.lock().unwrap_or_else(|e| e.into_inner()).callbacks_mut().colours =
                self.theme.colours;
        }
    }

    fn general_form(&self) -> Box<Form> {
        let value = if self.config.auto_update { AUTO_INSTALL } else { NOTIFY_ONLY };
        let hint = "checks at start and every hour; an update applies when taskman restarts";
        let prefix = self.config.prefix;
        // What's spent in the cap's period so far, for the user to correct from `/usage`.
        let now = crate::util::now();
        let period = spend::Period::at(now, self.config.cap_day());
        let spent = period.map(|p| dollars_text(self.spend.spent(&p))).unwrap_or_default();
        let corrected = period.is_some_and(|p| self.spend.corrected(&p));
        let sandboxed = period.map_or(0, |p| self.sandboxed_spent(&p));
        let mut fields = vec![
            Field::choice(
                "Prefix key",
                keys::Prefix::ALL.iter().map(|p| p.name().to_string()).collect(),
                prefix.name(),
                prefix_hint(prefix),
            ),
            Field::choice("Updates", vec![AUTO_INSTALL.into(), NOTIFY_ONLY.into()], value, hint),
            Field::choice(
                "Sleep idle sessions after",
                after_choices(self.config.sleep_after).into_iter().map(after_label).collect(),
                after_label(self.config.sleep_after),
                "unselected this long, a session is stopped to free memory and resumes when selected; never one working or needing you",
            ),
            Field::choice(
                "Keep awake at most",
                cap_choices(self.config.max_awake).into_iter().map(cap_label).collect(),
                cap_label(self.config.max_awake),
                "past it, the idle sessions unselected longest sleep, whatever the time",
            ),
            Field::choice(
                "Scrollback",
                rows_choices(self.config.scrollback).into_iter().map(rows_label).collect(),
                rows_label(self.config.scrollback),
                "per session, from its next start",
            ),
            Field::choice(
                "Theme",
                theme::Setting::ALL.iter().map(|t| theme_label(*t).to_string()).collect(),
                theme_label(self.config.theme),
                self.probe.describe(),
            ),
            Field::choice(
                "Layout",
                Layout::ALL.iter().map(|l| l.label().to_string()).collect(),
                self.config.layout.label(),
                format!(
                    "tiles zoom from every project into one session; {} switches",
                    keys::chord("L")
                ),
            ),
            Field::choice(
                "Notify when you're away",
                notify::Setting::ALL.iter().map(|n| notify_label(*n).to_string()).collect(),
                notify_label(self.config.notify),
                "a session needing you, once per wait",
            ),
        ];
        // The limit on each CLI's usage, in what its login counts in (`limit_unit`): the same row
        // for every login, so nobody is asked which plan they're on.
        for (cli, unit) in self.settings_limits() {
            match unit {
                Unit::Percent => {
                    let limit = cli.limit(&self.config);
                    // With no reading there's nothing to stop by, so nothing is promised.
                    let used = match self.limits.week(cli, now) {
                        Some(used) => format!("now {}%; {AT_LIMIT}", limits::percent(used)),
                        None => limits::NO_READING.into(),
                    };
                    fields.push(Field::choice(
                        cli.limit_label(),
                        percent_choices(limit).into_iter().map(percent_label).collect(),
                        percent_label(limit),
                        used,
                    ));
                    // A cap in dollars isn't in use under a percent: said here, with the way to
                    // take it away, as no other row shows it.
                    if let Some(cap) = self.config.claude_cap().filter(|_| cli.reports_cost()) {
                        let keep = format!("keep {}", dollars_text(cap));
                        fields.push(Field::choice(
                            CAP_KEPT,
                            vec![keep.clone(), REMOVE.into()],
                            keep,
                            "not in use now",
                        ));
                    }
                }
                Unit::Dollars => {
                    let cap = self.config.claude_cap();
                    let text = cap.map(dollars_text).unwrap_or_default();
                    // One line: how to have none while there's none, what it does once set.
                    let then = if cap.is_some() { AT_LIMIT } else { "empty for no limit" };
                    fields.push(Field::text(cli.limit_label(), text, format!("$ a month; {then}")));
                    // What only a limit that's set needs.
                    if cap.is_some() {
                        fields.push(Field::text(
                            CAP_DAY,
                            self.config.cap_day().to_string(),
                            "of the month, at local midnight",
                        ));
                        let said = if corrected {
                            "corrected; empty it to undo"
                        } else {
                            "taskman's count; set it from /usage"
                        };
                        // Never in the count: a sandboxed session could say any amount.
                        let hint = match sandboxed {
                            0 => said.to_string(),
                            n => format!(
                                "{said}; sandboxed sessions said {} more, not counted",
                                dollars_text(n)
                            ),
                        };
                        fields.push(Field::text(SPENT, spent.clone(), hint));
                    }
                }
            }
        }
        // The unit tests draw it on every system, for one set of snapshots.
        if cfg!(any(target_os = "macos", test)) {
            fields.push(Field::choice(
                VOICE,
                vec![OFF.into(), ON.into()],
                if self.config.voice { ON } else { OFF },
                "experimental: allows `taskman voice`. While it's open, any program running as you on the box can listen, and so can its administrators",
            ));
        }
        let mut form = Form::new(FormKind::General, "General", fields);
        form.note = Some(self.updater.describe());
        form.spent = Some(spent);
        Box::new(form)
    }

    pub(super) fn submit_general(&mut self, form: &Form) -> Result<(), String> {
        // What can be wrong first, so nothing is changed when something is. A row the form
        // doesn't have is neither checked nor changed: a limit in the unit the login doesn't
        // count in, and the rows under a limit in dollars that isn't set. But for what isn't a
        // value at all, which goes from the file (`Config::drop_odd_limits`).
        let typed = |label| form.field(label).map(|_| form.value(label));
        let mut limits = Cli::ALL.into_iter().map(Cli::limit_label);
        let dollars = limits.find(|label| form.field(label).is_some_and(Field::is_text));
        let cap = match dollars.and_then(typed).as_deref() {
            None => None,
            Some("") => Some(None),
            Some(text) => match spend::dollars(text) {
                Ok(0) => return Err("The limit is above zero; empty for no limit".into()),
                Ok(cap) => Some(Some(cap)),
                Err(why) => return Err(not_amount("The limit", why, "empty for no limit")),
            },
        };
        // Under a percent row, the cap is only kept or removed.
        let cap = if typed(CAP_KEPT).as_deref() == Some(REMOVE) { Some(None) } else { cap };
        let day = match typed(CAP_DAY) {
            None => None,
            Some(text) => Some(
                (text.parse::<u8>().ok())
                    .filter(|day| (1..=31).contains(day))
                    .ok_or("The reset day is a day of the month, 1 to 31")?,
            ),
        };
        // The value the form opened with is taskman's own estimate, not a correction.
        let spent = match typed(SPENT).as_deref() {
            None => None,
            text if text == form.spent.as_deref() => None,
            Some("") => Some(None),
            Some(text) => Some(Some(spend::dollars(text).map_err(|why| {
                not_amount("Spent so far", why, "empty to go by taskman's own count")
            })?)),
        };
        let now = crate::util::now();
        let period = spend::Period::at(now, day.unwrap_or(self.config.cap_day()));
        if let (Some(Some(_)), None) = (spent, period) {
            return Err("The system didn't say today's date, so the correction can't be placed in a month; try again".into());
        }
        // A correction is of the period it was made in: another reset day is another period.
        let moved = day.is_some_and(|day| day != self.config.cap_day());
        let mut dropped = moved && self.spend.uncorrect();
        let mut corrected = dropped;
        // What the config file had that isn't a limit was read as not set, and shown so: now
        // the file says what the form shows. Before the rows are taken, which set their own.
        self.config.drop_odd_limits();
        if let Some(cap) = cap {
            self.config.set_claude_cap(cap);
        }
        if let Some(day) = day {
            self.config.set_cap_day(day);
        }
        for cli in Cli::ALL {
            let row = form.field(cli.limit_label()).filter(|row| !row.is_text());
            let limits = percent_choices(cli.limit(&self.config));
            if let Some(row) = row
                && let Some(limit) = limits.into_iter().find(|l| percent_label(*l) == row.value)
            {
                cli.set_limit(&mut self.config, limit);
            }
        }
        match (spent, period) {
            (Some(Some(to)), Some(period)) => {
                self.spend.correct(&period, to, now);
                (corrected, dropped) = (true, false);
            }
            (Some(None), _) => corrected |= self.spend.uncorrect(),
            _ => {}
        }
        let unsaved = if corrected {
            self.spend_unsaved = true;
            self.try_save_spend().err()
        } else {
            None
        };
        self.config.auto_update = form.value("Updates") == AUTO_INSTALL;
        if form.field(VOICE).is_some() {
            self.config.voice = form.value(VOICE) == ON;
        }
        let pick = |label| form.value(label);
        let after = after_choices(self.config.sleep_after);
        if let Some(a) =
            after.into_iter().find(|a| after_label(*a) == pick("Sleep idle sessions after"))
        {
            self.config.sleep_after = a;
        }
        let caps = cap_choices(self.config.max_awake);
        if let Some(c) = caps.into_iter().find(|c| cap_label(*c) == pick("Keep awake at most")) {
            self.config.max_awake = c;
        }
        let rows = rows_choices(self.config.scrollback);
        if let Some(r) = rows.into_iter().find(|r| rows_label(*r) == pick("Scrollback")) {
            self.config.scrollback = r;
        }
        if let Some(t) = theme::Setting::ALL.into_iter().find(|t| theme_label(*t) == pick("Theme"))
        {
            self.config.theme = t;
            self.apply_theme();
        }
        if let Some(l) = Layout::ALL.into_iter().find(|l| l.label() == pick("Layout")) {
            self.set_layout(l);
        }
        if let Some(n) = notify::Setting::ALL
            .into_iter()
            .find(|n| notify_label(*n) == pick("Notify when you're away"))
        {
            self.config.notify = n;
        }
        let prefix = keys::Prefix::parse(&form.value("Prefix key")).unwrap_or_default();
        let changed = prefix != self.config.prefix;
        self.config.prefix = prefix;
        keys::set_prefix(prefix);
        self.save_config();
        let spend_json = store::tilde(&store::state_dir().join("spend.json"));
        match unsaved {
            // Never "Saved" over a correction that isn't.
            Some(_) if self.spend.unreadable().is_some() => self.warn(format!(
                "Saved; the correction is kept only until taskman quits: {spend_json} couldn't be read, and isn't written over"
            )),
            Some(why) => {
                self.spend_failing = true;
                self.error(format!(
                    "{why}; the correction is kept until taskman quits, and taskman tries again each minute"
                ));
            }
            None if dropped => {
                self.toast("Saved · the correction to what's spent was for the old reset day, and is dropped");
            }
            None if changed => self.toast(format!("Saved · commands now start with {prefix}")),
            None => self.toast("Saved"),
        }
        // A limit set, changed or removed holds from this save, not from the next status poll:
        // until then a session would start past one just set, and one just removed would still
        // be said to hold what it doesn't.
        self.limit_tick(now);
        self.settings_show(SettingsItem::General, self.general_form(), false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_choices_read_as_rows() {
        assert_eq!(rows_label(1_000), "1,000 rows");
        assert_eq!(rows_label(50_000), "50,000 rows");
        assert_eq!(rows_label(1_234_567), "1,234,567 rows");
        assert_eq!(rows_label(500), "500 rows");
        assert_eq!(rows_label(0), "0 rows");
        // a number set by hand in the config file is offered in its place among the presets
        assert_eq!(rows_choices(10_000), SCROLLBACK);
        assert_eq!(rows_choices(3_000), [1_000, 2_000, 3_000, 5_000, 10_000, 20_000, 50_000]);
    }

    #[test]
    fn tips_a_prefix_shared_with_tmux_or_screen() {
        use crate::keys::Prefix::{CtrlA, CtrlB, CtrlBracket};
        let tip = prefix_tip(CtrlA, Some("C-a"), false).unwrap();
        assert_eq!(
            tip,
            "tmux's prefix is ctrl+a too: pick another for taskman in Settings (ctrl+a ,)"
        );
        assert!(
            prefix_tip(CtrlB, Some("C-b"), false).unwrap().starts_with("tmux's prefix is ctrl+b")
        );
        // tmux's default prefix, or one taskman doesn't offer, is no clash.
        assert_eq!(prefix_tip(CtrlA, Some("C-b"), false), None);
        assert_eq!(prefix_tip(CtrlA, Some("M-x"), false), None);
        assert_eq!(prefix_tip(CtrlA, None, false), None);
        // GNU screen's escape is ctrl+a unless changed, which taskman can't ask.
        assert!(
            prefix_tip(CtrlA, None, true).unwrap().starts_with("GNU screen's prefix is ctrl+a")
        );
        assert!(prefix_tip(CtrlA, Some("C-b"), true).unwrap().starts_with("GNU screen's"));
        assert_eq!(prefix_tip(CtrlBracket, None, true), None);
    }
}
