//! The sidebar: the projects, their cards, and the list's scrolling.

use super::{
    accent, dim, new_total, pr_spans, selection_bg, sidebar_badge, state_badge, working_glyph,
    yellow,
};
use crate::app::{App, Hit, Mode, Piece, TicketView};
use crate::keys::prefix;
use crate::untrusted;
use crate::util::{truncate, truncate_start, width};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

fn state_glyph(tv: &TicketView) -> Span<'static> {
    let b = state_badge(tv);
    let g: String = b.content.chars().next().unwrap_or(' ').to_string();
    Span::styled(g, b.style)
}

/// How far the sidebar's list is scrolled. On `App` for the session only, never saved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SidebarScroll {
    /// The list row at the top of the view. Clamped to the list as it's drawn, so a resize or a
    /// project folding never leaves room at the bottom while rows are hidden above.
    pub top: usize,
    /// The furthest `top` goes, as the list was last drawn.
    pub max: usize,
    /// The selection last scrolled into view, and whether the sidebar was folded then: when
    /// either changes, the list scrolls again, just enough to show the selected card.
    shown: Option<(usize, bool)>,
    /// A card was selected since the last draw (`App::select`): shown then even when it was
    /// selected already, after the wheel scrolled it out of view. A redraw alone keeps a
    /// scroll made with the wheel.
    pub asked: bool,
}

/// How many rows a wheel notch over the sidebar scrolls.
pub const SIDEBAR_STEP: usize = 2;

/// A row of the sidebar's list, the projects' headers and their cards, laid out whole before the
/// view is cut out of it.
struct SidebarRow {
    line: Line<'static>,
    hit: Option<Hit>,
    selected: bool,
    /// A card's row, or a folded project's header: what an edge row counts when it hides them.
    entry: bool,
    /// The row's ticket needs the user, or it's a folded project's header with one that does: an
    /// edge row hiding it shows ●.
    attention: bool,
    /// Likewise for a session that's working: an edge row hiding it shows the spinner, unless
    /// one it hides needs the user.
    working: bool,
}

/// What a row standing for sessions out of sight (a folded project's header, an edge row of the
/// sidebar or the find picker) ends with: ● when one needs the user, which matters more, else the
/// working cards' spinner when one is working.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mark {
    Attention,
    Working,
}

impl Mark {
    pub(super) fn of(attention: bool, working: bool) -> Option<Mark> {
        if attention {
            Some(Mark::Attention)
        } else if working {
            Some(Mark::Working)
        } else {
            None
        }
    }

    fn span(self) -> Span<'static> {
        match self {
            Mark::Attention => Span::styled("●", Style::new().fg(yellow()).bold()),
            Mark::Working => working_glyph(),
        }
    }
}

pub(super) fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::new().borders(Borders::RIGHT).border_style(dim());
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.sidebar_hits.clear();
    if matches!(app.mode, Mode::Answer(_)) {
        return draw_answer(f, app, inner);
    }
    let collapsed = app.prefs.sidebar_collapsed || app.areas.sidebar_folded;

    // The find box takes the title's rows, unless it's the picker over the screen.
    let mut narrowed = None;
    if let Mode::Find(j) = &app.mode
        && !app.find_picker()
    {
        let cards = app.find_matches(&j.query);
        narrowed = Some(Narrowed { focus: cards.get(j.at).copied(), cards });
        draw_find_box(f, &j.query, inner);
    } else {
        draw_title(f, app, inner);
    }

    // The list starts under the title and its notice, and keeps the sidebar's last row blank.
    let view = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: inner.height.saturating_sub(3),
    };
    let w = inner.width as usize;
    let rows = sidebar_rows(app, w, collapsed, narrowed.as_ref());
    let view_h = view.height as usize;
    let sel = narrowed.as_ref().map_or(Some(app.sel), |n| n.focus);
    // A project moving is folded, its card hidden: the header is what stays in view.
    let moving = app
        .moving_projects()
        .then(|| sel.and_then(|s| app.tickets.get(s)).and_then(|tv| app.project_of(&tv.t)))
        .flatten();
    let scroll = &mut app.sidebar_scroll;
    if scroll.shown != sel.map(|sel| (sel, collapsed)) || scroll.asked {
        scroll.shown = sel.map(|sel| (sel, collapsed));
        scroll.asked = false;
        let is_card = |r: &SidebarRow| match moving {
            Some(p) => r.hit == Some(Hit::Project(p)),
            None => sel.is_some() && r.hit == sel.map(Hit::Ticket),
        };
        if let Some(start) = rows.iter().position(is_card) {
            let end = start + rows[start..].iter().take_while(|r| is_card(r)).count();
            // Its project's header comes along only when the card is the project's first, right
            // under it: for any other, stepping up past the top edge would jump to the header
            // each time and lose the user's place.
            let header = rows[..start]
                .iter()
                .rposition(|r| r.hit.is_some())
                .filter(|&h| matches!(rows[h].hit, Some(Hit::Project(_))));
            scroll.top = scroll_to_show(scroll.top, rows.len(), view_h, start..end, header);
        }
    }
    scroll.max = rows.len().saturating_sub(view_h);
    scroll.top = scroll.top.min(scroll.max);
    let top = scroll.top;
    let (first, end) = shown_rows(top, rows.len(), view_h);

    // What an edge row stands for: the entries hidden past it, and whether one needs the user or
    // is working.
    let hidden = |rows: &[SidebarRow]| {
        let mut entries: Vec<Hit> = rows.iter().filter(|r| r.entry).filter_map(|r| r.hit).collect();
        entries.dedup();
        let mark = Mark::of(rows.iter().any(|r| r.attention), rows.iter().any(|r| r.working));
        (entries.len(), mark)
    };
    let above = (first > 0).then(|| hidden(&rows[..first]));
    let below = (end < rows.len()).then(|| hidden(&rows[end..]));
    let sel_bg = Style::new().bg(selection_bg());
    let bottom = view.bottom();
    let mut y = view.y;
    if let Some((n, mark)) = above
        && y < bottom
    {
        let r = Rect { y, height: 1, ..view };
        f.render_widget(Paragraph::new(more_line("↑", n, mark, w)), r);
        y += 1;
    }
    for row in rows.into_iter().skip(first).take(end - first) {
        if y >= bottom {
            break;
        }
        let r = Rect { y, height: 1, ..view };
        let mut para = Paragraph::new(row.line);
        if row.selected {
            para = para.style(sel_bg);
        }
        f.render_widget(para, r);
        // A card's rows make one hit, so clicks land on it wherever it's scrolled to.
        if let Some(hit) = row.hit {
            match app.sidebar_hits.last_mut() {
                Some((rect, h)) if *h == hit && rect.bottom() == y => rect.height += 1,
                _ => app.sidebar_hits.push((r, hit)),
            }
        }
        y += 1;
    }
    if let Some((n, mark)) = below
        && y < bottom
    {
        let r = Rect { y, height: 1, ..view };
        f.render_widget(Paragraph::new(more_line("↓", n, mark, w)), r);
    }
    // The line a dragged card would land on, from the hits just made.
    app.retarget();
    if let Some(t) = app.drag.as_ref().and_then(|d| d.target)
        && (view.y..bottom).contains(&t.line)
    {
        let r = Rect { y: t.line, height: 1, ..view };
        let on_card = app.sidebar_hits.iter().any(|(c, _)| c.contains(Position::new(r.x, r.y)));
        if on_card {
            // No blank row to draw on, as in the folded sidebar: underline the card's last row.
            let cell = f.buffer_mut();
            for x in r.x..r.right() {
                cell[(x, r.y)].modifier.insert(Modifier::UNDERLINED);
                cell[(x, r.y)].set_fg(accent());
            }
        } else {
            let line = format!(" {}", "━".repeat(w.saturating_sub(2)));
            f.render_widget(Paragraph::new(line).style(Style::new().fg(accent())), r);
        }
    }
}

/// The needs-you view's list in the sidebar's place (`app::answer`): each session waiting on you,
/// longest first, on two rows (its key or agent name and how long; why and what it asks), the one
/// the pane shows highlighted. What a session asks is its own text: through `untrusted`.
fn draw_answer(f: &mut Frame, app: &mut App, inner: Rect) {
    let rows = app.queue();
    let shown = app.answer_shown().and_then(|i| rows.iter().position(|&r| r == i));
    let w = usize::from(inner.width);
    let title = Line::from(vec![
        Span::styled(" Needs you", Style::new().fg(yellow()).bold()),
        Span::styled(format!(" · {}", rows.len()), dim()),
    ]);
    f.render_widget(Paragraph::new(title), Rect { height: 1, ..inner });
    let view = Rect { y: inner.y + 2, height: inner.height.saturating_sub(3), ..inner };
    if rows.is_empty() {
        let line = Line::from(Span::styled(truncate(" Nothing now", w), dim()));
        f.render_widget(Paragraph::new(line), Rect { height: 1.min(view.height), ..view });
        return;
    }
    let view_h = usize::from(view.height);
    // Two rows a session; past the room, a row each edge says how many more there are.
    let fit =
        if rows.len() * 2 <= view_h { rows.len() } else { (view_h.saturating_sub(2) / 2).max(1) };
    let Mode::Answer(q) = &mut app.mode else { return };
    if let Some(at) = shown
        && q.scrolled_to != Some(at)
    {
        q.scrolled_to = Some(at);
        if at < q.top {
            q.top = at;
        } else if at >= q.top + fit {
            q.top = at + 1 - fit;
        }
    }
    q.top = q.top.min(rows.len() - fit);
    let top = q.top;
    let sel_bg = Style::new().bg(selection_bg());
    let mut y = view.y;
    // A row at `y`, moved on, while the view has room.
    let row_at = |f: &mut Frame, y: &mut u16, line: Line<'static>, style: Style| {
        if *y < view.bottom() {
            f.render_widget(Paragraph::new(line).style(style), Rect { y: *y, height: 1, ..view });
            *y += 1;
        }
    };
    if top > 0 {
        row_at(f, &mut y, more_line("↑", top, Some(Mark::Attention), w), Style::new());
    }
    let mut hits = Vec::new();
    for (n, &i) in rows.iter().enumerate().skip(top).take(fit) {
        let tv = &app.tickets[i];
        let label = match tv.t.agent {
            Some(_) => format!("✦ {}", tv.t.display()),
            None => tv.t.key.clone(),
        };
        let age = tv.status.waiting_since.map_or_else(String::new, crate::util::ago);
        let room = w.saturating_sub(width(&age) + 3);
        let label = truncate(&untrusted::line(&label), room);
        let pad = w.saturating_sub(1 + width(&label) + width(&age) + 1);
        let first = Line::from(vec![
            Span::styled(format!(" {label}"), Style::new().bold()),
            Span::raw(" ".repeat(pad)),
            Span::styled(age, Style::new().fg(yellow()).bold()),
        ]);
        let why = if tv.status.permission { "permission" } else { "question" };
        let project = app.project_of(&tv.t).map(|p| app.projects[p].name.as_str()).unwrap_or("");
        let ask = match (&tv.status.tool, &tv.status.input) {
            (Some(tool), Some(input)) => format!("{tool}: {input}"),
            (None, Some(input)) => input.clone(),
            _ => tv.status.message.clone(),
        };
        let second = untrusted::line(&format!("{why} · {project} · {ask}"));
        let second =
            Line::from(Span::styled(format!(" {}", truncate(&second, w.saturating_sub(1))), dim()));
        let style = if Some(n) == shown { sel_bg } else { Style::new() };
        let start = y;
        row_at(f, &mut y, first, style);
        row_at(f, &mut y, second, style);
        if y > start {
            hits.push((Rect { y: start, height: y - start, ..view }, Hit::Ticket(i)));
        }
    }
    let below = rows.len() - top - fit;
    if below > 0 {
        row_at(f, &mut y, more_line("↓", below, Some(Mark::Attention), w), Style::new());
    }
    app.sidebar_hits = hits;
}

/// The version the title shows: 0.0.0 in the unit tests, so that a release changes neither a
/// snapshot nor the work drawing does (`ui::work`), which a longer version would.
const VERSION: &str = if cfg!(test) { "0.0.0" } else { env!("CARGO_PKG_VERSION") };

/// The name, then the version in grey (a terminal can't do a smaller font); the version is
/// dropped when the collapsed sidebar has no room for it. A new release is on the line under it.
fn draw_title(f: &mut Frame, app: &App, inner: Rect) {
    let version = format!(" v{VERSION}");
    let mut title = vec![Span::styled(" taskman", Style::new().bold())];
    if inner.width as usize >= 8 + width(&version) {
        title.push(Span::styled(version, dim()));
    }
    f.render_widget(Paragraph::new(Line::from(title)), Rect { height: 1, ..inner });
    if let Some(n) = app.updater.notice(app.config.auto_update)
        && inner.height > 1
    {
        let room = (inner.width as usize).saturating_sub(1);
        let text = truncate(&crate::update::notice_text(&n, room), room);
        let line = Line::from(Span::styled(format!(" {text}"), Style::new().fg(accent())));
        f.render_widget(Paragraph::new(line), Rect { y: inner.y + 1, height: 1, ..inner });
    }
}

/// The find box: what's typed on the title's row, with the cursor after it, or what it finds
/// while nothing is. The footer lists its keys.
fn draw_find_box(f: &mut Frame, query: &str, inner: Rect) {
    let room = (inner.width as usize).saturating_sub(4);
    let shown = truncate_start(&untrusted::line(query), room);
    // A cell after the cursor, so a block cursor doesn't cover its first letter.
    let typed = if query.is_empty() {
        Span::styled(
            format!(" {}", truncate("key, title, name or project", room.saturating_sub(1))),
            dim(),
        )
    } else {
        Span::raw(shown.clone())
    };
    let line = Line::from(vec![Span::styled(" / ", Style::new().fg(accent()).bold()), typed]);
    f.render_widget(Paragraph::new(line), Rect { height: 1, ..inner });
    f.set_cursor_position((inner.x + 3 + width(&shown) as u16, inner.y));
}

/// The sidebar while the find box is open: only these cards, folded projects open, and the
/// highlighted one in place of the selection.
struct Narrowed {
    cards: Vec<usize>,
    focus: Option<usize>,
}

/// The sidebar's list: each project's header, then its cards, with the rows between them, as
/// `draw_sidebar` lays them out `w` wide. Trailing blank rows are dropped, so the list ends on
/// its last card.
fn sidebar_rows(
    app: &App,
    w: usize,
    collapsed: bool,
    narrowed: Option<&Narrowed>,
) -> Vec<SidebarRow> {
    let plain = |line: Line<'static>| SidebarRow {
        line,
        hit: None,
        selected: false,
        entry: false,
        attention: false,
        working: false,
    };
    let blank = || plain(Line::default());
    // Every project shows folded while one is moved, so each step passes one project.
    let all_folded = app.moving_projects();
    let mine = app.tickets.get(app.sel).and_then(|tv| app.project_of(&tv.t));
    let held = |p: usize| match app.dragged() {
        Some(Piece::Project(repo)) => app.projects[p].repo == *repo,
        _ => false,
    };
    let mut rows: Vec<SidebarRow> = Vec::new();
    for (p, proj) in app.projects.iter().enumerate() {
        let mut members = app.members(p);
        if let Some(n) = narrowed {
            members.retain(|i| n.cards.contains(i));
            if members.is_empty() {
                continue;
            }
        }
        let folded = (proj.collapsed || all_folded) && narrowed.is_none();
        // Group header: ▾ name   (folded: ▸ name (3) ……… ●, or the spinner)
        let arrow = if folded { "▸ " } else { "▾ " };
        let count = if folded { format!(" ({})", members.len()) } else { String::new() };
        let waiting = folded && members.iter().any(|&i| app.tickets[i].needs_attention());
        let working = folded && members.iter().any(|&i| app.tickets[i].working());
        let mark = Mark::of(waiting, working);
        // The mark ends one column from the edge, where the cards' badges end. A folded header
        // with sessions keeps its columns while it shows no mark, so the name stays put as they
        // start and stop; one with none can't show a mark.
        let keep = folded && !members.is_empty();
        let room = w.saturating_sub(2 + width(&count) + if keep { 3 } else { 0 });
        let name_style = if held(p) { dim() } else { Style::new().bold() };
        let name = truncate(&proj.name, room);
        let used = 2 + width(&name) + width(&count);
        let mut header = vec![
            Span::styled(arrow, dim()),
            Span::styled(name, name_style),
            Span::styled(count.clone(), dim()),
        ];
        if let Some(mark) = mark {
            header.push(Span::raw(" ".repeat(w.saturating_sub(used + 2).max(1))));
            header.push(mark.span());
        }
        rows.push(SidebarRow {
            line: Line::from(header),
            hit: Some(Hit::Project(p)),
            // The project being moved with the keys, among the others folded.
            selected: all_folded && mine == Some(p) && app.dragged().is_none(),
            entry: folded,
            attention: waiting,
            working,
        });
        if folded {
            rows.push(blank());
            continue;
        }
        if !collapsed {
            let rule = "─".repeat(w.saturating_sub(2));
            rows.push(plain(Line::from(vec![Span::raw(" "), Span::styled(rule, dim())])));
        }
        if members.is_empty() {
            if !collapsed {
                let empty = if proj.tracker.is_some() {
                    format!("   no tickets · {} n", prefix().short())
                } else {
                    format!("   no agents · {} n", prefix().short())
                };
                rows.push(plain(Line::from(Span::styled(empty, dim()))));
            }
            rows.push(blank());
            continue;
        }

        for &i in &members {
            let tv = &app.tickets[i];
            let selected = Some(i) == narrowed.map_or(Some(app.sel), |n| n.focus);
            let agent = tv.t.agent.is_some();
            let title = if collapsed { None } else { tv.title() };
            // ┃ joins across lines, so the selected card reads as one block.
            let marker = if selected {
                Span::styled("┃", Style::new().fg(accent()))
            } else {
                Span::raw(" ")
            };
            let key_style =
                if selected { Style::new().fg(accent()).bold() } else { Style::new().bold() };
            let mut lines: Vec<Line> = Vec::new();
            if collapsed {
                let label = if agent { format!("✦{}", tv.t.display()) } else { tv.t.key.clone() };
                lines.push(Line::from(vec![
                    marker,
                    Span::styled(truncate(&label, w.saturating_sub(3)), key_style),
                    Span::raw(" "),
                    state_glyph(tv),
                ]));
            } else {
                let badge = sidebar_badge(tv);
                let label =
                    if agent { format!("✦ {}", tv.t.display()) } else { tv.t.key.clone() };
                // The badge keeps its width and ends one column from the edge; the name gets
                // the rest.
                let badge_w = width(&badge.content);
                let label = truncate(&label, w.saturating_sub(2 + 1 + badge_w + 1));
                let used = 2 + width(&label) + badge_w;
                let pad = " ".repeat(w.saturating_sub(used + 1).max(1));
                lines.push(Line::from(vec![
                    marker.clone(),
                    Span::raw(" "),
                    Span::styled(label, key_style),
                    Span::raw(pad),
                    badge,
                ]));
                let new = if selected { None } else { new_total(tv) };
                if let Some(title) = &title {
                    let title_style = if selected { Style::new() } else { dim() };
                    let mut row = vec![marker.clone(), Span::raw(" ")];
                    let mut room = w.saturating_sub(3);
                    if let Some(new) = &new {
                        let tag = format!("{new} · ");
                        room = room.saturating_sub(width(&tag));
                        row.push(Span::styled(tag, Style::new().fg(yellow()).bold()));
                    }
                    row.push(Span::styled(truncate(&untrusted::line(title), room), title_style));
                    lines.push(Line::from(row));
                } else if !agent && tv.missing_title(&app.access(&tv.t)) {
                    let hint = Span::styled(
                        no_title_hint(w.saturating_sub(3), &prefix().short()),
                        yellow(),
                    );
                    lines.push(Line::from(vec![marker.clone(), Span::raw(" "), hint]));
                }
                // Agents have no PR line: a name, and a title when Claude has set one.
                if !agent {
                    let mut pr = vec![marker, Span::raw(" ")];
                    if title.is_none()
                        && let Some(new) = &new
                    {
                        pr.push(Span::styled(
                            format!("{new} · "),
                            Style::new().fg(yellow()).bold(),
                        ));
                    }
                    let summary = pr_spans(app, tv);
                    match &tv.t.branch {
                        // Without GitHub, the branch in its place.
                        Some(b) if summary.is_empty() => {
                            pr.push(Span::styled(untrusted::line(b), dim()));
                        }
                        _ => pr.extend(summary),
                    }
                    lines.push(Line::from(pr));
                }
            }
            let (attention, working) = (tv.needs_attention(), tv.working());
            // The card being dragged stays where it is, dimmed.
            let lifted =
                matches!(app.dragged(), Some(Piece::Card((repo, key))) if tv.t.is(repo, key));
            rows.extend(lines.into_iter().map(|mut line| {
                if lifted {
                    for span in &mut line.spans {
                        span.style = span.style.fg(Color::DarkGray).add_modifier(Modifier::DIM);
                    }
                }
                SidebarRow {
                    line,
                    hit: Some(Hit::Ticket(i)),
                    selected,
                    entry: true,
                    attention,
                    working,
                }
            }));
            if !collapsed {
                rows.push(blank());
            }
        }
        if collapsed {
            rows.push(blank());
        }
    }
    if rows.is_empty() && narrowed.is_some() {
        rows.push(plain(Line::from(Span::styled("   No matches", dim()))));
    }
    while rows.last().is_some_and(|r| r.hit.is_none() && r.line.spans.is_empty()) {
        rows.pop();
    }
    rows
}

/// The title row of a card whose tracker gave it no title (`TicketView::missing_title`), `room`
/// wide, with `prefix` the prefix as hints write it: says so, and names the key whose form gives it
/// one and says why it has none. Shorter for a longer prefix, as the key is the way on.
fn no_title_hint(room: usize, prefix: &str) -> String {
    let key = format!("{prefix} e");
    let hints = [format!("⚠ no tracker title · {key}"), format!("⚠ no title · {key}")];
    hints
        .into_iter()
        .find(|hint| width(hint) <= room)
        .unwrap_or_else(|| truncate("⚠ no tracker title", room))
}

/// The rows a view `view_h` tall shows of `total`, from row `top`: an edge row with rows beyond
/// it says how many instead (`more_line`), so the content starts one row in at the top when
/// scrolled and stops one row short at the bottom while the list goes on.
pub(super) fn shown_rows(top: usize, total: usize, view_h: usize) -> (usize, usize) {
    let first = top + usize::from(top > 0);
    let end = if top + view_h < total { (top + view_h).saturating_sub(1) } else { total };
    (first.min(total), end.max(first).min(total))
}

/// The row to scroll to so that rows `want` (a card) show whole, with row `header` (its project's,
/// given when the card is the project's first) above them when there's room, moving `top` only
/// as far as that takes: not at all while the card is in view. A card taller than the view shows
/// from its first row. The Settings and links lists scroll with it too, a section's or group's
/// heading as the header.
pub(super) fn scroll_to_show(
    top: usize,
    total: usize,
    view_h: usize,
    want: std::ops::Range<usize>,
    header: Option<usize>,
) -> usize {
    let max_top = total.saturating_sub(view_h);
    // The tops that show `want` whole: a contiguous run, as both edges move with the top.
    let fitting = |want: std::ops::Range<usize>| {
        let lo = (0..=max_top).find(|&t| shown_rows(t, total, view_h).1 >= want.end)?;
        let hi = (0..=max_top).rev().find(|&t| shown_rows(t, total, view_h).0 <= want.start)?;
        (lo <= hi).then_some((lo, hi))
    };
    let Some((lo, hi)) = fitting(want.clone()) else {
        return want.start.saturating_sub(1).min(max_top);
    };
    if (lo..=hi).contains(&top) {
        return top;
    }
    let (lo, hi) = header.and_then(|h| fitting(h..want.end)).unwrap_or((lo, hi));
    top.clamp(lo, hi)
}

/// An edge row where the list goes on past the view: how many entries (cards, folded projects)
/// are hidden there, the arrow alone when only an open project's header is, with `mark` for what
/// they hide.
pub(super) fn more_line(
    arrow: &str,
    entries: usize,
    mark: Option<Mark>,
    w: usize,
) -> Line<'static> {
    let text = if entries > 0 { format!(" {arrow} {entries} more") } else { format!(" {arrow}") };
    let used = width(&text);
    let mut spans = vec![Span::styled(text, dim())];
    if let Some(mark) = mark {
        spans.push(Span::raw(" ".repeat(w.saturating_sub(used + 2).max(1))));
        spans.push(mark.span());
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{acme_app, lay_out};
    use crate::util::line_width;
    use proptest::prelude::*;

    #[test]
    fn the_no_title_hint_fits_and_keeps_the_key() {
        // A full-width card has 26 columns.
        assert_eq!(no_title_hint(26, "^a"), "⚠ no tracker title · ^a e");
        // The longest prefix keeps its key.
        assert_eq!(no_title_hint(26, "^space"), "⚠ no title · ^space e");
        for p in crate::keys::Prefix::ALL {
            let hint = no_title_hint(26, &p.short());
            assert!(hint.ends_with(&format!("{} e", p.short())) && width(&hint) <= 26, "{hint}");
        }
        // Narrower than any of them, it says what it can.
        assert_eq!(no_title_hint(10, "^a"), "⚠ no trac…");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// A title of any kind or length stays on its row, inside the card.
        #[test]
        fn a_title_never_widens_its_card(label in "(\\PC|[\\x00-\\x1f]|[界🦀]){0,80}") {
            let mut app = acme_app();
            lay_out(&mut app, 160, 40);
            let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
            app.tickets[i].t.label = Some(label);
            // The sidebar's width inside its border.
            for row in sidebar_rows(&app, 29, false, None) {
                prop_assert!(line_width(&row.line) <= 29, "{:?}", row.line);
            }
        }
    }

    /// notes is folded: its header's name is cut the same whether its session needs you, is
    /// working or is idle, so it never moves as turns start and stop. In the folded sidebar,
    /// where it's cut.
    #[test]
    fn a_folded_headers_name_stays_put_as_its_mark_comes_and_goes() {
        use crate::app::AgentState;
        let mut app = acme_app();
        let i = app.tickets.iter().position(|tv| tv.t.key == "notes-writer").unwrap();
        // The name as drawn, and the mark after it.
        let header = |app: &App| {
            let rows = sidebar_rows(app, 12, true, None);
            let notes = rows.iter().find(|r| r.line.to_string().starts_with("▸ no")).unwrap();
            let name: String = notes.line.spans[..3].iter().map(|s| s.content.as_ref()).collect();
            let mark = notes.line.spans.get(4).map(|s| s.content.to_string());
            (name, mark)
        };
        let spins = |mark: &Option<String>| {
            mark.as_deref().is_some_and(|m| crate::ui::SPINNER.contains(&m))
        };
        app.tickets[i].status.state = AgentState::Needs;
        let (name, mark) = header(&app);
        assert_eq!((name.as_str(), mark.as_deref()), ("▸ no… (1)", Some("●")));
        app.tickets[i].status.state = AgentState::Working;
        let (name, mark) = header(&app);
        assert!(name == "▸ no… (1)" && spins(&mark), "{name} {mark:?}");
        app.tickets[i].status.state = AgentState::Idle;
        assert_eq!(header(&app), ("▸ no… (1)".to_string(), None));
    }

    #[test]
    fn sidebar_edge_rows_stand_for_the_rows_hidden_past_them() {
        // Everything fits: no edge rows.
        assert_eq!(shown_rows(0, 10, 20), (0, 10));
        assert_eq!(shown_rows(0, 20, 20), (0, 20));
        // Scrolled: the top row says what's above and the bottom row what's below, while there
        // is something.
        assert_eq!(shown_rows(0, 30, 20), (0, 19));
        assert_eq!(shown_rows(5, 30, 20), (6, 24));
        assert_eq!(shown_rows(10, 30, 20), (11, 30));
        // A view too small for its edge rows shows nothing rather than overflowing.
        assert_eq!(shown_rows(5, 30, 1), (6, 6));
        assert_eq!(shown_rows(5, 30, 0), (6, 6));
        assert_eq!(shown_rows(0, 30, 0), (0, 0));
    }

    #[test]
    fn sidebar_scrolls_just_enough_to_show_the_selection() {
        // 50 rows, 20 in view; the card at rows 30..33 under its project's header at row 20.
        let to =
            |top, want: std::ops::Range<usize>, header| scroll_to_show(top, 50, 20, want, header);
        // Below the view: the card ends on the row above the "more" row.
        assert_eq!(to(0, 30..33, Some(20)), 14);
        // In view already: nothing moves, header shown or not.
        assert_eq!(to(14, 30..33, Some(20)), 14);
        assert_eq!(to(25, 30..33, Some(20)), 25);
        // Above the view: the card starts under the "more" row ...
        assert_eq!(to(40, 30..33, None), 29);
        // ... with its header above it when it's the project's first and there's room.
        assert_eq!(to(40, 30..33, Some(20)), 19);
        assert_eq!(to(40, 30..33, Some(5)), 29);
        // The first card: the list starts at the top, no "more" row above.
        assert_eq!(to(40, 1..4, Some(0)), 0);
        // The last card: the list ends at the bottom, no "more" row below.
        assert_eq!(to(0, 47..50, Some(20)), 30);
        // A card taller than the view shows from its first row.
        assert_eq!(scroll_to_show(0, 50, 3, 30..33, None), 29);
        assert_eq!(shown_rows(29, 50, 3), (30, 31));
        // A list that fits never scrolls.
        assert_eq!(scroll_to_show(0, 10, 20, 6..9, Some(0)), 0);
    }
}
