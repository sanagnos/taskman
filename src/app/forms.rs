//! Forms: their fields (`Field`, reached by label), keys and paste in the active form, and
//! submitting it, with a background check first where one is needed (a connection test, say). The
//! forms themselves are in `add_form.rs`, `settings.rs`, `projects.rs` and `accounts.rs`.

use super::accounts::{account_defaults, account_rows, form_provider};
use super::add_form;
use super::folders::{self, Folders};
use super::line_edit::{self, Edit};
use super::projects::Choices;
use super::settings::prefix_hint;
use super::sync::Msg;
use super::{App, Mode};
use crate::keys;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::cell::Cell;
use std::collections::HashMap;
use std::time::SystemTime;

/// A form field: free text, with a cursor, or a choice cycled with ←/→ when `choices` is
/// non-empty.
pub struct Field {
    pub label: &'static str,
    pub value: String,
    /// Where the cursor is in `value`, as `line_edit` places it, with a hash of the value it was
    /// placed in: any other change to the value (a pick from a list, a value filled in for you)
    /// puts the cursor at the end, without each of them having to. A hash rather than a copy, so a
    /// token cleared from its field isn't kept here. None is the end too.
    pub(crate) caret: Option<(usize, u64)>,
    /// The first grapheme drawn of a single-line value too wide for the form, or the first line
    /// of a prose one: kept from frame to frame, so the value scrolls only when the cursor would
    /// leave what's shown.
    pub view: Cell<usize>,
    pub hint: String,
    pub choices: Vec<String>,
    /// What each choice stands for, when that isn't its text: an account's id.
    pub ids: Vec<String>,
    /// A value too wide for the form is cut in the middle rather than at the end.
    pub cut_middle: bool,
    /// Sentences rather than a name: wraps within the value column instead of being cut.
    pub prose: bool,
    /// Values for a text field listed under it while it's focused, to pick with ↑/↓ and Enter:
    /// Branch's formats.
    pub presets: Vec<String>,
    /// A heading drawn above the field, starting a group.
    pub section: Option<&'static str>,
    /// Not shown or focused, but keeps its value: a project's tracker fields while it has none.
    pub hidden: bool,
    /// Lines listed under the hint, each cut to fit: the Add form's open issues.
    pub list: List,
    /// A secret being typed (a token for the keychain or a file): drawn as dots, never as itself.
    pub masked: bool,
    /// Lines under the hint that link somewhere: the text before the link, and the link's text
    /// and URL.
    pub links: Vec<(String, String, String)>,
    /// A link the field is: drawn as a button, which Enter opens and `c` copies.
    pub url: Option<String>,
}

/// Lines listed under a field's hint: the Add form's open issues, which ↑/↓ move a highlight
/// through while the field is focused.
#[derive(Clone, Debug, Default)]
pub struct List {
    pub lines: Vec<String>,
    /// How many issues the lines list, in a window from `top`, to pick with ↑/↓; 0 when the lines
    /// are a note instead.
    pub picks: usize,
    /// The highlighted issue, once ↑/↓ was pressed; changing a value drops it.
    pub at: Option<usize>,
    /// The first issue in the window.
    pub top: usize,
    /// How many of the lines it lists only while its field is focused, focused now or not: forms
    /// keep room for the most any field lists, so they don't grow as the focus moves.
    pub focused_lines: usize,
    /// Tab, and Enter too, puts something of the list's in the field, instead of moving on and
    /// saving: a folder under Path (`folders::fills`).
    pub tab_fills: bool,
    pub enter_fills: bool,
}

impl List {
    /// Lists `n` entries, each drawn by `row`: a window of `shown` of them around the highlight,
    /// and a line saying how many more there are when they don't all fit.
    pub(super) fn window(&mut self, n: usize, shown: usize, row: impl Fn(usize) -> String) {
        self.picks = n;
        self.at = self.at.filter(|&a| a < n);
        self.scroll(shown);
        let end = (self.top + shown).min(n);
        self.lines = (self.top..end).map(row).collect();
        let more: Vec<String> = [("↑", self.top), ("↓", n - end)]
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(arrow, n)| format!("{arrow} {n} more"))
            .collect();
        if !more.is_empty() {
            self.lines.push(format!("{}; type to narrow", more.join(" · ")));
        }
    }

    /// The line highlighted.
    pub fn highlighted(&self) -> Option<usize> {
        self.at.and_then(|a| a.checked_sub(self.top))
    }

    /// Moves the highlight as a search box's dropdown does: ↓ from what's typed goes into the
    /// list, ↑ from its first entry back to what's typed. False when the key goes past it instead
    /// (↑ with nothing highlighted, ↓ on the last entry), and focus leaves the field; the highlight
    /// is dropped then, so leaving picks nothing.
    fn step(&mut self, down: bool) -> bool {
        let last = self.picks.saturating_sub(1);
        self.at = match (self.at, down) {
            (None, true) => Some(0),
            (Some(a), true) if a < last => Some(a + 1),
            (Some(a), false) if a > 0 => Some(a - 1),
            (Some(0), false) => None,
            (None, false) | (Some(_), _) => {
                self.at = None;
                return false;
            }
        };
        true
    }

    /// Scrolls the window of `shown` issues to keep the highlight in it.
    fn scroll(&mut self, shown: usize) {
        if let Some(a) = self.at {
            self.top = self.top.min(a).max((a + 1).saturating_sub(shown));
        }
        self.top = self.top.min(self.picks.saturating_sub(shown));
    }
}

impl Field {
    pub(crate) fn text(
        label: &'static str,
        value: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            label,
            value: value.into(),
            caret: None,
            view: Cell::new(0),
            hint: hint.into(),
            choices: Vec::new(),
            ids: Vec::new(),
            cut_middle: false,
            prose: false,
            presets: Vec::new(),
            section: None,
            hidden: false,
            list: List::default(),
            masked: false,
            links: Vec::new(),
            url: None,
        }
    }

    pub(crate) fn choice(
        label: &'static str,
        choices: Vec<String>,
        value: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self { choices, ..Self::text(label, value, hint) }
    }

    pub(super) fn presets(label: &'static str, presets: &[&str], value: impl Into<String>) -> Self {
        let mut field = Self {
            presets: presets.iter().map(|p| p.to_string()).collect(),
            ..Self::text(label, value, "")
        };
        field.list_presets(false);
        field
    }

    pub(super) fn under(self, section: &'static str) -> Self {
        Self { section: Some(section), ..self }
    }

    /// Whether typing edits the value.
    pub fn is_text(&self) -> bool {
        self.choices.is_empty()
    }

    /// The cursor: a byte offset in `value`, on a grapheme boundary.
    pub fn cursor(&self) -> usize {
        match &self.caret {
            Some((at, of)) if *of == hash(&self.value) => *at,
            _ => self.value.len(),
        }
    }

    pub(super) fn edit(&mut self, edit: Edit) {
        let (at, words) = (self.cursor(), !self.masked);
        let at = line_edit::apply(&mut self.value, at, edit, words);
        self.place(at);
    }

    fn insert(&mut self, text: &str) {
        let at = self.cursor();
        let at = line_edit::insert(&mut self.value, at, text);
        self.place(at);
    }

    fn place(&mut self, at: usize) {
        self.caret = (at < self.value.len()).then(|| (at, hash(&self.value)));
    }

    /// Lists the presets under the field while it's `focused`, keeping the highlight.
    fn list_presets(&mut self, focused: bool) {
        let at = self.list.at.filter(|_| focused);
        let n = self.presets.len();
        self.list = match focused {
            true => List {
                lines: self.presets.clone(),
                picks: n,
                at,
                focused_lines: n,
                ..List::default()
            },
            false => List { focused_lines: n, ..List::default() },
        };
    }

    fn highlighted_preset(&self) -> Option<String> {
        self.presets.get(self.list.at?).cloned()
    }

    fn cycle(&mut self, step: isize) {
        if self.choices.is_empty() {
            return;
        }
        let n = self.choices.len().cast_signed();
        // An edited value isn't among the presets: → goes to the first, ← to the last.
        let i = match self.choices.iter().position(|c| *c == self.value) {
            Some(i) => i.cast_signed(),
            None if step > 0 => -1,
            None => n,
        };
        self.value = self.choices[((i + step).rem_euclid(n)) as usize].clone();
    }

    /// The id behind the chosen value, if it has one.
    pub(super) fn chosen_id(&self) -> Option<&str> {
        let i = self.choices.iter().position(|c| *c == self.value)?;
        self.ids.get(i).map(String::as_str)
    }
}

fn hash(value: &str) -> u64 {
    use std::hash::BuildHasher as _;
    std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one(value)
}

pub enum FormKind {
    Ticket,
    Project,
    /// Settings of the project at this index.
    ProjectSettings(usize),
    /// Adding an account on its own; a project form adds one inline.
    Account,
    /// Editing the account at this index.
    AccountSettings(usize),
    /// Renaming the agent at this ticket index.
    RenameAgent(usize),
    /// Setting the title of the ticket with this project and key.
    TicketTitle(std::path::PathBuf, String),
    /// Forking the session with this project and key into a new agent.
    Fork(std::path::PathBuf, String),
    /// Settings that aren't about a project or an account.
    General,
    /// Links to the guide and the issue forms.
    Help,
}

pub struct Form {
    pub kind: FormKind,
    pub title: &'static str,
    pub fields: Vec<Field>,
    pub focus: usize,
    pub error: Option<String>,
    pub note: Option<String>,
    /// Set after a failed connection test: Enter again saves the account anyway.
    pub(super) save_anyway: bool,
    /// The id of a check running in the background on Enter (a connection test, say); its result
    /// submits the form again. Editing a value drops it.
    pub checking: Option<u64>,
    /// What that check found, kept until a value changes: "Enter again to save anyway" uses it
    /// rather than checking again.
    pub(super) checked: Option<Check>,
    /// The source of a token this form put in the keychain or a file and cleared from its Token
    /// field, so the form can save without it being pasted again.
    pub(super) stored: Option<String>,
    /// A project form's list of what its account can see, to pick the ticket prefix from.
    pub(super) choices: Option<Box<Choices>>,
    /// A new project's form: the folders listed under Path, while it's focused.
    pub(super) folders: Option<Box<Folders>>,
    /// The ticket prefix a project form filled in itself, which it may change again until the user
    /// types another.
    pub(super) suggested: Option<String>,
    /// A project's settings: the host its gh account is one of gh's logins on
    /// (`gh_auth::host_from`), read once a form, as it can run git: with the form when that needs
    /// no more git (a Ready project's remote is read anyway; a folder that isn't a repository has
    /// none), else when the row is first focused.
    pub(super) gh_host: Option<String>,
    /// What the General form's "Spent so far" showed when it opened, taskman's own estimate: only
    /// another value is a correction to it.
    pub(super) spent: Option<String>,
    /// The Add form, while Chat is on an old chat: its session id, and the CLI chosen before it,
    /// which comes back when Chat leaves it (`App::update_chat_row`).
    pub(super) resuming: Option<(String, String)>,
    /// The Add form: when each old chat looked up so far was last written, by its session id; None
    /// for one whose transcript is gone. Kept while the form is open, as looking on every key
    /// would hold them up (`Cli::transcripts`).
    pub(super) chats_seen: HashMap<String, Option<SystemTime>>,
    /// How far a form taller than its pane is scrolled: kept from frame to frame, as `Field::view`
    /// is, so the form moves only when the focused field would leave the view.
    pub view: Cell<super::Scroll>,
}

impl Form {
    pub(crate) fn new(kind: FormKind, title: &'static str, fields: Vec<Field>) -> Self {
        Self {
            kind,
            title,
            fields,
            focus: 0,
            error: None,
            note: None,
            save_anyway: false,
            checking: None,
            checked: None,
            stored: None,
            choices: None,
            folders: None,
            suggested: None,
            gh_host: None,
            spent: None,
            resuming: None,
            chats_seen: HashMap::new(),
            view: Cell::default(),
        }
    }

    /// The values changed: a check of the old ones no longer applies.
    fn edited(&mut self) {
        self.checking = None;
        self.checked = None;
        // The list is narrowed again: a highlight could be on an issue it no longer has.
        for f in &mut self.fields {
            (f.list.at, f.list.top) = (None, 0);
        }
    }

    pub(super) fn value(&self, label: &str) -> String {
        self.field(label).map(|f| f.value.trim().to_string()).unwrap_or_default()
    }

    pub(super) fn set(&mut self, label: &str, value: impl Into<String>) {
        if let Some(f) = self.field_mut(label) {
            f.value = value.into();
        }
    }

    /// Fields are reached by label, never by place: forms change shape (the Add form's rows
    /// follow its Type), and a place would silently name another field.
    pub(super) fn field(&self, label: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.label == label)
    }

    pub(super) fn field_mut(&mut self, label: &str) -> Option<&mut Field> {
        self.fields.iter_mut().find(|f| f.label == label)
    }

    /// Focuses the field labelled `label`, if the form has it.
    pub(super) fn focus_on(&mut self, label: &str) {
        if let Some(i) = self.fields.iter().position(|f| f.label == label) {
            self.focus = i;
        }
    }

    /// The next shown field after the focused one, `step` ±1, wrapping.
    pub(super) fn next_focus(&self, step: isize) -> usize {
        let n = self.fields.len().cast_signed();
        let mut i = self.focus.cast_signed();
        for _ in 0..n {
            i = (i + step).rem_euclid(n);
            if !self.fields[i.cast_unsigned()].hidden {
                break;
            }
        }
        i.cast_unsigned()
    }
}

/// What a form's background check found.
#[derive(Clone)]
pub(super) enum Check {
    /// Whether the project's Jira project exists; Err when that couldn't be told (offline, say).
    Project(Result<bool, String>),
    /// Who an account's token belongs to, and for Linear its workspace; or why that failed.
    Account(Result<(String, String), String>),
    /// A new account's check for a project form, with a Jira prefix typed by hand: who the token
    /// belongs to, and whether that project exists.
    Signed(Result<(String, String), String>, Result<bool, String>),
    /// A token was put in the keychain or a file, and not tested (a Jira account with no site); or
    /// why it couldn't be, which no "save anyway" gets past.
    Stored(Result<(), String>),
}

pub(super) fn paste_into(form: &mut Form, text: &str) {
    let field = &mut form.fields[form.focus];
    if field.is_text() {
        field.insert(text.trim());
        form.edited();
    }
}

impl App {
    /// Pastes into the active form, other than the Add form (`paste_into_add_form`). In a project
    /// form what's pasted is looked at as what's typed is, so its lists follow it.
    pub(super) fn paste_into_form(&mut self, text: &str) {
        let form = match &mut self.mode {
            Mode::Form(f) => f,
            Mode::Settings(s) => &mut s.form,
            _ => return,
        };
        paste_into(form, text);
        if matches!(form.kind, FormKind::Project | FormKind::ProjectSettings(_)) {
            let (label, at) = (form.fields[form.focus].label, form.focus);
            let mut f = std::mem::replace(form, Box::new(Form::new(FormKind::Ticket, "", vec![])));
            self.project_form_changed(&mut f, label, at);
            self.put_form(f);
        }
    }

    pub(super) fn form_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let form = match &mut self.mode {
            Mode::Form(f) => f,
            Mode::Settings(s) => &mut s.form,
            _ => return,
        };
        let before = form.focus;
        let is_text = form.fields[form.focus].is_text();
        let ticket_form = matches!(form.kind, FormKind::Ticket);
        let url = form.fields[form.focus].url.clone();
        let preset = form.fields[form.focus].highlighted_preset();
        let folder = folders::fills(form, key.code);
        let values: Vec<String> = form.fields.iter().map(|f| f.value.clone()).collect();
        let name = form.field("Name").map(|f| f.value.clone());
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                return;
            }
            // Enter again while the check runs would start a second one.
            KeyCode::Enter if form.checking.is_some() => return,
            KeyCode::Enter | KeyCode::Char('c') if !ctrl && url.is_some() => {
                self.open_link(url.unwrap_or_default(), key.code != KeyCode::Enter);
                return;
            }
            // A preset picked goes into the field, to save or to edit.
            KeyCode::Enter if preset.is_some() => {
                form.fields[form.focus].value = preset.unwrap_or_default();
            }
            // A folder listed under Path goes into it, and the next Enter adds what it shows.
            KeyCode::Enter | KeyCode::Tab if folder.is_some() => {
                form.fields[form.focus].value = folder.unwrap_or_default();
                form.error = None;
            }
            // ↑/↓ pick from the focused field's list, if it has one, and past its ends move between
            // fields, as they do otherwise, but never round from the last to the first. Tab
            // always moves, but for a folder it fills in (above).
            KeyCode::Down | KeyCode::Up if form.fields[form.focus].list.picks > 0 => {
                let down = key.code == KeyCode::Down;
                let step = if down { 1 } else { -1 };
                let next = form.next_focus(step);
                // Past the list's ends to the field beside it, unless that would wrap round the
                // form: ↓ at the bottom of the last field's list stays on its last entry.
                let wraps = if down { next <= form.focus } else { next >= form.focus };
                let list = &mut form.fields[form.focus].list;
                let at = list.at;
                if !list.step(down) {
                    if wraps {
                        list.at = at;
                    } else {
                        form.focus = next;
                    }
                }
            }
            KeyCode::Tab | KeyCode::Down => form.focus = form.next_focus(1),
            KeyCode::BackTab | KeyCode::Up => form.focus = form.next_focus(-1),
            KeyCode::Left if !is_text => form.fields[form.focus].cycle(-1),
            KeyCode::Right | KeyCode::Char(' ') if !is_text => form.fields[form.focus].cycle(1),
            // What's typed on the Add form's choices (it opens on Type) is the ticket or the name.
            KeyCode::Char(c) if !ctrl && !is_text && ticket_form => {
                add_form::focus_text(form);
                form.fields[form.focus].edit(Edit::Insert(c));
            }
            KeyCode::Enter => {
                self.submit_form();
                return;
            }
            _ if is_text => {
                if let Some(edit) = Edit::from_key(&key) {
                    form.fields[form.focus].edit(edit);
                }
            }
            _ => {}
        }
        // Leaving a field with a preset highlighted takes it, as leaving a list of choices does.
        if form.focus != before
            && let Some(p) = form.fields[before].highlighted_preset()
        {
            form.fields[before].value = p;
        }
        let focus = form.focus;
        for (i, f) in form.fields.iter_mut().enumerate().filter(|(_, f)| !f.presets.is_empty()) {
            f.list_presets(i == focus);
        }
        form.save_anyway = false;
        if form.fields.iter().map(|f| &f.value).ne(values.iter()) {
            form.edited();
        }
        // Changing provider resets defaults.
        let label = form.fields[before].label;
        if label == "Prefix key"
            && let Some(f) = form.fields.iter_mut().find(|f| f.label == label)
        {
            f.hint = prefix_hint(keys::Prefix::parse(&f.value).unwrap_or_default());
        }
        if matches!(label, "Provider" | "Site" | "Keep in") {
            match form.kind {
                FormKind::Account => {
                    let (provider, site) = (form_provider(form), form.value("Site"));
                    account_defaults(form, provider, &site, &self.config, self.keychain.as_ref());
                }
                FormKind::AccountSettings(i) => {
                    let account = self.config.accounts.get(i);
                    let (provider, site) = (form_provider(form), form.value("Site"));
                    account_rows(form, provider, &site, account, self.keychain.as_ref());
                }
                _ => {}
            }
        }
        let project_form = matches!(form.kind, FormKind::Project | FormKind::ProjectSettings(_));
        let typed = form.field("Name").map(|f| &f.value) != name.as_ref();
        if ticket_form
            && matches!(
                label,
                "Project"
                    | "Type"
                    | "CLI"
                    | "Sandbox"
                    | "Ticket"
                    | "Name"
                    | "Chat"
                    | "Worktree"
                    | "Base"
            )
        {
            let mut f = std::mem::replace(form, Box::new(Form::new(FormKind::Ticket, "", vec![])));
            if label == "Project"
                && let Some(p) = self.projects.iter().position(|p| p.name == f.value("Project"))
            {
                self.list_open_issues(p);
            }
            if typed {
                self.name_typed(&mut f);
            }
            self.update_ticket_hint(&mut f);
            // A new project takes its defaults; tabbing past Project keeps what was chosen.
            let moved = f.value("Project") != values[before];
            self.update_worktree_field(&mut f, label == "Project" && moved);
            self.put_form(f);
        } else if project_form {
            let mut f = std::mem::replace(form, Box::new(Form::new(FormKind::Ticket, "", vec![])));
            self.project_form_changed(&mut f, label, before);
            self.put_form(f);
        }
    }

    /// Puts a form back where the active one lives: the popup form or the Settings pane.
    fn put_form(&mut self, f: Box<Form>) {
        match &mut self.mode {
            Mode::Form(x) => *x = f,
            Mode::Settings(s) => s.form = f,
            _ => self.mode = Mode::Form(f),
        }
    }

    /// Submits the active form. On success the submit sets what shows next; on failure the
    /// form comes back with its error.
    pub(super) fn submit_form(&mut self) {
        let blank = || Box::new(Form::new(FormKind::Ticket, "", vec![]));
        let mut form = match &mut self.mode {
            Mode::Form(f) => std::mem::replace(f, blank()),
            Mode::Settings(s) => std::mem::replace(&mut s.form, blank()),
            _ => return,
        };
        let result = match &form.kind {
            FormKind::Ticket => self.submit_ticket(&form),
            FormKind::Project => self.submit_project(&mut form, None),
            FormKind::ProjectSettings(p) => {
                let p = *p;
                self.submit_project(&mut form, Some(p))
            }
            FormKind::Account => self.submit_account(&mut form, None),
            FormKind::AccountSettings(i) => {
                let i = *i;
                self.submit_account(&mut form, Some(i))
            }
            FormKind::RenameAgent(i) => {
                let i = *i;
                self.rename_agent(i, &form.value("Name"))
            }
            FormKind::TicketTitle(repo, key) => {
                let (repo, key) = (repo.clone(), key.clone());
                // A folded card doesn't show the title, so this says what happened.
                self.set_label(&repo, &key, form.value("Title").trim()).map(|label| {
                    self.mode = Mode::Normal;
                    let done = if label.is_some() { "set" } else { "cleared" };
                    self.toast(format!("{key}'s title {done}"));
                })
            }
            FormKind::Fork(repo, key) => {
                let (repo, key) = (repo.clone(), key.clone());
                self.submit_fork(&form, &repo, &key)
            }
            FormKind::General => self.submit_general(&form),
            // Enter on a link opens it (`form_key`).
            FormKind::Help => Ok(()),
        };
        match result {
            Err(e) => {
                form.error = Some(e);
                self.put_form(form);
            }
            Ok(()) if form.checking.is_some() => self.put_form(form),
            Ok(()) => {}
        }
    }

    /// Runs `check` in the background for `form`, which shows it's checking; the result submits
    /// the form again with `checked` set, if it's still open and unchanged.
    pub(super) fn start_check(
        &mut self,
        form: &mut Form,
        check: impl FnOnce(&super::sync::Sender) -> Check + Send + 'static,
    ) {
        self.checks += 1;
        let (id, tx) = (self.checks, self.tx.clone());
        form.checking = Some(id);
        form.checked = None;
        form.error = None;
        self.reporter().spawn(
            "testing the connection".into(),
            move || Msg::Checked(id, Ok(check(&tx))),
            move |e| Msg::Checked(id, Err(e)),
        );
    }
}
