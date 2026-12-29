//! Keys and paste: every key goes to the selected session except after the prefix, in a dialog,
//! form or list (`Mode`), or while text is selected. The prefix commands, the links list
//! (`prefix l`) and opening the session's history (`prefix v`).

use super::ask::{DECLINE_ALL, Line};
use super::sync::Msg;
use super::ticket::merged_head;
use super::tickets::{Closed, left_open};
use super::{App, Away, FormKind, HelpView, LinkList, Mode, SettingsItem};
use crate::selection;
use crate::service::detach;
use crate::session::Session;
use crate::store::{self, UiPrefs};
use crate::ui;
use crate::{close, keys, links, local, untrusted, util};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use std::path::Path;

/// Said when what was typed or pasted is dropped, as more than `session::QUEUE` would then wait
/// for the session's CLI to read it.
pub(super) const NOT_SENT: &str =
    "Not sent: that would leave over 4 MB waiting for the session to read";

/// Writes a file only its owner can read: a session's history can hold anything it printed.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(text.as_bytes())
}

/// Where `prefix prefix` goes from ticket `sel`, through tickets `all` in sidebar order starting
/// after it and wrapping: the first that needs the user, else the first that wants a look
/// (`TicketView::needs_attention`). `sel` itself comes last, and only if it wants a look.
fn next_attention_in(
    all: &[usize],
    sel: usize,
    needs: impl Fn(usize) -> bool,
    attention: impl Fn(usize) -> bool,
) -> Option<usize> {
    let n = all.len();
    let here = all.iter().position(|&i| i == sel).unwrap_or(0);
    let order: Vec<usize> = (1..=n).map(|d| all[(here + d) % n]).collect();
    let pick = order
        .iter()
        .find(|&&i| needs(i))
        .or_else(|| order.iter().find(|&&i| attention(i)))
        .copied();
    pick.filter(|&i| i != sel || attention(i))
}

impl App {
    /// `j` or `g` on a ticket: toggles the tracker or PR panel. Where it's on but can't show for
    /// this ticket, the press leaves it on, as turning it off would hide nothing here, and says
    /// why instead.
    fn toggle_panel(&mut self, tracker: bool) {
        let (on, shows) = if tracker {
            (self.prefs.show_jira, self.panels().0)
        } else {
            (self.prefs.show_gh, self.panels().1)
        };
        if !on || shows || self.selected().is_none() {
            self.toggle(|p| if tracker { &mut p.show_jira } else { &mut p.show_gh });
        }
        self.explain_panel(tracker);
    }

    /// After `j` or `g`: says why a panel turned on doesn't show for the selected ticket.
    fn explain_panel(&mut self, tracker: bool) {
        let Some(tv) = self.selected().filter(|tv| tv.t.agent.is_none()) else { return };
        let on = if tracker { self.prefs.show_jira } else { self.prefs.show_gh };
        if !on || if tracker { self.panels().0 } else { self.panels().1 } {
            return;
        }
        let msg = if tracker {
            format!(
                "This project has no tracker; connect one in its settings ({} ,)",
                keys::prefix()
            )
        } else if !self.github.contains_key(&tv.t.repo) {
            "The PR panel shows once gh is checked, in a moment".to_string()
        } else {
            format!("No PR panel: {}", self.no_pr_panel(&tv.t.repo))
        };
        self.warn(msg);
    }

    /// Says why the sidebar (or the panels) just turned on doesn't show: the screen is too narrow
    /// for it beside the session.
    fn explain_narrow(&mut self, panels: bool) {
        let f = self.areas.footer;
        let squeezed = |a: &ui::Areas| if panels { a.panels_hidden } else { a.sidebar_folded };
        let at = |w: u16| self.layout_at(Rect::new(0, 0, w, f.bottom()));
        if (!panels && self.prefs.sidebar_collapsed) || !squeezed(&at(f.width)) {
            return;
        }
        let what = if panels { "The panels show" } else { "The sidebar unfolds" };
        if let Some(w) = (f.width..=1000).find(|&w| !squeezed(&at(w))) {
            self.warn(format!(
                "{what} beside the session from {w} columns wide; this window is {}",
                f.width
            ));
        }
    }

    fn next_attention(&mut self) {
        let all = self.ordered(false);
        // As the footer counts them: a session handed off or back waits for Enter alone.
        let attention = |i: usize| self.tickets[i].needs_attention();
        // One stuck without its worktree can stay so for hours: from it, on to the others in turn,
        // finished ones included, rather than round those that are stuck.
        let stuck = |i: usize| self.tickets.get(i).is_some_and(|tv| tv.stuck().is_some());
        let from_stuck = stuck(self.sel);
        let needs = |i: usize| self.tickets[i].asks_you() && !(from_stuck && stuck(i));
        match next_attention_in(&all, self.sel, needs, attention) {
            Some(i) => {
                self.select(i);
                self.to_live(i);
            }
            None => self.toast("Nothing needs you or finished since you looked"),
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Release {
            self.answered = None;
        }
        if self.tiled() {
            self.follow_cursor();
        }
        if self.selection_key(&key) {
            return;
        }
        if key.kind == KeyEventKind::Release {
            return;
        }
        let meant = self.welcome_typed(key.code == KeyCode::Enter);
        self.dismiss_error();
        // After the error goes, which would have hidden the tip.
        self.say_how_to_detach();
        // A key ends a drag under way; Esc is all it does.
        if self.cancel_drag(key.code == KeyCode::Esc) {
            return;
        }
        // `d` deletes an account's keychain item with it, when it has one of its own.
        let delete_item = matches!(self.mode, Mode::ConfirmDeleteAccount(i)
            if key.code == KeyCode::Char('d') && self.own_keychain_item(i).is_some());
        match &mut self.mode {
            Mode::Normal => {}
            Mode::Help(h) => {
                // Keys scroll Help when it doesn't fit; any other key closes it.
                let top = match key.code {
                    _ if h.max == 0 => None,
                    KeyCode::Up | KeyCode::Char('k') => Some(h.top.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Char('j') => Some(h.top + 1),
                    KeyCode::PageUp => Some(h.top.saturating_sub(h.page)),
                    KeyCode::PageDown | KeyCode::Char(' ') => Some(h.top + h.page),
                    KeyCode::Home => Some(0),
                    KeyCode::End => Some(h.max),
                    _ => None,
                };
                match top {
                    Some(top) => h.top = top.min(h.max),
                    None => self.mode = Mode::Normal,
                }
                return;
            }
            Mode::Log(v) => {
                // Keys scroll the log when it doesn't fit; any other key closes it.
                if !v.key(key.code) {
                    self.mode = Mode::Normal;
                }
                return;
            }
            Mode::Form(_) => {
                self.form_key(key);
                return;
            }
            Mode::Settings(_) => {
                self.settings_key(key);
                return;
            }
            // `r` only when nothing would be lost (see `confirm_close`); `d` when only ignored
            // files would, which it deletes, as the dialog says. Each key only where it's offered:
            // neither while the check runs.
            Mode::ConfirmClose
                if self.close_check.as_ref().is_some_and(|c| match key.code {
                    KeyCode::Char('r') => c.safe(),
                    KeyCode::Char('d') => c.safe_but_ignored(),
                    _ => false,
                }) =>
            {
                let check = self.close_check.take();
                let tv = self.tickets.get(self.sel);
                let name = tv.map(|tv| tv.t.display().to_string()).unwrap_or_default();
                let id = tv.map(|tv| (tv.t.repo.clone(), tv.t.key.clone()));
                let merged = tv.and_then(merged_head);
                // Closing stops the session first, and `remove` checks again: it may have
                // committed, or written ignored files the dialog didn't list, while it was open.
                match (check, id, self.close_at(self.sel)) {
                    (_, _, Err(o)) => self.warn(left_open(&name, &o)),
                    (Some(check), Some((repo, _)), Ok(Closed { hold: Ok(hold), reaper })) => {
                        let tx = self.tx.clone();
                        let removal = std::thread::spawn(store::job(move || {
                            // The CLI ran in the folder: gone first, then git deletes it.
                            if let Some(reaper) = reaper {
                                reaper.wait();
                            }
                            let res = close::remove(&repo, &check, merged.as_deref(), &hold);
                            // Nothing could start the session until now: see `close_at`.
                            drop(hold);
                            let _ = tx.send(Msg::Removed(res));
                        }));
                        self.removing.push((vec![name], removal));
                    }
                    // Closed, but nothing reserves the folder: it stays, as `close_at` says.
                    (Some(_), Some(id), Ok(Closed { hold: Err(why), reaper })) => {
                        self.keep_reaper(id, reaper);
                        self.warn(format!("Kept the worktree: {why}"));
                    }
                    (_, Some(id), Ok(Closed { reaper, .. })) => self.keep_reaper(id, reaper),
                    (_, None, Ok(_)) => {}
                }
                self.mode = Mode::Normal;
                return;
            }
            Mode::ConfirmDeleteAccount(i) if delete_item => {
                let i = *i;
                self.delete_account(i, true);
                self.open_settings(
                    SettingsItem::Account(i.min(self.config.accounts.len().saturating_sub(1))),
                    false,
                );
                return;
            }
            // `d` detaches the terminal that pressed it, in the service only: each key only where
            // it's offered. Every `d` here must detach: the binding unbound itself as it ran, and
            // the note it left would be taken for a later `d`'s.
            Mode::ConfirmQuit
                if self.in_service
                    && key.code == KeyCode::Char(detach::KEY)
                    && key.modifiers.is_empty() =>
            {
                self.detach();
                return;
            }
            // Pressed from habit before the check answers: said, rather than seeming to do nothing.
            Mode::ConfirmClose
                if self.close_checking.is_some()
                    && matches!(key.code, KeyCode::Char('r' | 'd')) =>
            {
                self.toast("Still checking the worktree: removing it is offered once that's done");
                return;
            }
            // A dialog waits for Enter (yes) or Esc (cancel), so a stray key can't answer it.
            Mode::ConfirmClose
            | Mode::ConfirmDeleteProject(_)
            | Mode::ConfirmDeleteAccount(_)
            | Mode::ConfirmQuit
            | Mode::ConfirmRestart(_)
            | Mode::ConfirmHandOff(_)
                if !matches!(key.code, KeyCode::Enter | KeyCode::Esc) =>
            {
                return;
            }
            Mode::ConfirmAgent(ask) => {
                // It ends the line begun in a session, for the dialogs after this one too.
                if key.code == KeyCode::Enter {
                    self.line = None;
                }
                if !ask.guard.lets(&key, &mut ask.view, None) {
                    return;
                }
                let seen = ask.seen.all();
                let all = key.modifiers == KeyModifiers::CONTROL
                    && key.code == DECLINE_ALL
                    && self.declines_all().is_some();
                let yes = key.code == KeyCode::Enter && key.modifiers.is_empty();
                // What's approved is what was read, so not before all of it has shown.
                if !(all || key.code == KeyCode::Esc || yes && seen) {
                    let Mode::ConfirmAgent(ask) = &mut self.mode else { return };
                    // It shows what's left instead, and never approves in the same go.
                    if yes && !ask.seen.hidden() {
                        ask.seen.show_next(&mut ask.view);
                    }
                    ask.guard.missed();
                    return;
                }
                let Mode::ConfirmAgent(ask) = std::mem::replace(&mut self.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                if all {
                    self.decline_all(*ask);
                } else {
                    self.answer_ask(*ask, yes);
                }
                self.answered_ask();
                return;
            }
            Mode::Links(_) => {
                self.links_key(key);
                return;
            }
            Mode::Find(_) => {
                self.find_key(key);
                return;
            }
            Mode::Queue(_) => {
                self.queue_key(key);
                return;
            }
            Mode::Answer(_) => {
                self.answer_key(key);
                return;
            }
            Mode::Turns(_) => {
                self.turns_key(key);
                return;
            }
            Mode::Move(_) => {
                self.move_key(key);
                return;
            }
            #[cfg(target_os = "linux")]
            Mode::OfferConfig(offer) => {
                if !offer.guard.lets(&key, &mut offer.view, Some('y')) {
                    return;
                }
                // Links, which may be a session's, are kept by a key nothing else takes, once
                // they've all been on screen; Enter only shows more of them.
                let links = !offer.links.is_empty();
                let yes = match key.code {
                    KeyCode::Esc => false,
                    KeyCode::Char('y') | KeyCode::Enter if offer.unseen() => {
                        if !offer.show_unseen() {
                            self.warn(
                                "Make the terminal larger to see the links before you keep them",
                            );
                        }
                        return;
                    }
                    KeyCode::Char('y') if links => true,
                    KeyCode::Enter if !links => true,
                    _ => {
                        offer.guard.missed();
                        return;
                    }
                };
                let Mode::OfferConfig(offer) = std::mem::replace(&mut self.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                self.answer_offer(*offer, yes);
                return;
            }
            Mode::OfferTmux(_) if !matches!(key.code, KeyCode::Enter | KeyCode::Esc) => return,
            Mode::OfferTmux(_) => {
                let Mode::OfferTmux(id) = std::mem::replace(&mut self.mode, Mode::Normal) else {
                    unreachable!()
                };
                if key.code == KeyCode::Enter {
                    self.open_in_tmux(&id);
                }
                return;
            }
            Mode::ConfirmClose => {
                // Closed without removing the worktree, so the hold `close_at` returns goes now.
                if key.code == KeyCode::Enter {
                    let tv = self.tickets.get(self.sel);
                    let name = tv.map(|tv| tv.t.display().to_string()).unwrap_or_default();
                    let id = tv.map(|tv| (tv.t.repo.clone(), tv.t.key.clone()));
                    match (id, self.close_at(self.sel)) {
                        (_, Err(o)) => self.warn(left_open(&name, &o)),
                        (Some(id), Ok(closed)) => self.keep_reaper(id, closed.reaper),
                        (None, Ok(_)) => {}
                    }
                }
                self.close_check = None;
                self.close_unchecked = None;
                self.close_checking = None;
                self.mode = Mode::Normal;
                return;
            }
            Mode::ConfirmDeleteProject(p) => {
                let p = *p;
                if key.code == KeyCode::Enter {
                    self.delete_project(p);
                    self.open_settings(
                        SettingsItem::Project(p.min(self.projects.len().saturating_sub(1))),
                        false,
                    );
                } else {
                    self.open_settings(SettingsItem::Project(p), false);
                }
                return;
            }
            Mode::ConfirmDeleteAccount(i) => {
                let i = *i;
                if key.code == KeyCode::Enter {
                    self.delete_account(i, false);
                    self.open_settings(
                        SettingsItem::Account(i.min(self.config.accounts.len().saturating_sub(1))),
                        false,
                    );
                } else {
                    self.open_settings(SettingsItem::Account(i), false);
                }
                return;
            }
            Mode::ConfirmQuit => {
                if key.code == KeyCode::Enter {
                    self.request_quit();
                }
                self.mode = Mode::Normal;
                return;
            }
            Mode::ConfirmRestart(_) => {
                let Mode::ConfirmRestart(id) = std::mem::replace(&mut self.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                // By its id: the list may have changed under the dialog.
                if key.code == KeyCode::Enter
                    && let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1))
                {
                    self.restart_with_toast(i);
                }
                return;
            }
            Mode::ConfirmHandOff(_) => {
                let Mode::ConfirmHandOff(id) = std::mem::replace(&mut self.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                // By its id, as a restart.
                if key.code == KeyCode::Enter
                    && let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1))
                {
                    self.hand_off(i);
                }
                return;
            }
            Mode::ConfirmSwitch(ask) => {
                if ask.view.key(key.code) || !matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                    return;
                }
                // Enter while its worktree is checked says so, and the dialog stays.
                if key.code == KeyCode::Enter && ask.check.is_none() && ask.worktree {
                    self.toast("Still checking its worktree");
                    return;
                }
                let Mode::ConfirmSwitch(ask) = std::mem::replace(&mut self.mode, Mode::Normal)
                else {
                    unreachable!()
                };
                if key.code == KeyCode::Enter {
                    self.switch(*ask);
                }
                return;
            }
        }

        let is_prefix = keys::prefix().matches(&key);
        if self.prefix {
            self.prefix = false;
            self.command(key);
            return;
        }
        if is_prefix {
            self.prefix = true;
            return;
        }
        if key.code == KeyCode::Enter && self.welcoming() {
            self.welcome_enter(&key, meant);
            return;
        }
        if self.session_hidden() {
            self.tiles_key(key);
            return;
        }
        if self.tickets.is_empty() {
            self.empty_key(key.code);
            return;
        }
        if self.scroll_key(&key) {
            return;
        }
        if self.tiles_holds_key() {
            return;
        }
        // Enter where it starts a session that's down or brings one back asks for it (`ask_for`)
        // as each of those does so. Enter that does nothing, as on a session running in another
        // terminal, asks for nothing.
        if self.type_into(self.sel, &key) {
            return;
        }
        let tv = &mut self.tickets[self.sel];
        match &tv.session {
            // Its yes to what a sandboxed session committed, once its pane has said it: the
            // worktree is made, or the session starts.
            _ if key.code == KeyCode::Enter && tv.t.held() && tv.away.is_none() => {
                self.restart_session(self.sel);
            }
            _ if key.code == KeyCode::Enter && tv.t.pending_worktree.is_some() => {
                if let Some(p) = &mut tv.t.pending_worktree {
                    p.error = None;
                }
                // Its session starts once the worktree is made.
                self.ask_for(self.sel);
            }
            _ if key.code == KeyCode::Enter
                && matches!(tv.away, Some(Away::HandedOff | Away::Back)) =>
            {
                self.bring_back();
            }
            // Running in another terminal, or on its way there.
            _ if tv.away.is_some() => {}
            // Never a sandboxed session's (see the poll): Enter starts it again, as after any end.
            _ if key.code == KeyCode::Enter
                && tv.background.is_some()
                && tv.t.clone_id.is_none() =>
            {
                self.stop_background_copy();
            }
            _ if key.code == KeyCode::Enter && tv.gone.is_some() => self.remake_worktree(self.sel),
            _ if key.code == KeyCode::Enter => self.restart_session(self.sel),
            _ => {}
        }
    }

    /// Types `key` into session `i`, when it runs here: the one place a key reaches a session, for
    /// its pane and for the needs-you view. False, sending nothing, when it doesn't run here. A
    /// key into a session is the user asking for it, which at its CLI's usage limit keeps it up
    /// (`ask_for`).
    pub(super) fn type_into(&mut self, i: usize, key: &KeyEvent) -> bool {
        if !self.tickets.get(i).and_then(|tv| tv.session.as_ref()).is_some_and(|s| !s.exited()) {
            return false;
        }
        self.ask_for(i);
        let tv = &mut self.tickets[i];
        let Some(s) = tv.session.as_ref() else { return false };
        tv.status.key(tv.t.cli, key, || s.screen_count("Interrupted"));
        s.reset_scroll();
        let sent = keys::encode(key, s.application_cursor()).is_none_or(|bytes| s.write(&bytes));
        if !sent {
            self.warn(NOT_SENT);
        }
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => self.entered(i),
            KeyCode::Char(_) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.typed_into(i);
            }
            _ => {}
        }
        self.line = Line::after(self.line, key);
        true
    }

    /// Pastes `text` into session `i`: like a key, the user asking for it while it runs.
    pub(super) fn paste_into_session(&mut self, i: usize, text: &str) {
        let Some(s) = self.tickets.get(i).and_then(|tv| tv.session.as_ref()) else { return };
        if !s.exited() {
            self.ask_for(i);
        }
        let Some(s) = self.tickets[i].session.as_ref() else { return };
        s.reset_scroll();
        self.line = Line::pasted(self.line, text);
        if !s.paste(text) {
            self.warn(NOT_SENT);
        }
        self.typed_into(i);
    }

    /// What a key does to the selection (see `selection::key_action`); true when it used the key
    /// up, so it neither reaches the session nor runs a command.
    fn selection_key(&mut self, key: &KeyEvent) -> bool {
        if self.selection.is_none() {
            return false;
        }
        let action = if matches!(self.mode, Mode::Normal) && !self.prefix {
            selection::key_action(key)
        } else {
            selection::KeyAction::Forward
        };
        match action {
            selection::KeyAction::Keep => false,
            selection::KeyAction::Forward => {
                self.selection = None;
                false
            }
            selection::KeyAction::Clear => {
                self.selection = None;
                true
            }
            selection::KeyAction::Copy => {
                let text = self.selection_text();
                self.selection = None;
                if text.is_empty() {
                    self.warn("Nothing to copy: the selection is blank");
                } else {
                    self.copy_text(text);
                }
                true
            }
        }
    }

    /// A key with nothing added yet: the keys that add something work without the prefix.
    pub(super) fn empty_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('n') => self.open_ticket_form(self.current_project()),
            KeyCode::Char('P') => self.open_settings(SettingsItem::NewProject, true),
            KeyCode::Char('A') => self.open_settings(SettingsItem::NewAccount, true),
            KeyCode::Char(',') => {
                let p = self.current_project().unwrap_or(0);
                self.open_settings(SettingsItem::Project(p), false);
            }
            KeyCode::Char('q') => self.request_quit(),
            _ => {}
        }
    }

    /// In the Tiles layout, what a command can't do there: true when it said why. The sidebar's
    /// own commands have no sidebar; on the tiles, those for one session have none shown.
    fn tiles_refuse(&mut self, key: &KeyEvent) -> bool {
        let p = keys::prefix();
        // The prefix's own letter may be a command too (ctrl+b's `b`): the prefix again isn't.
        if !self.tiled() || p.matches(key) {
            return false;
        }
        match key.code {
            KeyCode::Char('{' | '}' | 'z' | 'Z' | 'b') => {
                self.warn(format!("That's for the sidebar, which Tiles hides: {p} L shows it"));
                true
            }
            // The needs-you view lists the sessions in the sidebar's place.
            KeyCode::Char('W') => {
                self.warn(format!(
                    "The needs-you filter is in the sidebar layout; {p} {p} goes to the next one"
                ));
                true
            }
            KeyCode::Char(
                'a' | 'x' | 'R' | 't' | 'f' | 'e' | 'o' | 'p' | 'l' | 'd' | 'v' | 'm' | 'M' | 'j'
                | 'c' | 'g' | 'r',
            )
            | KeyCode::PageUp
            | KeyCode::PageDown
                if self.session_hidden() =>
            {
                self.warn("That's for one session: open one with Enter first");
                true
            }
            _ => false,
        }
    }

    pub(super) fn command(&mut self, key: KeyEvent) {
        let prefix = keys::prefix();
        if self.tiles_refuse(&key) {
            return;
        }
        match key.code {
            _ if prefix.matches(&key) => self.next_attention(),
            KeyCode::Tab => self.next_attention(),
            // `a` whatever the prefix, as in screen: the prefix's own letter may be a command.
            KeyCode::Char('a') => {
                // The prefix's own key is typed into the session, held as any other.
                if self.tiles_holds_key() {
                    return;
                }
                if let Some(s) = self.tickets.get(self.sel).and_then(|tv| tv.session.as_ref()) {
                    // Like any key typed, it returns the view to the bottom.
                    s.reset_scroll();
                    if !s.write(&[prefix.byte()]) {
                        self.warn(NOT_SENT);
                    }
                }
            }
            KeyCode::Char('{') => self.start_move(-1),
            KeyCode::Char('}') => self.start_move(1),
            KeyCode::Up | KeyCode::Char('[') => self.step(-1),
            KeyCode::Down | KeyCode::Char(']') => self.step(1),
            KeyCode::Char('n') => self.open_ticket_form(self.current_project()),
            KeyCode::Char('/') => self.open_find(),
            KeyCode::Char('w') => self.open_queue(),
            KeyCode::Char('W') => self.toggle_answer(),
            KeyCode::Char('d') => self.open_turns(),
            KeyCode::Char('P') => self.open_settings(SettingsItem::NewProject, true),
            KeyCode::Char(',') => {
                self.check_github(self.projects.iter().map(|p| p.repo.clone()).collect());
                let p = self.current_project().unwrap_or(0);
                self.open_settings(SettingsItem::Project(p), false);
            }
            KeyCode::Char('A') => self.open_settings(SettingsItem::NewAccount, true),
            KeyCode::Char('z') => {
                if let Some(p) = self.tickets.get(self.sel).and_then(|tv| self.project_of(&tv.t)) {
                    self.toggle_project(p);
                }
            }
            KeyCode::Char('Z') => self.toggle_all_projects(),
            KeyCode::Char('x') if !self.tickets.is_empty() => self.confirm_close(),
            KeyCode::Char('b') => {
                self.toggle(|p| &mut p.sidebar_collapsed);
                self.explain_narrow(false);
            }
            KeyCode::Char(c @ ('j' | 'c' | 'g'))
                if self.selected().is_some_and(|tv| tv.t.agent.is_some()) =>
            {
                self.toggle_on_agent(c);
            }
            KeyCode::Char('j') => {
                self.toggle_panel(true);
                self.explain_narrow(true);
            }
            KeyCode::Char('c') => self.toggle(|p| &mut p.show_comments),
            KeyCode::Char('g') => {
                self.toggle_panel(false);
                self.explain_narrow(true);
            }
            KeyCode::Char('o') => self.open_ticket(),
            KeyCode::Char('p') => self.open_pr(),
            KeyCode::Char('r') => self.refresh_selected(),
            KeyCode::Char('m') => self.mark_read(),
            KeyCode::Char('M') if !self.tickets.is_empty() => self.use_main_checkout(),
            KeyCode::Char('e') => self.open_rename_form(),
            KeyCode::Char('R') if !self.tickets.is_empty() => {
                match self.tickets[self.sel].away {
                    Some(Away::Outside | Away::Leaving(_)) => {
                        self.warn("It's running in another terminal: quit it there, then press Enter here");
                    }
                    Some(Away::HandedOff | Away::Back) => self.bring_back(),
                    // A turn under way, or a question to the user, would be lost: ask first.
                    None if self.tickets[self.sel].busy() => {
                        let t = &self.tickets[self.sel].t;
                        self.mode = Mode::ConfirmRestart((t.repo.clone(), t.key.clone()));
                    }
                    None => self.restart_with_toast(self.sel),
                }
            }
            KeyCode::Char('S') if !self.tickets.is_empty() => self.ask_switch(),
            KeyCode::Char('t') if !self.tickets.is_empty() => {
                let tv = &self.tickets[self.sel];
                // As for a restart; a sandboxed one is refused, so there's nothing to ask.
                if tv.away.is_none() && tv.busy() && !self.sandboxed(&tv.t) {
                    self.mode = Mode::ConfirmHandOff((tv.t.repo.clone(), tv.t.key.clone()));
                } else {
                    self.hand_off(self.sel);
                }
            }
            KeyCode::Char('f') if !self.tickets.is_empty() => self.open_fork_form(),
            #[cfg(target_os = "linux")]
            KeyCode::Char('F') => self.open_kept(),
            // Sandboxed tickets are Linux only, so none has a clone to keep elsewhere.
            #[cfg(not(target_os = "linux"))]
            KeyCode::Char('F') => self.toast("No clones are kept"),
            KeyCode::Char('v') => self.open_history(),
            KeyCode::Char('l') => self.open_links(),
            KeyCode::Char('~') => self.open_log(),
            KeyCode::PageUp => self.page_claude(true),
            KeyCode::PageDown => self.page_claude(false),
            KeyCode::Char('?' | 'h') => self.mode = Mode::Help(HelpView::default()),
            KeyCode::Char('q') => self.mode = Mode::ConfirmQuit,
            KeyCode::Char('L') => self.switch_layout(),
            // In a session in Tiles, out to its project; elsewhere it cancels, as before.
            KeyCode::Esc if self.zoom() == Some(super::tiles::Zoom::Session) => self.zoom_out(),
            KeyCode::Esc => {}
            other => {
                self.warn(format!("{prefix} {other} isn't a command · {prefix} ? lists them"));
            }
        }
    }

    /// When the selected session is an agent, which has no ticket, PR, comments or panels of its
    /// own, says it has no `what` and returns true.
    fn agent_has_no(&mut self, what: &str) -> bool {
        let agent = self.selected().is_some_and(|tv| tv.t.agent.is_some());
        if agent {
            self.warn(format!("Agents have no {what}"));
        }
        agent
    }

    /// `j`, `c` or `g` on an agent: they change the panels tickets show, and the board shows in
    /// an agent's while either panel is on. Without a board, they'd change nothing in view.
    fn toggle_on_agent(&mut self, c: char) {
        let Some(tv) = self.selected() else { return };
        if !self.agent_board(tv) {
            self.agent_has_no("panels");
            return;
        }
        let board = |p: &UiPrefs| p.show_jira || p.show_gh;
        let before = board(&self.prefs);
        let (what, on) = match c {
            'j' => {
                self.toggle(|p| &mut p.show_jira);
                ("Tracker panels", self.prefs.show_jira)
            }
            'g' => {
                self.toggle(|p| &mut p.show_gh);
                ("PR panels", self.prefs.show_gh)
            }
            _ => {
                self.toggle(|p| &mut p.show_comments);
                ("Comments in tracker panels", self.prefs.show_comments)
            }
        };
        let now = board(&self.prefs);
        let after = match (before, now) {
            (true, false) => "; the board hides while both are off",
            (false, true) => "; the board shows here",
            _ => "",
        };
        self.toast(format!("{what} {} for tickets{after}", if on { "on" } else { "off" }));
        if !before && now {
            self.explain_narrow(true);
        }
    }

    fn mark_read(&mut self) {
        if self.agent_has_no("comments to mark as read") {
            return;
        }
        let Some(tv) = self.tickets.get_mut(self.sel) else { return };
        // Selecting it read everything already: what's left is the markers.
        let saved = tv.mark_seen();
        let marked = tv.clear_fresh();
        if saved {
            self.save();
        }
        self.toast(if marked { "Marked as read" } else { "Nothing new on this ticket" });
    }

    fn toggle(&mut self, f: impl Fn(&mut UiPrefs) -> &mut bool) {
        let v = f(&mut self.prefs);
        *v = !*v;
        self.save();
    }

    /// `prefix PgUp` and `PgDn`: a page of the session's history, after which the keys go on
    /// scrolling without the prefix (`scroll_key`). A full-screen CLI keeps its history itself,
    /// so it gets the key.
    fn page_claude(&mut self, up: bool) {
        let page = self.page();
        let wants_mouse = (self.tickets.get(self.sel))
            .and_then(|tv| tv.session.as_ref())
            .is_some_and(Session::wants_mouse);
        // The key goes to such a CLI as input: held as any other while keys are.
        if wants_mouse && self.tiles_holds_key() {
            return;
        }
        let Some(s) = self.tickets.get(self.sel).and_then(|tv| tv.session.as_ref()) else { return };
        if s.wants_mouse() {
            if !s.write(if up { b"\x1b[5~" } else { b"\x1b[6~" }) {
                self.warn(NOT_SENT);
            }
        } else {
            s.scroll_keys(if up { page } else { -page });
        }
    }

    /// A page of the session's pane: its height less a row, which stays in view as the context.
    fn page(&self) -> i32 {
        (i32::from(self.areas.claude.height) - 1).max(1)
    }

    /// Whether the keys scroll the selected session's history (`Session::keys_scroll`).
    pub fn scrolling_back(&self) -> bool {
        self.selected().and_then(|tv| tv.session.as_ref()).is_some_and(Session::keys_scroll)
    }

    /// Keyboard scrollback: PgUp/PgDn move the view a page, ↑/↓ a row, Home/End to the top or
    /// bottom of the history, and Esc returns to the bottom, none of them reaching the session.
    /// True when it used the key. Any other key goes on to the session, which returns the view to
    /// the bottom as typing always has: letters are typing, so none of them scroll.
    fn scroll_key(&mut self, key: &KeyEvent) -> bool {
        if !self.scrolling_back() {
            return false;
        }
        let page = self.page();
        let delta = match key.code {
            _ if !key.modifiers.is_empty() => None,
            KeyCode::PageUp => Some(page),
            KeyCode::PageDown => Some(-page),
            KeyCode::Up => Some(1),
            KeyCode::Down => Some(-1),
            KeyCode::Home => Some(i32::MAX),
            KeyCode::End | KeyCode::Esc => Some(i32::MIN),
            _ => None,
        };
        if let Some(delta) = delta
            && let Some(s) = self.tickets[self.sel].session.as_ref()
        {
            s.scroll_keys(delta);
        }
        delta.is_some()
    }

    /// Returns session `i`'s view to the bottom, ending keyboard scrollback: for a session
    /// selected because it waits on you, whose question is at the bottom.
    pub(super) fn to_live(&self, i: usize) {
        if let Some(s) = self.tickets.get(i).and_then(|tv| tv.session.as_ref()) {
            s.reset_scroll();
        }
    }

    fn open_ticket(&mut self) {
        if self.agent_has_no("ticket to open") {
            return;
        }
        let Some(tv) = self.tickets.get(self.sel) else { return };
        if let Some(board) = self.access(&tv.t).board() {
            match local::find(board, &tv.t.key) {
                Ok(file) => self.edit = Some(file.path),
                Err(e) => self.error(e),
            }
            return;
        }
        match self.issue_url(&tv.t) {
            Some(url) => {
                if !(self.open_url)(&url) {
                    self.warn(format!("Could not open {url}"));
                }
            }
            None => self.warn("This ticket's project has no tracker set"),
        }
    }

    fn open_pr(&mut self) {
        if self.agent_has_no("PR to open") {
            return;
        }
        let Some(tv) = self.tickets.get(self.sel) else { return };
        match tv.pr.data.as_ref().and_then(|p| p.as_ref()) {
            Some(pr) => {
                let url = pr.url.clone();
                if !(self.open_url)(&url) {
                    self.warn(format!("Could not open {url}"));
                }
            }
            None => self.warn("No PR found for this ticket yet"),
        }
    }

    pub fn on_paste(&mut self, text: &str) {
        self.answered = None;
        self.welcome_typed(false);
        let hidden = self.session_hidden();
        // Asked only for a paste that would go to the session.
        let held =
            matches!(self.mode, Mode::Normal) && !hidden && !self.prefix && self.tiles_holds_key();
        match &mut self.mode {
            Mode::Form(form) if matches!(form.kind, FormKind::Ticket) => {
                self.paste_into_add_form(text);
            }
            Mode::Form(_) => self.paste_into_form(text),
            Mode::Settings(s) if s.editing => self.paste_into_form(text),
            // No session is shown on the tiles to take it.
            Mode::Normal if hidden => {}
            // Pasted at the tiles, before the session opened.
            Mode::Normal if held => {}
            Mode::Normal if !self.prefix => {
                // Like a key, a paste ends the selection.
                self.selection = None;
                self.paste_into_session(self.sel, text);
            }
            Mode::Answer(_) if !self.prefix => self.answer_paste(text),
            _ => {
                if let Some(guard) = self.guard() {
                    guard.pasted();
                }
            }
        }
    }

    /// Lists the ticket's links (the issue, its PR, checks, reviews, URLs in their text) and the
    /// session's (`prefix l`): for terminals that don't open the links drawn in the panes, links
    /// scrolled away, and the keyboard.
    fn open_links(&mut self) {
        let Some(tv) = self.selected() else { return };
        let mut links = match tv.t.agent {
            Some(_) => Vec::new(),
            None => {
                let issue_url = self.issue_url(&tv.t);
                let pr = tv.pr.data.as_ref().and_then(Option::as_ref);
                links::panel(&tv.t.key, issue_url.as_deref(), tv.jira.data.as_ref(), pr)
            }
        };
        let panel = links.len();
        if let Some(s) = &tv.session {
            for link in links::list(crate::session::lock(&s.parser).screen_mut()) {
                if !links[..panel].iter().any(|l| l.url == link.url) {
                    links.push(link);
                }
            }
        }
        match (links.is_empty(), &tv.session) {
            (true, None) => self.warn("No links yet, and no session: press Enter to start it"),
            (true, Some(_)) => self.warn("No links in this session"),
            (false, _) => {
                self.mode = Mode::Links(Box::new(LinkList { links, sel: 0, panel, top: 0 }));
            }
        }
    }

    fn links_key(&mut self, key: KeyEvent) {
        let Mode::Links(list) = &mut self.mode else { return };
        let last = list.links.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => list.sel = list.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => list.sel = (list.sel + 1).min(last),
            KeyCode::Home => list.sel = 0,
            KeyCode::End => list.sel = last,
            KeyCode::Enter => {
                let url = list.links[list.sel].url.clone();
                if !links::openable(&url) {
                    self.warn("Only http(s) links open: c copies it");
                    return;
                }
                self.mode = Mode::Normal;
                if (self.open_url)(&url) {
                    self.toast(format!("Opened {}", util::truncate(&untrusted::line(&url), 80)));
                } else {
                    self.warn("No browser found: set $BROWSER, or c copies the link");
                }
            }
            KeyCode::Char('c') => {
                let url = untrusted::line(&list.links[list.sel].url);
                self.mode = Mode::Normal;
                self.copy_as(url, Some("the link".into()));
            }
            KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
            _ => {}
        }
    }

    /// Opens the session's history and screen in `$EDITOR`, for text too long to select or kept
    /// out of reach on a full-screen CLI's own screen.
    fn open_history(&mut self) {
        let Some(tv) = self.selected() else { return };
        let Some(s) = tv.session.as_ref() else {
            self.warn("No session to open: press Enter to start it");
            return;
        };
        let (text, alternate) = {
            let mut p = crate::session::lock(&s.parser);
            (selection::session_text(p.screen_mut()), p.screen().alternate_screen())
        };
        let path = store::history_file(&tv.t.repo, &tv.t.key);
        let cli = tv.t.cli.label();
        match write_private(&path, &text) {
            Ok(()) => {
                self.edit = Some(path);
                if alternate {
                    self.toast(format!(
                        "Only the screen: {cli} keeps its history itself in full-screen mode"
                    ));
                }
            }
            Err(e) => self.error(format!("Couldn't write {}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_to_what_waits_on_the_user_next() {
        let all = [3, 0, 1, 2];
        let these = |set: &'static [usize]| move |i: usize| set.contains(&i);
        // From 0, in sidebar order after it and wrapping: what needs you first, then what wants a
        // look.
        assert_eq!(next_attention_in(&all, 0, these(&[3]), these(&[1, 3])), Some(3));
        assert_eq!(next_attention_in(&all, 0, these(&[]), these(&[2, 3])), Some(2));
        assert_eq!(next_attention_in(&all, 2, these(&[]), these(&[0, 1])), Some(0));
        // The selected ticket comes last, and only while it wants a look.
        assert_eq!(next_attention_in(&all, 0, these(&[0]), these(&[0])), Some(0));
        assert_eq!(next_attention_in(&all, 0, these(&[0]), these(&[])), None);
        assert_eq!(next_attention_in(&all, 0, these(&[]), these(&[])), None);
        assert_eq!(next_attention_in(&[], 0, these(&[]), these(&[])), None);
    }
}
