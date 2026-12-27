//! The session's pane: its header, the embedded terminal or what stands in for it, the footer
//! and the prefix menu over it.

use super::dialogs::FIND_FOOTER_KEYS;
use super::{accent, dim, selection_bg, spinner, yellow};
use crate::app::{AgentState, App, Away, Gone, Level, Mode, TicketView, Toast};
use crate::keys::prefix;
use crate::session::{End, Exit};
use crate::store::{Cli, tilde};
use crate::untrusted;
use crate::util::{line_width, truncate, width};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use tui_term::widget::{Cursor, PseudoTerminal};

/// What the header says about a session away from the pane.
fn away_label(tv: &TicketView) -> Option<String> {
    let state = match tv.status.state {
        s @ (AgentState::Working | AgentState::Needs | AgentState::Done) => s.word(),
        _ => "",
    };
    Some(match tv.away? {
        Away::Leaving(_) => "handing off".into(),
        Away::HandedOff => "handed off".into(),
        Away::Back => "back · Enter to resume here".into(),
        Away::Outside if state.is_empty() => "outside".into(),
        Away::Outside => format!("outside · {state}"),
    })
}

pub(super) fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let Some(tv) = app.viewed() else {
        return;
    };
    let label =
        if tv.t.agent.is_some() { format!("✦ {}", tv.t.display()) } else { tv.t.key.clone() };
    let mut spans = vec![Span::styled(
        format!(" {label} "),
        Style::new().fg(Color::Black).bg(Color::Cyan).bold(),
    )];
    if let Some(away) = away_label(tv) {
        spans.push(Span::styled(format!(" {away}"), Style::new().fg(accent()).bold()));
    }
    if !tv.t.cli.is_default() {
        spans.push(Span::styled(
            format!(" {}", tv.t.cli.label().to_lowercase()),
            Style::new().fg(Color::Magenta),
        ));
    }
    // Chosen when it was added, so each session says which it is; a normal one says nothing.
    if app.sandboxed(&tv.t) {
        spans.push(Span::styled(" sandboxed", Style::new().fg(accent())));
    }
    // Its branch wasn't brought in at its last fetch, or didn't follow, or the session was off
    // it; the toast said why.
    if let Some((fetch, _)) = &tv.fetch_note {
        let badge = match fetch {
            crate::app::Fetch::NotFetched => " not fetched",
            crate::app::Fetch::Kept => " branch kept",
            crate::app::Fetch::Dropped => " commits dropped",
            crate::app::Fetch::OffBranch => " off its branch",
        };
        spans.push(Span::styled(badge, Style::new().fg(Color::Yellow)));
    }
    // Claude titles its window with the session's --name; the label already shows that.
    let title = tv.window_title();
    let shown = title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    if !shown.is_empty() && !shown.eq_ignore_ascii_case(&tv.t.key) {
        spans.push(Span::raw(format!(" {title}")));
    }
    let branch =
        tv.t.branch.as_deref().map(|b| format!(" {}", untrusted::line(b))).unwrap_or_default();
    let cols = usize::from(area.width);
    // Scrolled back, how far, in place of the folder: over the session's rows it hid them. It
    // shows however narrow the pane or long the title, which is cut to make room for it.
    let (right, style) = match scrolled_back(app, tv) {
        Some((long, short)) => {
            let label = width(&spans[0].content);
            let badge = if label + width(&long) + 2 <= cols { long } else { short };
            spans = cut_spans(spans, cols.saturating_sub(width(&badge) + 3));
            (badge, Style::new().fg(Color::Black).bg(Color::Yellow))
        }
        None => (format!("{}{branch} ", tilde(&tv.t.cwd)), dim()),
    };
    let left_len: usize = spans.iter().map(|s| width(&s.content)).sum();
    // At least a space between the two sides, however long the folder.
    let room = (area.width as usize).saturating_sub(left_len + 3);
    spans.push(Span::raw(" ".repeat(1 + room.saturating_sub(width(&right).min(room)))));
    spans.push(Span::styled(truncate(&right, room), style));
    f.render_widget(Paragraph::new(Line::from(spans)).style(Style::new().bg(Color::Reset)), area);
}

/// The header's badge for a session scrolled back into its history, how far and how to return,
/// and a short one for a narrow pane. None at the bottom, and while text is selected, as the pane
/// then shows the selection's copy.
fn scrolled_back(app: &App, tv: &TicketView) -> Option<(String, String)> {
    if app.selection.as_ref().is_some_and(|sel| sel.snapshot.is_some()) {
        return None;
    }
    let back = crate::session::lock(tv.screen()?).screen().scrollback();
    let rows = if back == 1 { "line" } else { "lines" };
    // An ended session's keys don't return it: Enter starts it again.
    let (how, key) = match () {
        _ if tv.ended() => ("Enter resumes", "Enter"),
        _ if app.scrolling_back() => ("Esc to return", "Esc"),
        _ => ("type to return", "type"),
    };
    (back > 0).then(|| (format!(" ↑ {back} {rows} back · {how} "), format!(" ↑ {back} · {key} ")))
}

/// `spans` cut to `max` columns, the one that crosses it ending in `…` unless that leaves too
/// little of it to read, and the first kept whole.
fn cut_spans(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut used = 0;
    let mut kept = Vec::new();
    for (i, mut s) in spans.into_iter().enumerate() {
        let w = width(&s.content);
        if i > 0 && used + w > max {
            let cut = truncate(&s.content, max.saturating_sub(used));
            if width(&cut) > 5 {
                s.content = cut.into();
                kept.push(s);
            }
            break;
        }
        used += w;
        kept.push(s);
    }
    kept
}

/// The screen with no projects yet, in either layout: Enter starts a session in the home folder
/// (`app::welcome`), and the prefix's key adds any other project.
pub(super) fn draw_welcome(f: &mut Frame, app: &App, area: Rect) {
    let cli = app.welcome.cli();
    let missing = cli.is_none();
    let cli = cli.map_or("either", Cli::label);
    let area = margins(area);
    let mut top = vec![Line::from(""), Line::from("Welcome to taskman".bold()), Line::from("")];
    if missing {
        top.push(Line::from("taskman runs Claude Code or Codex, and neither is on its PATH."));
        top.push(Line::from("Install one, then press Enter."));
        top.push(Line::from(""));
    }
    let other = format!("{} P", prefix());
    let keys = |start: String, folder: &str| {
        let w = width(&other).max(width("Enter")) + 3;
        [("Enter", start), (other.as_str(), folder.to_string())].map(|(key, what)| {
            let pad = " ".repeat(w.saturating_sub(width(key)));
            Line::from(vec![
                Span::styled(key.to_string(), Style::new().fg(accent()).bold()),
                Span::raw(format!("{pad}{what}")),
            ])
        })
    };
    // Shorter words where the pane is narrow: a key and what it does stay on one row.
    let wide = keys(
        format!("start {cli} in your home folder (~)"),
        "choose another folder, or connect a tracker",
    );
    let columns = |lines: &[Line]| lines.iter().map(Line::width).max().unwrap_or(0) as u16;
    let keys = if columns(&wide) <= area.width {
        wide
    } else {
        keys(format!("{cli} in your home folder (~)"), "another folder, or a tracker")
    };
    let after = vec![
        Line::from(""),
        Line::from(Span::styled(
            "A tracker (Jira, Linear, GitHub Issues or Local files) adds tickets, each in its own \
             worktree with its issue and PR.",
            dim(),
        )),
    ];
    let centred =
        |text| Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true });
    // The keys line up with each other, so they're one block in the middle, not centred lines.
    let w = columns(&keys).min(area.width);
    let top = centred(top);
    let h = top.line_count(area.width) as u16;
    let [above, middle, below] =
        Layout::vertical([Constraint::Length(h), Constraint::Length(2), Constraint::Min(0)])
            .areas(area);
    f.render_widget(top, above);
    let middle = Rect { x: middle.x + (middle.width - w) / 2, width: w, ..middle };
    f.render_widget(Paragraph::new(keys.to_vec()), middle);
    f.render_widget(centred(after), below);
}

/// `1 request waits`, `2 requests wait`: what sessions asked taskman for, which its dialogs ask
/// the user about.
pub(super) fn requests_wait(n: usize) -> String {
    if n == 1 { "1 request waits".into() } else { format!("{n} requests wait") }
}

pub(super) fn draw_claude(f: &mut Frame, app: &App, area: Rect) {
    if matches!(app.mode, Mode::Answer(_)) && app.viewed().is_none() {
        let p = prefix();
        let (says, how) = match app.requests_waiting() {
            0 => (
                "Nothing needs you now".to_string(),
                format!("A session that asks you something shows here. {p} W goes back."),
            ),
            n => (
                format!("{} for your approval", requests_wait(n)),
                format!("No session has a question for you. {p} W goes back, where taskman asks."),
            ),
        };
        let text = vec![
            Line::from(""),
            Line::from(says.bold()),
            Line::from(""),
            Line::from(Span::styled(how, dim())),
        ];
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            margins(area),
        );
        return;
    }
    if app.welcoming() {
        draw_welcome(f, app, area);
        return;
    }
    let Some(tv) = app.viewed() else {
        let text = vec![
            Line::from(""),
            Line::from("Welcome to taskman".bold()),
            Line::from(""),
            Line::from(format!(
                "Press {} n to add an agent (or a ticket, with a tracker).",
                prefix()
            )),
            Line::from(Span::styled(
                "Connect a tracker (Jira, Linear, GitHub Issues or Local files) for tickets, each in \
                 its own worktree with its issue and PR beside it.",
                dim(),
            )),
        ];
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            margins(area),
        );
        return;
    };
    if tv.session.is_none() || matches!(tv.away, Some(Away::Leaving(_))) {
        let line = |i| app.resume_line(i);
        let i = app.in_view().unwrap_or(app.sel);
        let (name, cli) = (tv.t.display(), tv.t.cli.label());
        let command = || Line::from(Span::styled(line(i), Style::new().fg(accent()).bold()));
        let text = match tv.away {
            None => None,
            Some(Away::Leaving(_)) => Some(vec![Line::from(
                format!("{} Handing {name} off: waiting for {cli} to quit…", spinner()).bold(),
            )]),
            Some(Away::HandedOff) => Some(vec![
                Line::from(format!("{name} is handed off").bold()),
                Line::from(""),
                Line::from("Continue it in another terminal (the command is copied):"),
                command(),
                Line::from(""),
                Line::from(Span::styled("Or press Enter to resume it here.", dim())),
            ]),
            Some(Away::Outside) => Some(vec![
                Line::from(format!("{name} is running in another terminal").bold()),
                Line::from(""),
                Line::from(
                    "Its state shows in the sidebar, and other sessions can still message it.",
                ),
                Line::from(Span::styled(
                    format!("Quit {cli} there (/exit or ctrl+d) to bring it back here."),
                    dim(),
                )),
            ]),
            Some(Away::Back) => Some(vec![
                Line::from(format!("{name} is back").bold()),
                Line::from(""),
                Line::from("Its session in the other terminal ended."),
                Line::from("Press Enter to resume it here, with the turns from there."),
                Line::from(""),
                Line::from(Span::styled("Or run it there again:", dim())),
                command(),
            ]),
        };
        if let Some(text) = text {
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
            return;
        }
    }
    if tv.session.is_none()
        && let Some(e) = &tv.lock_error
    {
        let text = vec![
            Line::from(""),
            Line::from(
                format!(
                    "Couldn't take the lock that keeps {}'s session to one copy",
                    tv.t.display()
                )
                .bold(),
            ),
            Line::from(Span::styled(e.clone(), Style::new().fg(Color::Red))),
            Line::from(""),
            Line::from("Fix it, then press Enter to retry."),
            Line::from(Span::styled(
                "The session didn't start: without the lock, taskman resume could start a second copy on the same conversation.",
                dim(),
            )),
        ];
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    if tv.session.is_none()
        && let Some(gone) = tv.gone
    {
        let red = |path| Line::from(Span::styled(tilde(path), Style::new().fg(Color::Red)));
        let mut text = match gone {
            Gone::Worktree => {
                let on = tv.t.branch.as_deref().map(|b| format!(", on {}", untrusted::line(b)));
                vec![
                    Line::from(""),
                    Line::from(format!("{}'s worktree is gone", tv.t.display()).bold()),
                    red(&tv.t.cwd),
                    Line::from(""),
                    Line::from(format!(
                        "Press Enter to make it again there{}.",
                        on.unwrap_or_default()
                    )),
                    Line::from(Span::styled(format!("Or {}.", close_hint(tv)), dim())),
                ]
            }
            Gone::Project => vec![
                Line::from(""),
                Line::from(format!("{}'s folder is gone", app.project_name(&tv.t)).bold()),
                red(&tv.t.repo),
                Line::from(""),
                Line::from(format!(
                    "Put it back, then press Enter to start {}'s session.",
                    tv.t.display()
                )),
                Line::from(Span::styled(
                    format!(
                        "Or delete the project in Settings ({} ,), which closes its tickets, and \
                         add it again where it is now.",
                        prefix()
                    ),
                    dim(),
                )),
            ],
        };
        text.push(Line::from(Span::styled(
            format!(
                "The {} session didn't start: it would have run in your home folder instead.",
                tv.t.cli.label()
            ),
            dim(),
        )));
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            margins(area),
        );
        return;
    }
    if app.waits_for_look(tv) {
        return draw_held(f, app, tv, area);
    }
    // Down for its CLI's usage limit, with no screen to show: not started since taskman did.
    // Nothing starts it but the user, here. One stopped at the limit keeps its last screen, and
    // the notice goes with that (`draw_session`).
    if app.waits_at_limit(tv) && tv.screen().is_none() {
        let [reached, waits] = limit_notice(app, tv);
        let text = vec![
            Line::from(""),
            Line::from(reached.bold()),
            Line::from(""),
            Line::from(format!("{waits}.")),
            Line::from("Press Enter to start it anyway."),
            Line::from(Span::styled(
                format!("The limit is in Settings ({} ,), under General.", prefix()),
                dim(),
            )),
        ];
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            margins(area),
        );
        return;
    }
    // Started by the welcome screen's Enter: keys wait for it to show something, so the pane says
    // it's on its way rather than sit empty.
    if tv.session.is_some() && app.awaits_output() {
        let text = vec![
            Line::from(""),
            Line::from(format!("{} Starting {}…", spinner(), tv.t.cli.label()).bold()),
            Line::from(""),
            Line::from(Span::styled("Keys pressed before it's on screen are ignored.", dim())),
        ];
        f.render_widget(
            Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
            margins(area),
        );
        return;
    }
    if let Some(parser) = tv.screen() {
        draw_session(f, app, tv, parser, area);
        return;
    }
    let failed =
        tv.t.pending_worktree.as_ref().and_then(|w| w.error.as_ref()).filter(|_| !tv.creating);
    match (&tv.session, failed) {
        (None, Some(error)) => {
            // A sandboxed ticket's session runs in its own clone only: no main checkout offered.
            let sandboxed = app.sandboxed(&tv.t);
            let title = if sandboxed {
                format!("Couldn't make the sandboxed clone for {}", tv.t.display())
            } else {
                format!("Couldn't create a worktree for {}", tv.t.display())
            };
            // At most a few rows, so what to press stays on screen.
            let error = truncate(&untrusted::line(error), 5 * usize::from(area.width));
            let mut text = vec![
                Line::from(""),
                Line::from(title.bold()),
                Line::from(Span::styled(error, Style::new().fg(Color::Red))),
                Line::from(""),
            ];
            // In the needs-you view the keys below would act on the selected ticket, not this one.
            let viewed = matches!(app.mode, Mode::Answer(_));
            text.push(Line::from(match viewed {
                true => format!("Press {} Enter to go to it and choose what to do.", prefix()),
                false => "Press Enter to try again once it's fixed.".into(),
            }));
            if sandboxed && !viewed {
                text.push(Line::from(Span::styled(
                    format!("Or {} S to run it normally, in a worktree.", prefix()),
                    dim(),
                )));
            } else if !viewed {
                text.push(Line::from(Span::styled(
                    format!(
                        "Or {} M to run the {} session in the main checkout {}, shared with other sessions.",
                        prefix(),
                        tv.t.cli.label(),
                        tilde(&tv.t.repo)
                    ),
                    dim(),
                )));
            }
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
        }
        (None, None) if tv.waiting() => {
            let name = tv.t.display();
            #[cfg(target_os = "linux")]
            let (fetching, failed) =
                (app.clone_closing(&tv.t) && !tv.creating, app.clone_closing_why(&tv.t));
            #[cfg(not(target_os = "linux"))]
            let (fetching, failed) = (false, None::<&str>);
            let (doing, then) = if tv.switching {
                (format!("Removing {name}'s worktree…"), "Its clone is made next, and".to_string())
            } else if fetching {
                // Held, its worktree isn't made until the user has looked at what came.
                let next = match app.sandboxed(&tv.t) {
                    true => "its new clone is made,",
                    false if tv.t.held() => {
                        "you've looked at its branch and pressed Enter, its worktree is made and"
                    }
                    false => "its worktree is made,",
                };
                let tried = failed.map(|why| {
                    let why = untrusted::line(why);
                    format!(
                        "The last try failed: {}. It's tried again. ",
                        why.trim_end_matches('.')
                    )
                });
                (
                    format!("Fetching {name}'s work from its last clone…"),
                    format!("{}Once that's done and {next}", tried.unwrap_or_default()),
                )
            } else {
                (format!("Creating a worktree for {name}…"), "Once git is done,".into())
            };
            let text = vec![
                Line::from(""),
                Line::from(format!("{} {doing}", spinner()).bold()),
                Line::from(""),
                Line::from(Span::styled(
                    format!("{then} the {} session starts in it.", tv.t.cli.label()),
                    dim(),
                )),
            ];
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
        }
        (None, None) if tv.gh_pending() => {
            let login = untrusted::line(tv.gh_pending_login().unwrap_or_default());
            let text = vec![
                Line::from(""),
                Line::from(format!("{} Reading gh's token for {login}…", spinner()).bold()),
                Line::from(""),
                Line::from(Span::styled(
                    format!(
                        "The {} session for {} starts once gh answers: \
                         as {login}, or without the account if gh can't.",
                        tv.t.cli.label(),
                        tv.t.display()
                    ),
                    dim(),
                )),
            ];
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
        }
        (None, None) if tv.start_pending() => {
            let (cli, name) = (tv.t.cli.label(), tv.t.display());
            let text = vec![
                Line::from(""),
                Line::from(format!("{} Starting the {cli} session for {name}…", spinner()).bold()),
                Line::from(""),
                Line::from(Span::styled(
                    format!("It starts once {} has said its version.", tv.t.cli.product()),
                    dim(),
                )),
            ];
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
        }
        _ if tv.background.is_some() => {
            let Some(b) = &tv.background else { return };
            let mut text = vec![
                Line::from(""),
                Line::from(
                    format!(
                        "The {} session for {} didn't resume.",
                        tv.t.cli.label(),
                        tv.t.display()
                    )
                    .bold(),
                ),
                Line::from(""),
            ];
            text.extend(
                b.message
                    .lines()
                    .map(|l| Line::from(Span::styled(l.to_string(), Style::new().fg(Color::Red)))),
            );
            text.push(Line::from(""));
            if b.stopping {
                text.push(Line::from(format!("{} Stopping it in the background…", spinner())));
            } else {
                text.push(Line::from(format!(
                    "Press Enter to stop it there and resume it here, or {}.",
                    close_hint(tv)
                )));
            }
            if let Some(e) = &b.error {
                text.push(Line::from(""));
                text.push(Line::from(Span::styled(e.clone(), Style::new().fg(Color::Red))));
            }
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                area,
            );
        }
        _ => {
            let (cli, name) = (tv.t.cli.label(), tv.t.display());
            let text = match &tv.end {
                Some(End::StartFailed(e)) => {
                    let mut text = vec![
                        Line::from(""),
                        Line::from(format!("The {cli} session for {name} didn't start.").bold()),
                        Line::from(""),
                    ];
                    // portable_pty's words, which can name what's on PATH.
                    text.extend(untrusted::clean(e).lines().map(|l| {
                        Line::from(Span::styled(l.to_string(), Style::new().fg(Color::Red)))
                    }));
                    text.push(Line::from(""));
                    // What a sandboxed start's refusal offers besides a fix; an agent's names it.
                    let normally = match app.sandboxed(&tv.t) && tv.t.agent.is_none() {
                        true => format!(", {} S to run it normally", prefix()),
                        false => String::new(),
                    };
                    text.push(Line::from(format!(
                        "Press Enter to try again{normally}, or {}.",
                        close_hint(tv)
                    )));
                    text
                }
                _ => vec![
                    Line::from(""),
                    Line::from(format!("The {cli} session for {name} has ended.").bold()),
                    Line::from(""),
                    Line::from(format!("Press Enter to resume it, or {}.", close_hint(tv))),
                ],
            };
            f.render_widget(
                Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
                margins(area),
            );
        }
    }
}

/// The pane of ticket `tv`, which waits for the user to say yes to what a sandboxed session
/// committed on the branches it starts from (`Ticket::held`): what would run, and what Enter does.
fn draw_held(f: &mut Frame, app: &App, tv: &TicketView, area: Rect) {
    // On screen, not under a dialog: its Enter is the yes.
    if matches!(app.mode, Mode::Normal) {
        tv.review_shown.set(true);
    }
    let pending = tv.t.pending_worktree.as_ref();
    let mut on = app.worked_branches(&tv.t);
    // Its clone's record gone, or the branch looked at for another ticket since: the one it works
    // on, or starts from.
    if on.is_empty() {
        let base = || pending.and_then(|w| w.base.as_ref()).or(tv.t.base.as_ref());
        let own = tv.t.branch.clone().or_else(|| pending.and_then(|w| w.branch.clone()));
        on.extend(own.or_else(|| base().map(|b| b.branch.clone())));
    }
    let on = match &on[..] {
        // In the main checkout (`prefix M`), on whatever that has checked out.
        [] if tv.t.cwd == tv.t.repo && pending.is_none() => {
            format!("what's checked out in {}", tilde(&tv.t.repo))
        }
        [] => "its branch".to_string(),
        names => names.iter().map(|b| untrusted::line(b)).collect::<Vec<_>>().join(" and "),
    };
    let mut text = vec![
        Line::from(""),
        Line::from(format!("{} waits for you to look at {on}.", tv.t.display()).bold()),
        Line::from(""),
        Line::from(format!(
            "A sandboxed session committed there. Started normally, this ticket runs what's on it \
             outside the sandbox, with your access: files the repository's git hooks run, and \
             what {} loads as it starts (CLAUDE.md, .claude settings and hooks, .mcp.json).",
            tv.t.cli.label()
        )),
    ];
    // Where its last clone's commits are, when they aren't on the branch.
    if let Some(left) = pending.and_then(|w| w.left.as_deref()) {
        text.push(Line::from(format!("Also, {}.", untrusted::line(left))));
    }
    text.push(Line::from(""));
    let starts = match pending {
        Some(_) => "make its worktree and start it",
        None => "start it",
    };
    text.push(Line::from(format!("Once you've looked, press Enter to {starts}.")));
    let mut or = close_hint(tv);
    if tv.t.agent.is_none() && tv.t.cli.is_default() {
        or = format!("{} S to run it sandboxed, or {or}", prefix());
    }
    text.push(Line::from(Span::styled(format!("Or {or}."), dim())));
    f.render_widget(
        Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }),
        margins(area),
    );
}

/// The pane less two columns each side, so centred text that wraps doesn't run into its edges;
/// all of it on a narrow pane, which needs every column.
fn margins(area: Rect) -> Rect {
    if area.width < 40 { area } else { area.inner(Margin::new(2, 0)) }
}

/// `ctrl+a x to close the ticket`, or the agent.
fn close_hint(tv: &TicketView) -> String {
    let what = if tv.t.agent.is_some() { "agent" } else { "ticket" };
    format!("{} x to close the {what}", prefix())
}

/// The session's screen in the pane: running, or ended with a banner saying why.
fn draw_session(
    f: &mut Frame,
    app: &App,
    tv: &TicketView,
    parser: &std::sync::Arc<std::sync::Mutex<crate::session::Parser>>,
    area: Rect,
) {
    // Over its last screen: why the session ended, or that it's down for its CLI's usage limit.
    let banner = match () {
        _ if tv.ended() => Some(ended_banner(tv)),
        _ if app.waits_at_limit(tv) => Some(limit_banner(app, tv)),
        _ => None,
    };
    // Not one that's asleep either, whose last screen this is.
    let live = tv.session.as_ref().is_some_and(|s| !s.exited());
    // While text is selected, the session as it was then, so output can't move it.
    if let Some(snapshot) = app.selection.as_ref().and_then(|sel| sel.snapshot.as_ref()) {
        let view = snapshot.view();
        f.render_widget(
            PseudoTerminal::new(&view).cursor(Cursor::default().visibility(false)),
            area,
        );
    } else {
        let parser = crate::session::lock(parser);
        let screen = parser.screen();
        let scrolled = screen.scrollback();
        let typing = matches!(app.mode, Mode::Normal) || app.answer_takes_keys();
        let show_cursor = live && scrolled == 0 && typing && !app.prefix;
        let term = crate::term::Screen(screen);
        let term = PseudoTerminal::new(&term).cursor(Cursor::default().visibility(show_cursor));
        f.render_widget(term, area);
        // From here on, whatever is drawn over the pane must render `Clear` first, or its
        // cells keep the links and their forced widths (see `links::mark`).
        crate::links::mark(f.buffer_mut(), area, screen);
        // Under the header's badge (`scrolled_back`), over the oldest row in view.
        if scrolled > 0
            && let Some(hint) = transcript_hint(screen, tv.t.cli)
        {
            // A column clear of the pane's right edge, inside it however narrow.
            let w = (width(&hint) as u16).min(area.width.saturating_sub(1));
            let r = Rect { x: area.right().saturating_sub(w + 1), y: area.y, width: w, height: 1 };
            let style = Style::new().fg(Color::Black).bg(Color::Yellow);
            // Clear drops the links marked under it.
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(truncate(&hint, usize::from(w))).style(style), r);
        }
    }
    if let Some((lines, style)) = banner {
        // Under the last of its output, so the banner hides none of it while there's room.
        let parser = crate::session::lock(parser);
        let screen = parser.screen();
        let used = screen
            .rows(0, crate::term::size(screen).1)
            .take(usize::from(area.height))
            .enumerate()
            .filter(|(_, row)| !row.trim().is_empty())
            .last()
            .map_or(0, |(last, _)| last as u16 + 1);
        draw_banner(f, lines, style, area, used);
    }
}

/// What the pane says of a session down for its CLI's usage limit (`App::waits_at_limit`): the
/// limit, named, so one set long ago, or in the other unit, is known for what holds the
/// session; and what the session does. One that never started waits: nothing stopped it.
fn limit_notice(app: &App, tv: &TicketView) -> [String; 2] {
    let cli = tv.t.cli.label();
    let does = if tv.asleep { "is stopped" } else { "waits" };
    [
        format!("{cli} limit reached: {}", app.limit_said(tv.t.cli)),
        format!("{}'s session {does} until {cli} is under your limit again", tv.t.display()),
    ]
}

/// The limit's notice for a session stopped at it, to go with its last screen and not in its
/// place: what it last said is still there to read.
fn limit_banner(app: &App, tv: &TicketView) -> (Vec<Line<'static>>, Style) {
    let [reached, waits] = limit_notice(app, tv);
    let next = format!(
        "Enter starts it anyway · the limit is in Settings ({} ,), under General",
        prefix()
    );
    (
        vec![Line::from(reached.bold()), Line::from(waits), Line::from(next)],
        Style::new().fg(Color::Black).bg(Color::Yellow),
    )
}

/// Where the rest of the conversation is, for a view scrolled to the oldest row of a history that
/// has dropped rows: the CLI keeps it all. None on the alternate screen, which keeps no history.
fn transcript_hint(screen: &vt100::Screen, cli: Cli) -> Option<String> {
    let held = screen.scrollback_len();
    // vt100 doesn't count the rows it drops. A full history has dropped its oldest, or will with
    // the next row; one that a clear (ESC[3J) or a taller pane emptied a little shows no hint
    // until it fills again.
    let trimmed = held > 0 && held == screen.scrollback_capacity();
    (trimmed && screen.scrollback() == held && !screen.alternate_screen()).then(|| {
        format!(" Older output: {} shows {}'s full transcript ", cli.transcript_key(), cli.label())
    })
}

/// Why the session ended and what to do now.
fn ended_banner(tv: &TicketView) -> (Vec<Line<'static>>, Style) {
    let next = format!("Enter to resume · {}", close_hint(tv));
    let cli = tv.t.cli.label();
    match &tv.end {
        Some(End::ReaderCrashed) => (
            vec![
                Line::from(
                    format!(
                        "taskman stopped reading this session after an error; details in {}",
                        crate::store::panics_log()
                    )
                    .bold(),
                ),
                Line::from(next),
            ],
            Style::new().fg(Color::White).bg(Color::Red),
        ),
        end => {
            let how = match end {
                Some(End::Exited(Some(Exit::Code(code)))) if *code != 0 => {
                    format!("{cli} exited with code {code}")
                }
                Some(End::Exited(Some(Exit::Signal(signal)))) => {
                    format!("{cli} ended on a signal ({signal})")
                }
                _ => format!("{cli} exited"),
            };
            (
                vec![Line::from(format!("{how} · {next}"))],
                Style::new().fg(Color::Black).bg(Color::Yellow),
            )
        }
    }
}

/// A banner over a session's last screen, below row `used` of the pane, or at its top when the
/// output reaches further down: there it hides the oldest of it, not the last words.
fn draw_banner(f: &mut Frame, lines: Vec<Line<'static>>, style: Style, area: Rect, used: u16) {
    let banner = Paragraph::new(lines).style(style).wrap(Wrap { trim: true });
    let h = (banner.line_count(area.width) as u16).min(area.height);
    // A row between them when there's room, so it doesn't read as the CLI's last line.
    let y = match used {
        0 => area.y,
        _ if used + 1 + h <= area.height => area.y + used + 1,
        _ if used + h <= area.height => area.y + used,
        _ => area.y,
    };
    let r = Rect { x: area.x, y, width: area.width, height: h };
    // Clear drops the links marked under it.
    f.render_widget(Clear, r);
    f.render_widget(banner, r);
}

/// "selecting · Esc to resume" in a corner of the pane holding a selection, away from it.
pub(super) fn draw_selecting(f: &mut Frame, app: &App) {
    let Some(sel) =
        app.selection.as_ref().filter(|s| s.dragged() && matches!(app.mode, Mode::Normal))
    else {
        return;
    };
    let msg = " selecting · Esc to resume ";
    let w = (width(msg) as u16).min(sel.rect.width);
    let (start, end) = sel.span();
    let shown = crate::selection::on_screen(sel.rect, app.view_top(sel), start, end);
    // The top row unless that's where the selection starts, then the bottom one.
    let y = match shown {
        Some((from, to)) if from.y == sel.rect.y && to.y + 1 < sel.rect.bottom() => {
            sel.rect.bottom() - 1
        }
        _ => sel.rect.y,
    };
    let r = Rect { x: sel.rect.right().saturating_sub(w), y, width: w, height: 1 };
    // A panel's linked cells would keep their links under it (see `links::mark_coded`).
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(msg).style(Style::new().fg(Color::Black).bg(Color::Yellow)), r);
}

/// The count of other sessions waiting on you, for the footer's right side, in `room` columns: ▲
/// for those that ask you something, as `prefix w` lists them, and ● for finished turns. Short of
/// room, the finished turns go first, then the words. None when none is, or nothing fits.
fn waiting_on_you(app: &App, room: usize) -> Option<String> {
    let (needs, done) = app.wanting();
    let asks = format!("▲ {needs} {}", if needs == 1 { "needs you" } else { "need you" });
    let finished = format!("● {done} finished");
    let tries = match (needs, done) {
        (0, 0) => return None,
        (0, _) => vec![finished, format!("● {done}")],
        (_, 0) => vec![asks, format!("▲ {needs}")],
        _ => vec![format!("{asks} · {finished}"), asks, format!("▲ {needs}")],
    };
    tries.into_iter().map(|t| format!("{t} ")).find(|t| width(t) <= room)
}

/// A toast in the footer's row, the waiting count beside it. A message too long for the row wraps
/// onto the blank row above the footer where there is one; what still doesn't fit ends with where
/// to read it whole.
fn draw_toast(f: &mut Frame, app: &App, toast: &Toast, area: Rect) {
    let style = match toast.level {
        Level::Info | Level::Warn => Style::new().fg(yellow()),
        Level::Error => Style::new().fg(Color::Red).bold(),
    };
    let cols = usize::from(area.width);
    let right = waiting_on_you(app, cols.saturating_sub(8));
    // Room left of the count, with a space between.
    let room = cols - right.as_ref().map_or(0, |r| width(r) + 1);
    let msg = untrusted::line(&toast.msg);
    let p = prefix().short();
    let more = format!(" · {p} ~ lists it");
    let mut lines = vec![format!(" {msg}")];
    if width(&lines[0]) > room {
        let above = area.y > 0 && f.area().height >= super::FOOTER_GAP_MIN_H;
        let first = if above { cols } else { room };
        let mut wrapped = crate::util::wrap_words(&msg, first.saturating_sub(1)).into_iter();
        lines = vec![format!(" {}", wrapped.next().unwrap_or_default())];
        let rest = wrapped.collect::<Vec<_>>().join(" ");
        if above && !rest.is_empty() {
            let rest = format!(" {rest}");
            lines.push(if width(&rest) > room {
                truncate(&rest, room.saturating_sub(width(&more) + 1)) + &more
            } else {
                rest
            });
        } else if width(&lines[0]) > room || !rest.is_empty() {
            let cut = truncate(&lines[0], room.saturating_sub(width(&more) + 1));
            lines[0] = cut + &more;
        }
    }
    let bar = Style::new().bg(selection_bg());
    let last = lines.len() - 1;
    for (i, line) in lines.into_iter().enumerate() {
        let y = area.y - u16::try_from(last - i).unwrap_or(0);
        let mut spans = vec![Span::styled(line.clone(), style)];
        if i == last
            && let Some(r) = &right
        {
            let pad = cols.saturating_sub(width(&line) + width(r));
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(r.clone(), Style::new().fg(yellow()).bold()));
        }
        let row = Rect { y, height: 1, ..area };
        f.render_widget(Paragraph::new(Line::from(spans)).style(bar), row);
    }
}

/// The blank columns between the usage limits in the footer and what's either side of them: the
/// keys, and the count of sessions waiting.
const LIMITS_GAP: usize = 3;

pub(super) fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    // The needs-you view's keys, made only while it's open, which the line borrows.
    let (to_shown, choose, go, back, requests): (String, String, String, String, String);
    // The tiles' keys that name the prefix, made only while they show.
    let (next, layout, help): (String, String, String);
    let line = if app.prefix && matches!(app.mode, Mode::Answer(_)) {
        // The view's own commands; any other leaves it and runs.
        Line::from(vec![
            Span::styled(
                format!(" {} ", prefix()),
                Style::new().fg(Color::Black).bg(Color::Yellow).bold(),
            ),
            Span::raw(" ↑/↓ choose · Enter go to it · W back · Esc cancels"),
        ])
    } else if app.prefix {
        // In a session on the tiles, Esc after the prefix zooms out of it.
        let hint = match app.zoom() {
            Some(crate::app::tiles::Zoom::Session) => {
                " press a command key · ? help · Esc zooms out"
            }
            _ => " press a command key · ? help · Esc cancels",
        };
        Line::from(vec![
            Span::styled(
                format!(" {} ", prefix()),
                Style::new().fg(Color::Black).bg(Color::Yellow).bold(),
            ),
            Span::raw(hint),
        ])
    } else if let Some(hint) = app.reorder_hint() {
        Line::from(Span::styled(format!(" {hint}"), Style::new().fg(accent())))
    } else if let Some(toast) = &app.toast {
        return draw_toast(f, app, toast, area);
    } else if matches!(app.mode, Mode::Find(_)) && !app.find_picker() {
        // The box in the sidebar has no room for its keys; the picker lists its own.
        mode_keys(app, area.width, None, &FIND_FOOTER_KEYS)
    } else if let Mode::Answer(q) = &app.mode {
        let p = prefix().short();
        (choose, go, back) = (format!("{p} ↑/↓"), format!("{p} Enter"), format!("{p} W"));
        // The dialogs of what sessions ask taskman for wait for the view to close.
        let leaves = match app.requests_waiting() {
            0 => "back",
            1 => "back, to a request",
            n => {
                requests = format!("back, to {n} requests");
                &requests
            }
        };
        let queue_keys = [(&*choose, "choose"), (&*go, "go to it"), (&*back, leaves)];
        // Where the keys go, first: they reach a session only once it's armed.
        let first = match app.viewed() {
            None => None,
            Some(_) if q.arming.held() => Some(("keys", "held a moment")),
            Some(_) if app.answer_takes_keys() => {
                let name = app.in_view().map(|i| app.answer_name(i)).unwrap_or_default();
                to_shown = format!("go to {}", untrusted::line(&name));
                Some(("keys", to_shown.as_str()))
            }
            Some(_) => Some(("keys", "not sent: it isn't running here")),
        };
        // The way back drops last when the row is short; with none shown, it's all that works.
        let [choose, go, back] = queue_keys;
        let keys: Vec<_> = match first {
            Some(first) => vec![first, back, choose, go],
            None => vec![back],
        };
        mode_keys(app, area.width, Some(" needs you "), &keys)
    } else if app.session_hidden() && app.welcoming() && matches!(app.mode, Mode::Normal) {
        // The welcome screen's keys: there are no tiles to move over.
        let p = prefix().short();
        (next, layout, help) = (format!("{p} P"), format!("{p} L"), format!("{p} ?"));
        to_shown =
            app.welcome.cli().map_or("look again".into(), |c| format!("start {}", c.label()));
        let keys = [
            ("Enter", to_shown.as_str()),
            (&*next, "add a project"),
            (&*layout, "sidebar"),
            (&*help, "help"),
        ];
        mode_keys(app, area.width, None, &keys)
    } else if app.session_hidden() && matches!(app.mode, Mode::Normal) {
        // The tiles' own keys, by importance.
        let p = prefix().short();
        (next, layout, help) = (format!("{p} {p}"), format!("{p} L"), format!("{p} ?"));
        let mut keys = vec![("←↑↓→", "move"), ("Enter", "zoom in")];
        // A first click only points; the footer says how to open what it pointed at.
        if app.pointed_at_cursor() {
            keys.insert(0, ("Click again", "or Enter to open"));
        }
        if app.zoom() == Some(crate::app::tiles::Zoom::Project) {
            keys.push(("Esc", "zoom out"));
        }
        keys.extend([(&*next, "next waiting"), (&*layout, "sidebar"), (&*help, "help")]);
        mode_keys(app, area.width, None, &keys)
    } else if app.scrolling_back() && matches!(app.mode, Mode::Normal) {
        // By importance, each drawn only with those before it: the header's badge names Esc too.
        let keys = [("PgUp/PgDn ↑/↓ Home/End", "scroll"), ("other keys", "type"), ("Esc", "live")];
        mode_keys(app, area.width, Some(" scrollback "), &keys)
    } else {
        let key = Style::new().bold();
        let p = prefix().short();
        let mut v = vec![
            Span::styled(format!(" {p}"), key),
            Span::styled(" menu · ", dim()),
            Span::styled(format!("{p} {p}"), key),
            Span::styled(" next waiting · ", dim()),
            Span::styled(format!("{p} ?"), key),
            Span::styled(" help", dim()),
        ];
        let used: usize = v.iter().map(|s| width(&s.content)).sum();
        let cols = usize::from(area.width);
        // Right-aligned, like a status line's right side, and left out rather than run into
        // the keys.
        let right = waiting_on_you(app, cols.saturating_sub(used + 1));
        let taken = used + right.as_ref().map_or(0, |r| width(r));
        // The account's usage limits, left of the count: the first thing a short row leaves out.
        // With no count they end the row, a column in from its edge as the count is.
        let after = if right.is_some() { LIMITS_GAP } else { 1 };
        let limits = app
            .usage_line(crate::util::now(), cols.saturating_sub(taken + LIMITS_GAP + after))
            .map(|l| format!("{l}{}", " ".repeat(after)));
        let shown =
            right.as_ref().map_or(0, |r| width(r)) + limits.as_ref().map_or(0, |l| width(l));
        if shown > 0 {
            v.push(Span::raw(" ".repeat(cols - used - shown)));
        }
        if let Some(limits) = limits {
            v.push(Span::styled(limits, dim()));
        }
        if let Some(right) = right {
            v.push(Span::styled(right, Style::new().fg(yellow()).bold()));
        }
        Line::from(v)
    };
    // A full-width bar, as in tmux, so the panes end above a solid edge rather than above text.
    f.render_widget(Paragraph::new(line).style(Style::new().bg(selection_bg())), area);
}

/// The footer in a mode with keys of its own, such as keyboard scrollback (`App::scroll_key`):
/// its label, its keys, and the waiting count on the right. Short of room, the label goes first,
/// then the keys from the end.
fn mode_keys<'a>(
    app: &App,
    cols: u16,
    label: Option<&'a str>,
    keys: &[(&'a str, &'a str)],
) -> Line<'a> {
    let cols = usize::from(cols);
    let right = waiting_on_you(app, cols.saturating_sub(30));
    let room = cols - right.as_ref().map_or(0, |r| width(r) + 1);
    let shown = |n: usize| -> usize {
        keys[..n].iter().map(|(k, what)| 3 + width(k) + 1 + width(what)).sum::<usize>() - 2
    };
    let n = (1..=keys.len()).rev().find(|&n| shown(n) <= room).unwrap_or(1);
    let mut v = Vec::new();
    if let Some(label) = label
        && width(label) + shown(n) <= room
    {
        v.push(Span::styled(label, Style::new().fg(Color::Black).bg(Color::Yellow)));
    }
    for (i, (k, what)) in keys[..n].iter().enumerate() {
        v.push(Span::styled(if i == 0 { " " } else { " · " }, dim()));
        v.push(Span::styled(*k, Style::new().bold()));
        v.push(Span::styled(format!(" {what}"), dim()));
    }
    if let Some(r) = right {
        let used: usize = v.iter().map(|s| width(&s.content)).sum();
        v.push(Span::raw(" ".repeat(cols.saturating_sub(used + width(&r)))));
        v.push(Span::styled(r, Style::new().fg(yellow()).bold()));
    }
    Line::from(v)
}

/// The everyday commands after the prefix, shown while it waits for its key: a row for each kind,
/// by what the keys act on, in Help's order. Help lists every key; the footer names it and Esc.
pub(super) fn draw_prefix_menu(f: &mut Frame, footer: Rect, in_service: bool, sandbox: bool) {
    let again = format!("{} tab", prefix().short());
    // The quit dialog offers detach there.
    let quit = if in_service { "quit / detach" } else { "quit" };
    let groups: [(&str, &[(&str, &str)]); 8] = [
        ("New", &[("n", "ticket / agent"), ("P", "project"), ("A", "account")]),
        (
            "Go to",
            &[
                ("[ ]", "prev/next"),
                (&again, "next waiting"),
                ("w", "who needs you"),
                ("/", "find"),
            ],
        ),
        ("This ticket", &[("{ }", "move"), ("e", "rename or title"), ("x", "close")]),
        ("Open", &[("o", "ticket"), ("p", "PR"), ("l", "links")]),
        (
            "Session",
            &[
                ("R", "restart"),
                ("S", "sandbox / normal"),
                ("t", "to a terminal"),
                ("f", "fork"),
                ("W", "answer waiting"),
            ],
        ),
        ("Look back", &[("d", "what it did"), ("v", "history in $EDITOR"), ("PgUp", "scroll")]),
        (
            "Panels",
            &[
                ("j", "tracker"),
                ("c", "comments"),
                ("g", "GitHub"),
                ("b", "sidebar"),
                ("r", "refresh"),
            ],
        ),
        (
            "General",
            &[(",", "settings"), ("L", "layout"), ("~", "notices"), ("?", "help"), ("q", quit)],
        ),
    ];
    // The commands start a space after the longest title, and a group that doesn't fit the
    // screen goes on in a row of its own, under its first command.
    let indent = 1 + groups.iter().map(|(title, _)| width(title)).max().unwrap_or(0) + 1;
    let title_w = indent - 1;
    const GAP: usize = 3;
    // The box: a column of margin each side, its borders, and a space after the longest row.
    let room = usize::from(f.area().width).saturating_sub(2 + 2 + 1);
    let mut lines: Vec<Line> = Vec::new();
    for (title, items) in groups {
        let title = format!(" {title:<title_w$}");
        let mut v = vec![Span::styled(title, Style::new().bold())];
        let mut used = indent;
        for (k, what) in items.iter().filter(|(k, _)| sandbox || *k != "S") {
            let w = width(k) + 1 + width(what);
            if used > indent && used + GAP + w > room {
                lines.push(Line::from(std::mem::take(&mut v)));
                v.push(Span::raw(" ".repeat(indent)));
                used = indent;
            }
            if used > indent {
                v.push(Span::raw(" ".repeat(GAP)));
                used += GAP;
            }
            v.push(Span::styled(format!("{k} "), Style::new().fg(yellow()).bold()));
            v.push(Span::raw(*what));
            used += w;
        }
        lines.push(Line::from(v));
    }
    let w = lines.iter().map(|l| line_width(l) as u16).max().unwrap_or(40) + 1 + 2;
    let h = lines.len() as u16 + 2;
    let area = f.area();
    let r = Rect {
        x: area.x + 1,
        y: footer.y.saturating_sub(h),
        width: w.min(area.width.saturating_sub(2)),
        height: h.min(footer.y),
    };
    f.render_widget(Clear, r);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(yellow()));
    f.render_widget(Paragraph::new(lines).block(block), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;

    /// Short of room beside the waiting count, the find box's footer keeps Esc to the last.
    #[test]
    fn a_narrow_footer_keeps_esc_close() {
        let app = crate::app::test_support::acme_app();
        let text = |cols| mode_keys(&app, cols, None, &FIND_FOOTER_KEYS).to_string();
        assert!(text(120).starts_with(" Esc close · Enter go to it · ↑/↓ choose "));
        for cols in 12..120 {
            assert!(text(cols).starts_with(" Esc close"), "{cols}: {}", text(cols));
        }
        assert!(!text(50).contains("choose") && !text(25).contains("Enter"));
    }

    /// The hint shows at the oldest row of a full history only, names each CLI's key, and goes
    /// with a clear of the history and on the alternate screen.
    #[test]
    fn the_transcript_hint_shows_at_the_top_of_a_full_history() {
        let mut parser = vt100::Parser::new(crate::term::dim(2), crate::term::dim(20), 3);
        let top = |parser: &mut vt100::Parser, cli| {
            parser.screen_mut().set_scrollback(usize::MAX);
            let hint = transcript_hint(parser.screen(), cli);
            parser.screen_mut().set_scrollback(0);
            hint
        };
        parser.process(b"1\r\n2\r\n3\r\n");
        assert_eq!(parser.screen().scrollback_len(), 2);
        assert_eq!(top(&mut parser, Cli::Claude), None);
        parser.process(b"4\r\n5\r\n6\r\n");
        assert_eq!(
            top(&mut parser, Cli::Claude).as_deref(),
            Some(" Older output: ctrl+o shows Claude's full transcript ")
        );
        assert_eq!(
            top(&mut parser, Cli::Codex).as_deref(),
            Some(" Older output: ctrl+t shows Codex's full transcript ")
        );
        // A row short of the top.
        parser.screen_mut().set_scrollback(2);
        assert_eq!(transcript_hint(parser.screen(), Cli::Claude), None);
        parser.process(b"\x1b[3J");
        assert_eq!(top(&mut parser, Cli::Claude), None);
        parser.process(b"7\r\n8\r\n9\r\n10\r\n11\r\n");
        assert!(top(&mut parser, Cli::Claude).is_some());
        parser.process(b"\x1b[?1049h");
        assert_eq!(top(&mut parser, Cli::Claude), None);
    }

    /// The rest of a line cleared while underline is on: the blank cells take the background
    /// colour and nothing else (the vt100 fork's back colour erase), so no underline is drawn
    /// across them.
    #[test]
    fn cleared_cells_draw_no_underline() {
        use ratatui::style::Modifier;
        let mut parser = vt100::Parser::new(crate::term::dim(1), crate::term::dim(8), 0);
        parser.process(b"\x1b[4;44mabc\x1b[K");
        let area = Rect::new(0, 0, 8, 1);
        let mut buf = Buffer::empty(area);
        let screen = crate::term::Screen(parser.screen());
        ratatui::widgets::Widget::render(PseudoTerminal::new(&screen), area, &mut buf);
        for x in 0..3 {
            assert!(buf[(x, 0)].modifier.contains(Modifier::UNDERLINED), "column {x}");
        }
        for x in 3..8 {
            let cell = &buf[(x, 0)];
            assert!(!cell.modifier.contains(Modifier::UNDERLINED), "column {x} is underlined");
            assert_eq!(cell.bg, Color::Indexed(4), "column {x}");
        }
    }
}
