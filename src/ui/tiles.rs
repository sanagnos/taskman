//! The Tiles layout's screens (`app::tiles`): every project as a tile, one project's agents and
//! tickets as cards, and the breadcrumb over a session shown at the full width. Each reads the
//! sessions as the sidebar does: the same badges, titles and PR summaries.

use super::{accent, asks, dim, pr_spans, selection_bg, sidebar_badge, yellow};
use crate::app::tiles::{Counts, Zoom, cells, urgent};
use crate::app::{App, Hit, TicketView};
use crate::github::{CheckState, Decision, PrState};
use crate::keys::prefix;
use crate::untrusted;
use crate::util::{truncate, width};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

/// The narrowest a project's tile gets before the grid drops a column.
const TILE_MIN_W: u16 = 34;
/// The narrowest a card gets before the grid drops a column.
const CARD_MIN_W: u16 = 30;
/// A tile's or card's rows: three of text inside its border.
const CELL_H: u16 = 5;
/// The columns between two tiles side by side.
const GAP: u16 = 1;
/// The narrowest header that shows the breadcrumb before the session's own.
const CRUMBS_MIN_W: u16 = 70;

/// The tiles or the cards, over `area`: the screen above the footer.
pub(super) fn draw_tiles(f: &mut Frame, app: &mut App, area: Rect) {
    app.follow_cursor();
    app.tiles.hits.clear();
    app.tiles.crumbs.clear();
    // The bar, a blank row, and the grid with a column of margin each side: rows of fixed height,
    // so no layout solver, whose first solve on a thread allocates more or less from run to run.
    let bar = Rect { height: area.height.min(1), ..area };
    draw_bar(f, app, bar);
    let below = area.height.saturating_sub(2);
    let grid = Rect::new(area.x + 1, area.y + 2, area.width.saturating_sub(2), below);
    match app.zoom() {
        Some(Zoom::Project) => draw_cards(f, app, grid),
        _ => draw_projects(f, app, grid),
    }
}

/// The top row: where the view is, each level before this one a click away.
fn draw_bar(f: &mut Frame, app: &mut App, area: Rect) {
    let mut left = vec![Span::raw(" ")];
    let mut x = area.x + 1;
    let crumb = |text: String, style: Style, x: &mut u16, spans: &mut Vec<Span<'static>>| {
        let w = width(&text) as u16;
        let r = Rect::new(*x, area.y, w, 1);
        *x += w;
        spans.push(Span::styled(text, style));
        r
    };
    match app.zoom() {
        Some(Zoom::Project) => {
            let r = crumb("All projects".into(), dim(), &mut x, &mut left);
            app.tiles.crumbs.push((r, Zoom::All));
            crumb(" › ".into(), dim(), &mut x, &mut left);
            let name = app.tile_project().map(|p| app.projects[p].name.clone()).unwrap_or_default();
            crumb(truncate(&untrusted::line(&name), 40), Style::new().bold(), &mut x, &mut left);
        }
        _ => {
            crumb("Tiles · ".into(), dim(), &mut x, &mut left);
            crumb("All projects".into(), Style::new().bold(), &mut x, &mut left);
        }
    }
    f.render_widget(Paragraph::new(Line::from(left)).style(Style::new().bg(selection_bg())), area);
}

/// Where each cell of a grid goes, and its sections' headings: `sections` each start a row of
/// their own under their heading, scrolled to show `top`'s row of cells.
struct Grid {
    /// Each cell shown, by its place in the grid, and where it's drawn.
    cells: Vec<(usize, Rect)>,
    headings: Vec<(Rect, &'static str)>,
    /// Rows of cells hidden above and below.
    above: usize,
    below: usize,
}

/// Lays out `sections` (each a heading, if any, and its count of cells) in `area`, `cols` to a
/// row, from cell row `top`. Moves `top` to show the cursor's row when `follow`, and never so far
/// that room is left at the bottom while rows are hidden above.
fn grid(
    sections: &[(Option<&'static str>, usize)],
    cols: usize,
    area: Rect,
    top: &mut usize,
    cursor: usize,
    follow: bool,
) -> Grid {
    let counts: Vec<usize> = sections.iter().map(|s| s.1).collect();
    let at = cells(&counts, cols);
    let rows = at.last().map_or(0, |c| c.0 + 1);
    // The bands top to bottom: a heading, or a row of cells. Each row's band, and the first cell
    // of each row, so nothing below searches: a project of thousands of tickets lays out in
    // time linear in them, and only the rows in view are walked more than once.
    let mut bands: Vec<Result<&'static str, usize>> = Vec::new();
    let mut band_of = Vec::with_capacity(rows);
    let mut row = 0;
    for &(heading, n) in sections.iter().filter(|s| s.1 > 0) {
        if let Some(h) = heading {
            bands.push(Ok(h));
        }
        for _ in 0..n.div_ceil(cols.max(1)) {
            band_of.push(bands.len());
            bands.push(Err(row));
            row += 1;
        }
    }
    let mut first_cell = vec![at.len(); rows + 1];
    for (i, c) in at.iter().enumerate().rev() {
        first_cell[c.0] = i;
    }
    let band_h = |b: &Result<&str, usize>| if b.is_ok() { 1 } else { CELL_H };
    // The band a view from cell row `t` starts at: its section's heading, when it's the first.
    let start = |t: usize| {
        let i = band_of.get(t).copied().unwrap_or(0);
        if i > 0 && bands[i - 1].is_ok() { i - 1 } else { i }
    };
    // The last cell row wholly in view from cell row `t`: walks only the bands in view.
    let last_shown = |t: usize| {
        let mut used = 0;
        let mut last = None;
        for b in &bands[start(t)..] {
            used += band_h(b);
            if used > area.height {
                break;
            }
            if let Err(r) = b {
                last = Some(*r);
            }
        }
        last.unwrap_or(t)
    };
    // The lowest top that leaves no room below while rows are hidden above, walked back from the
    // last row for as long as the rest still fits: as many steps as rows in view.
    let mut max_top = rows.saturating_sub(1);
    while max_top > 0 && last_shown(max_top - 1) + 1 >= rows {
        max_top -= 1;
    }
    let mut t = (*top).min(max_top);
    if follow && let Some(&(row, _)) = at.get(cursor) {
        if row < t {
            t = row;
        } else if last_shown(t) < row {
            // The highest top that still shows the cursor's row, walked back from that row.
            t = row;
            while t > 0 && last_shown(t - 1) >= row {
                t -= 1;
            }
        }
    }
    *top = t;
    let mut out = Grid { cells: Vec::new(), headings: Vec::new(), above: t, below: 0 };
    let col_w = |n: u16| {
        let cols = cols.max(1) as u16;
        let w = (area.width.saturating_sub(GAP * (cols - 1))) / cols;
        Rect::new(area.x + n * (w + GAP), 0, w, CELL_H)
    };
    let mut y = area.y;
    let mut next = t;
    for b in &bands[start(t)..] {
        let h = band_h(b);
        if y + h > area.bottom() {
            break;
        }
        match b {
            Ok(text) => out.headings.push((Rect::new(area.x, y, area.width, 1), text)),
            Err(r) => {
                for (i, c) in at.iter().enumerate().take(first_cell[r + 1]).skip(first_cell[*r]) {
                    out.cells.push((i, Rect { y, ..col_w(c.1 as u16) }));
                }
                next = r + 1;
            }
        }
        y += h;
    }
    out.below = rows.saturating_sub(next);
    out
}

/// The columns a grid `w` wide has room for, tiles at least `min` wide: one at the least.
fn columns(w: u16, min: u16) -> usize {
    usize::from((w + GAP) / (min + GAP)).max(1)
}

/// The grid's view: `area` but its last row, which says what the view hides (`draw_hidden`).
fn view(area: Rect) -> Rect {
    Rect { height: area.height.saturating_sub(1), ..area }
}

/// Says how many rows of tiles the view hides, on `area`'s last row, at its right.
fn draw_hidden(f: &mut Frame, g: &Grid, area: Rect) {
    let mut parts = Vec::new();
    if g.above > 0 {
        parts.push(format!("↑ {} more", g.above));
    }
    if g.below > 0 {
        parts.push(format!("↓ {} more", g.below));
    }
    if parts.is_empty() || area.height == 0 {
        return;
    }
    let text = format!(" {} ", parts.join(" · "));
    let w = (width(&text) as u16).min(area.width);
    let r = Rect::new(area.right().saturating_sub(w), area.bottom() - 1, w, 1);
    f.render_widget(Paragraph::new(Span::styled(text, dim())), r);
}

/// A tile or card's border: the cursor's stands out.
fn frame(cursor: bool, title: Line<'static>) -> Block<'static> {
    let style = if cursor { Style::new().fg(accent()).bold() } else { dim() };
    Block::new().borders(Borders::ALL).border_style(style).title(title)
}

fn draw_projects(f: &mut Frame, app: &mut App, area: Rect) {
    if app.projects.is_empty() {
        let p = prefix();
        let text = vec![
            Line::from("No projects yet.".bold()),
            Line::from(Span::styled(
                format!("{p} P adds one: a folder, usually a repository."),
                dim(),
            )),
        ];
        f.render_widget(Paragraph::new(text), area);
        return;
    }
    let cols = columns(area.width, TILE_MIN_W);
    app.tiles.cols = cols;
    let cursor = app.tile_project().unwrap_or(0);
    let follow = std::mem::take(&mut app.tiles.follow);
    let sections = [(None, app.projects.len())];
    let g = grid(&sections, cols, view(area), &mut app.tiles.top, cursor, follow);
    for &(p, r) in &g.cells {
        draw_project(f, app, p, r, p == cursor);
        app.tiles.hits.push((r, Hit::Project(p)));
    }
    draw_hidden(f, &g, area);
}

/// Project `p`'s tile: its name and tracker, its sessions' counts, its agents, tickets and PRs,
/// and the session that most wants the user.
fn draw_project(f: &mut Frame, app: &App, p: usize, r: Rect, cursor: bool) {
    let proj = &app.projects[p];
    let tracker = proj.tracker.as_ref().map(|t| {
        let label = t.provider.label();
        // The key is the config's, which a hand or a session may have written: shown cleaned.
        if t.key.is_empty() {
            label.to_string()
        } else {
            format!("{label} {}", untrusted::line(&t.key))
        }
    });
    let inner_w = usize::from(r.width.saturating_sub(4));
    let tracker = tracker.unwrap_or_else(|| "no tracker".into());
    let name_room = inner_w.saturating_sub(width(&tracker) + 3).max(8);
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled(truncate(&untrusted::line(&proj.name), name_room), Style::new().bold()),
        Span::raw(" "),
        Span::styled(format!("{tracker} "), dim()),
    ]);
    let members = app.members(p);
    let c = Counts::of(members.iter().map(|&i| &app.tickets[i]));
    let n = |k: usize, glyph: &str, style: Style| {
        let style = if k == 0 { dim() } else { style };
        Span::styled(format!("{glyph} {k}  "), style)
    };
    let counts = Line::from(vec![
        n(c.needs, "▲", Style::new().fg(yellow()).bold()),
        n(c.working, super::SPINNER[0], Style::new().fg(accent())),
        n(c.turn, "●", Style::new().fg(ratatui::style::Color::Green).bold()),
        n(c.asleep, "☾", dim()),
    ]);
    let agents = members.iter().filter(|&&i| app.tickets[i].t.agent.is_some()).count();
    let tickets = members.len() - agents;
    let mut what = format!("{} · {}", plural(agents, "agent"), plural(tickets, "ticket"));
    if app.gh(&proj.repo) == crate::github::Gh::Ready {
        what.push_str(&format!(" · {}", prs(members.iter().map(|&i| &app.tickets[i]))));
    }
    let top = match urgent(&app.tickets, &members) {
        Some(i) => urgent_line(&app.tickets[i], inner_w),
        None => Line::from(Span::styled("quiet", dim())),
    };
    let block = frame(cursor, title);
    let inner = block.inner(r);
    f.render_widget(block, r);
    let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
    let text = vec![counts, Line::from(Span::styled(truncate(&what, inner_w), dim())), top];
    f.render_widget(Paragraph::new(text), inner);
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// A project's PRs in short: how many are open, and of those how many fail a check or are
/// approved.
fn prs<'a>(tvs: impl Iterator<Item = &'a TicketView>) -> String {
    let open: Vec<_> = tvs
        .filter_map(|tv| tv.pr.data.as_ref().and_then(Option::as_ref))
        .filter(|pr| pr.state == PrState::Open)
        .collect();
    let failing = open.iter().filter(|pr| pr.count(CheckState::Fail) > 0).count();
    let approved = open.iter().filter(|pr| pr.review_decision == Decision::Approved).count();
    let mut s = if open.is_empty() { "no open PRs".to_string() } else { plural(open.len(), "PR") };
    if failing > 0 {
        s.push_str(&format!(", {failing} failing"));
    }
    if approved > 0 {
        s.push_str(&format!(", {approved} approved"));
    }
    s
}

/// The tile's line on the session that most wants the user: what it asks, that its turn
/// finished, or that it works.
fn urgent_line(tv: &TicketView, room: usize) -> Line<'static> {
    let name = match tv.t.agent {
        Some(_) => format!("✦ {}", tv.t.display()),
        None => tv.t.key.clone(),
    };
    let badge = sidebar_badge(tv);
    let rest = match crate::app::tiles::tally(tv) {
        Some(crate::app::tiles::Tally::Needs) => asks(tv),
        Some(crate::app::tiles::Tally::Turn) => tv.title().unwrap_or_default(),
        _ => String::new(),
    };
    let head = format!("{} {} ", badge.content, untrusted::line(&name));
    let head = truncate(&head, room);
    let left = room.saturating_sub(width(&head));
    Line::from(vec![
        Span::styled(head, badge.style),
        Span::styled(truncate(&untrusted::line(&rest), left), dim()),
    ])
}

fn draw_cards(f: &mut Frame, app: &mut App, area: Rect) {
    let (agents, tickets) = app.tile_cards();
    let all: Vec<usize> = agents.iter().chain(&tickets).copied().collect();
    if all.is_empty() {
        let text = vec![
            Line::from("No agents or tickets in this project yet.".bold()),
            Line::from(Span::styled(format!("{} n adds one.", prefix()), dim())),
        ];
        f.render_widget(Paragraph::new(text), area);
        return;
    }
    let cols = columns(area.width, CARD_MIN_W);
    app.tiles.card_cols = cols;
    let cursor = app.tiles.card.min(all.len() - 1);
    let follow = std::mem::take(&mut app.tiles.follow);
    let sections = [(Some("AGENTS"), agents.len()), (Some("TICKETS"), tickets.len())];
    let g = grid(&sections, cols, view(area), &mut app.tiles.top, cursor, follow);
    for &(r, text) in &g.headings {
        f.render_widget(Paragraph::new(Span::styled(format!(" {text}"), dim())), r);
    }
    for &(at, r) in &g.cells {
        let i = all[at];
        draw_card(f, app, i, r, at == cursor);
        app.tiles.hits.push((r, Hit::Ticket(i)));
    }
    draw_hidden(f, &g, area);
}

/// Session `i`'s card: its key or name and its badge, its title (an agent's role), and its PR.
fn draw_card(f: &mut Frame, app: &App, i: usize, r: Rect, cursor: bool) {
    let tv = &app.tickets[i];
    let agent = tv.t.agent.is_some();
    let block = frame(cursor, Line::default());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let inner = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
    let w = usize::from(inner.width);
    let label = if agent { format!("✦ {}", tv.t.display()) } else { tv.t.key.clone() };
    let badge = sidebar_badge(tv);
    let badge_w = width(&badge.content);
    let label = truncate(&untrusted::line(&label), w.saturating_sub(badge_w + 1));
    let pad = w.saturating_sub(width(&label) + badge_w);
    let key_style = if cursor { Style::new().fg(accent()).bold() } else { Style::new().bold() };
    let head = Line::from(vec![Span::styled(label, key_style), Span::raw(" ".repeat(pad)), badge]);
    let role = if agent { tv.t.role.clone() } else { None };
    let about = role.or_else(|| tv.title());
    let about = match about {
        Some(t) => Span::raw(truncate(&untrusted::line(&t), w)),
        None => Span::styled(if agent { "no role" } else { "no title" }, dim()),
    };
    let mut text = vec![head, Line::from(about)];
    if !agent {
        let summary = pr_spans(app, tv);
        let pr = match &tv.t.branch {
            Some(b) if summary.is_empty() => {
                vec![Span::styled(truncate(&untrusted::line(b), w), dim())]
            }
            _ => summary,
        };
        text.push(Line::from(pr));
    }
    f.render_widget(Paragraph::new(text), inner);
}

/// The breadcrumb before a session's header, in the Tiles layout: where the session is, each
/// level a click away. Returns the header's room after it.
pub(super) fn draw_crumbs(f: &mut Frame, app: &mut App, area: Rect) -> Rect {
    // The session opened is on screen: keys typed from here on are meant for it, once none has
    // come for a moment (`App::tiles_holds_key`).
    app.tiles.hold_drawn = true;
    app.tiles.crumbs.clear();
    app.tiles.hits.clear();
    // The session's own header comes first where there's no room for both.
    if area.width < CRUMBS_MIN_W {
        return area;
    }
    let project = app.selected().and_then(|tv| app.project_of(&tv.t));
    let name = project.map(|p| app.projects[p].name.clone()).unwrap_or_default();
    let name = truncate(&untrusted::line(&name), 20);
    let mut x = area.x;
    let mut spans = Vec::new();
    for (text, zoom) in [("All projects".to_string(), Zoom::All), (name, Zoom::Project)] {
        let w = width(&text) as u16;
        app.tiles.crumbs.push((Rect::new(x, area.y, w, 1), zoom));
        spans.push(Span::styled(text, dim()));
        // The last ends with no space: the header starts with its own.
        let sep = if zoom == Zoom::All { " › " } else { " ›" };
        spans.push(Span::styled(sep, dim()));
        x += w + width(sep) as u16;
    }
    let used = (x - area.x).min(area.width);
    f.render_widget(Paragraph::new(Line::from(spans)), Rect { width: used, ..area });
    Rect { x: area.x + used, width: area.width - used, ..area }
}
