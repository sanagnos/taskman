//! The right column: the tracker and GitHub panels beside a ticket, the board beside an agent.

use super::{accent, dim, new_label, pr_spans, pr_state, spinner, state_badge, yellow};
use crate::app::{AgentState, App, New, Remote};
use crate::github::{CheckState, Mergeable, Pr};
use crate::keys::{Prefix, prefix};
use crate::links::Linked;
use crate::selection::{Panel, Selection};
use crate::theme::Theme;
use crate::tracker::{Access, Issue};
use crate::untrusted;
use crate::util::{ago, ago_str, ago_words, parse_ts, truncate, width};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap};
use std::hash::{BuildHasher, Hash, RandomState};
use std::ops::Range;

/// The tracker and PR panels' lines, kept between frames while what they're built from hashes the
/// same: building them (`untrusted::clean`, `find_urls`) and wrapping them is most of a frame's
/// work beside a long ticket, and a busy session draws up to 60 frames a second.
#[derive(Default)]
pub struct PanelLines {
    /// Keyed afresh on each start, as most of what's hashed is others' text: a collision made up
    /// front would leave a panel showing what it showed before.
    keys: RandomState,
    tracker: Option<(u64, Built)>,
    gh: Option<(u64, Built)>,
    /// How many times lines were built, for the tests.
    #[cfg(test)]
    pub(crate) builds: usize,
}

#[derive(Clone, Copy)]
enum Which {
    Tracker,
    Gh,
}

impl PanelLines {
    /// The panel's lines built from `view` by `build`, wrapped to `width`: those of the last frame
    /// when `view` hashes as it did then. `build` reads only `view`, and the globals its `Common`
    /// copies (the theme, through `dim`, `yellow` and `accent`; the clock, through `ago`): anything
    /// else it comes to read goes into the view or `Common`, or the panel shows it late.
    fn get<V: Hash>(
        &mut self,
        which: Which,
        view: &V,
        width: u16,
        build: impl FnOnce(&V) -> Linked,
    ) -> &Built {
        let key = self.keys.hash_one(view);
        let slot = match which {
            Which::Tracker => &mut self.tracker,
            Which::Gh => &mut self.gh,
        };
        if slot.as_ref().is_some_and(|(k, _)| *k != key) {
            *slot = None;
        }
        let (_, built) = slot.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.builds += 1;
            }
            (key, Built::new(build(view), width))
        });
        built.wrap(width);
        built
    }
}

/// What every panel's text depends on beside its data: the prefix its hints name, the colours, and
/// the minute, which ages ("3h ago") are counted in.
#[derive(Hash)]
struct Common {
    prefix: Prefix,
    theme: Theme,
    minute: i64,
}

impl Common {
    fn now() -> Self {
        Common { prefix: prefix(), theme: crate::theme::current(), minute: minute() }
    }
}

fn minute() -> i64 {
    #[cfg(test)]
    if let Some(minute) = MINUTE.get() {
        return minute;
    }
    crate::util::now() / 60
}

#[cfg(test)]
thread_local! {
    /// The minute the panels' lines are keyed by, when a test has fixed it (`fix_minute`).
    static MINUTE: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Keys the panels' lines on this thread by `minute`, whatever the clock says: a test counting
/// what a drawing does (`ui::work`) would otherwise see them built again if a minute turned while
/// it ran. The ages in them still follow the clock, in the middle of their buckets.
#[cfg(test)]
pub(super) fn fix_minute(minute: i64) {
    MINUTE.set(Some(minute));
}

/// A panel's lines, and the row each starts on wrapped to the panel's width.
pub(super) struct Built {
    lines: Linked,
    width: u16,
    /// The first row of each line, then the rows of them all.
    starts: Vec<usize>,
}

impl Built {
    fn new(lines: Linked, width: u16) -> Self {
        let mut built = Built { lines, width: 0, starts: Vec::new() };
        built.wrap(width);
        built
    }

    /// Counts the rows each line wraps to at `width`, as the panel draws them: each line wraps on
    /// its own, so a line's rows don't depend on the others. One no wider than the panel, measured
    /// as ratatui's wrapper measures it (`util::line_width`, grapheme by grapheme, where a string's
    /// own width can be less), is one row, which spares most lines a wrapper of their own. That
    /// holds while no line has a zero-width space, which `untrusted` cleans out of others' text:
    /// the wrapper ends a full row at one, and a second after it starts another.
    fn wrap(&mut self, width: u16) {
        if self.width == width && !self.starts.is_empty() {
            return;
        }
        let cols = width.max(1);
        let mut at = 0;
        self.starts.clear();
        for l in &self.lines.lines {
            self.starts.push(at);
            at += if crate::util::line_width(l) <= usize::from(cols) {
                1
            } else {
                Paragraph::new(borrowed(l)).wrap(Wrap { trim: false }).line_count(cols)
            };
        }
        self.starts.push(at);
        self.width = width;
    }

    /// The furthest the panel scrolls: its last row at the top.
    fn max_scroll(&self) -> u16 {
        let rows = self.starts.last().copied().unwrap_or(0);
        u16::try_from(rows.saturating_sub(1)).unwrap_or(u16::MAX)
    }

    /// The lines rows `scroll` to `scroll + height` show, and how many rows of the first are above
    /// them.
    fn shown(&self, scroll: usize, height: usize) -> (Range<usize>, u16) {
        let starts = &self.starts[..self.lines.lines.len()];
        let first = starts.partition_point(|&s| s <= scroll).saturating_sub(1);
        let end = starts.partition_point(|&s| s < scroll + height).max(first);
        let above = scroll.saturating_sub(starts.get(first).copied().unwrap_or(0));
        (first..end, u16::try_from(above).unwrap_or(u16::MAX))
    }
}

/// `line`, borrowing its text, for a widget that takes its lines by value.
fn borrowed<'a>(line: &'a Line) -> Line<'a> {
    Line {
        style: line.style,
        alignment: line.alignment,
        spans: line.spans.iter().map(|s| Span::styled(&*s.content, s.style)).collect(),
    }
}

fn panel<'a>(title: Line<'a>, freshness: Line<'a>, hint: &'a str) -> Block<'a> {
    Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(dim())
        .padding(Padding::horizontal(1))
        .title(title)
        .title_top(freshness.right_aligned())
        .title_bottom(Line::from(Span::styled(hint, dim())).right_aligned())
}

/// "⠹ refreshing" while a fetch the user is waiting on runs, otherwise how long ago the data
/// was fetched.
fn freshness<T>(r: &Remote<T>) -> Line<'static> {
    if r.loading && r.loud {
        return Line::from(Span::styled(
            format!(" {} refreshing ", spinner()),
            Style::new().fg(accent()),
        ));
    }
    match r.fetched_at {
        Some(t) => {
            // Minute buckets, so the label changes at most once a minute.
            let age = ago_words(i64::try_from(t.elapsed().as_secs()).unwrap_or(i64::MAX));
            let style = if r.error.is_some() { Style::new().fg(Color::Red) } else { dim() };
            Line::from(Span::styled(format!(" updated {age} "), style))
        }
        None => Line::from(""),
    }
}

/// Why the last refresh failed, above data that is still shown from before: `freshness` turns the
/// panel's label red then, so a panel showing it says why.
fn refresh_failed(lines: &mut Linked, error: Option<&str>) {
    if let Some(e) = error {
        lines.push(Line::from(Span::styled(
            format!("⚠ refresh failed: {e}"),
            Style::new().fg(Color::Red),
        )));
    }
}

/// "1 older comment", "3 older comments".
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn new_tag(is_new: bool) -> Vec<Span<'static>> {
    if is_new { vec![Span::styled("● ", Style::new().fg(yellow()).bold())] } else { vec![] }
}

fn section(title: &str, total: usize, new: usize) -> Line<'static> {
    let mut v = vec![Span::styled(format!("── {title} ({total})"), Style::new().bold())];
    if new > 0 {
        v.push(Span::styled(format!(" · {new} new"), Style::new().fg(yellow()).bold()));
    }
    v.push(Span::styled(" ──", Style::new().bold()));
    Line::from(v)
}

fn store_site(site: &str) -> String {
    crate::store::site_host(site)
}

fn status_color(category: &str) -> Color {
    match category {
        "done" => Color::Green,
        "indeterminate" => yellow(),
        _ => Color::Blue,
    }
}

/// What the tracker panel's lines are built from: `tracker_lines` reads only this and the globals
/// `Common` copies, so while it hashes the same they're kept (`PanelLines::get`).
#[derive(Hash)]
struct TrackerView<'a> {
    /// Why there's no issue to show: no account picked (the provider and site), or the account's
    /// token failed.
    account: Option<Result<(&'static str, String), &'a str>>,
    issue: Option<&'a Issue>,
    error: Option<&'a str>,
    url: &'a str,
    /// The ticket's file, on a Local files board; there are no comments then.
    file: Option<String>,
    local: bool,
    show_comments: bool,
    new: New<'a>,
    /// The spinner's frame, while the issue loads.
    spinner: Option<&'static str>,
    common: Common,
}

impl TrackerView<'_> {
    /// The issue, if the panel shows one.
    fn shown(&self) -> Option<&Issue> {
        self.issue.filter(|_| self.account.is_none())
    }
}

pub(super) fn draw_jira(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(at) = app.in_view() else { return };
    let sel = &app.tickets[at];
    let access = app.access(&sel.t);
    let provider = app
        .project_of(&sel.t)
        .and_then(|p| app.projects[p].tracker.as_ref())
        .map(|t| t.provider.label())
        .unwrap_or("Tracker");
    let url = app.issue_url(&sel.t).unwrap_or_default();
    let mut view = TrackerView {
        account: match &access {
            Access::NoAccount(p, site) => Some(Ok((p.label(), store_site(site)))),
            Access::Failed(e) => Some(Err(e.as_str())),
            _ => None,
        },
        issue: sel.jira.data.as_ref(),
        error: sel.jira.error.as_deref(),
        url: &url,
        file: access
            .board()
            .zip(sel.local_file.as_ref())
            .map(|(board, (path, _))| crate::local::rel(board, path)),
        local: access.board().is_some(),
        show_comments: app.prefs.show_comments,
        new: sel.new_jira(),
        spinner: None,
        common: Common::now(),
    };
    if view.account.is_none() && view.issue.is_none() && view.error.is_none() {
        view.spinner = Some(spinner());
    }
    // The key opens the issue while there's no title line (`panel_head`; `url` is empty for Local
    // files, so nothing is linked).
    let mut title = vec![
        Span::styled(format!(" {provider} "), Style::new().bold()),
        Span::raw(sel.t.key.clone()),
        Span::raw(" "),
    ];
    if let Some(issue) = view.shown() {
        title.push(Span::styled(
            format!("{} ", untrusted::line(&issue.status)),
            Style::new().fg(status_color(&issue.status_category)),
        ));
    }
    let titled = view.shown().is_some();
    let local = view.local;
    let show_comments = view.show_comments;
    let built = app.panel_lines.get(Which::Tracker, &view, inner_width(area), tracker_lines);

    let tv = &mut app.tickets[at];
    tv.jira_scroll = tv.jira_scroll.min(built.max_scroll());
    let p = prefix().short();
    let hint = match (local, show_comments) {
        (true, _) => " o edit in $EDITOR ".to_string(),
        (false, true) => format!(" {p} r refresh · o open · c hide comments "),
        (false, false) => format!(" {p} r refresh · o open · c comments "),
    };
    // A local file is reread as it changes, so it's always current.
    let status = if local { Line::from("") } else { freshness(&tv.jira) };
    let head = Head { title: panel_head(title, &url, titled), status, hint };
    if let Some(p) = render_panel(f, app.selection.as_ref(), area, &head, built, tv.jira_scroll) {
        app.panel = Some(p);
    }
}

fn tracker_lines(v: &TrackerView) -> Linked {
    let mut lines = Linked::default();
    let setup = |lines: &mut Linked, head: String, body: &[&str]| {
        lines.push(Line::from(head.bold()));
        lines.push(Line::from(""));
        for l in body {
            lines.push(Line::from(l.to_string()));
        }
    };
    let prefix = v.common.prefix;

    if let Some(Ok((provider, site))) = &v.account {
        setup(
            &mut lines,
            format!("No {provider} account picked for this project ({site})."),
            &[&format!("Open the project's settings with {prefix} , to pick one or add one.")],
        );
    } else if let Some(Err(e)) = v.account {
        lines.push(Line::from(Span::styled(format!("⚠ {e}"), Style::new().fg(Color::Red))));
        lines.push(Line::from(""));
        lines.push(Line::from(format!(
            "Check the account's token, or pick another in the project's settings ({prefix} ,)."
        )));
    } else if let Some(issue) = v.issue {
        lines.push(Line::from(untrusted::line(&issue.summary).bold()));
        lines.link(0, v.url);
        let meta = [issue.issue_type.as_str(), issue.priority.as_str(), issue.assignee.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(Line::from(Span::styled(untrusted::line(&meta), dim())));
        if !issue.prs.is_empty() {
            let mut spans = vec![Span::styled("Closing PRs: ", dim())];
            let mut links = Vec::new();
            for (n, p) in issue.prs.iter().enumerate() {
                if n > 0 {
                    spans.push(Span::styled(" · ", dim()));
                }
                links.push((spans.len(), p.url.clone()));
                spans.push(Span::raw(format!("#{} {}", p.number, p.state)));
            }
            lines.push(Line::from(spans));
            for (span, url) in links {
                lines.link(span, &url);
            }
        }
        if let Some(file) = &v.file {
            lines.push(Line::from(Span::styled(file.clone(), dim())));
        }
        refresh_failed(&mut lines, v.error);
        lines.push(Line::from(""));
        if issue.description.is_empty() {
            lines.push(Line::from(Span::styled("No description.", dim())));
        } else {
            for l in issue.description.lines() {
                lines.text("", l);
            }
        }
        // Local files have no comments; any are in the body.
        if v.show_comments && !v.local {
            lines.push(Line::from(""));
            let new = issue.comments.iter().filter(|c| v.new.is(&c.id)).count();
            lines.push(section("Comments", issue.comments.len(), new));
            if issue.comments.is_empty() {
                lines.push(Line::from(Span::styled("No comments yet.", dim())));
            }
            for c in &issue.comments {
                lines.push(Line::from(""));
                let mut head = new_tag(v.new.is(&c.id));
                head.push(Span::styled(
                    untrusted::line(&c.author),
                    Style::new().fg(accent()).bold(),
                ));
                head.push(Span::styled(format!(" · {}", ago_str(&c.created)), dim()));
                lines.push(Line::from(head));
                for l in c.body.lines() {
                    lines.text("", l);
                }
            }
            if issue.comments_left_out > 0 {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!(
                        "{} not loaded; o opens the ticket.",
                        count(issue.comments_left_out, "older comment", "older comments")
                    ),
                    dim(),
                )));
            }
        } else if !v.local && !issue.comments.is_empty() {
            // The setting is saved, so a press long forgotten would leave a ticket that looks
            // like it has none.
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!(
                    "── {} hidden · {prefix} c shows them ──",
                    count(issue.comments.len(), "comment", "comments"),
                ),
                dim(),
            )));
        }
    } else if let Some(e) = v.error {
        lines.push(Line::from(Span::styled(format!("⚠ {e}"), Style::new().fg(Color::Red))));
    } else {
        let spinner = v.spinner.unwrap_or_default();
        lines.push(Line::from(Span::styled(format!("{spinner} Loading…"), dim())));
    }
    lines
}

/// A panel's border title, its second span (the key, or the PR's number) linked to `url` only
/// while the panel has no title line linking there: the terminal underlines a link's parts
/// together, and the border's adds nothing beside the title's.
fn panel_head(title: Vec<Span<'static>>, url: &str, titled: bool) -> Linked {
    let mut head = Linked::default();
    head.push(title);
    if !titled {
        head.link(1, url);
    }
    head
}

/// A panel's border: its title (one line), what's on the right of the top border, and the hint on
/// the bottom one.
struct Head {
    title: Linked,
    status: Line<'static>,
    hint: String,
}

/// The width a panel drawn in `area` wraps its lines to: inside the border and a column of padding
/// each side, as in `panel`.
fn inner_width(area: Rect) -> u16 {
    area.width.saturating_sub(4)
}

/// Draws a panel: `head` on its border, `body`'s lines in it from `scroll`, and the links in both
/// passed on to the terminal (see `Linked`). The panel rendered whole when it holds `selection`.
fn render_panel(
    f: &mut Frame,
    selection: Option<&Selection>,
    area: Rect,
    head: &Head,
    body: &Built,
    scroll: u16,
) -> Option<Panel> {
    draw_panel(f.buffer_mut(), area, head, body, scroll);
    note_panel(selection, &panel(Line::default(), Line::default(), &head.hint), area, body)
}

/// `render_panel`'s drawing: the panel, then the same panel drawn from the coded lines into a
/// buffer of its own, to find the cells to wrap in OSC 8. Only the lines in view are drawn, from
/// the row of the first that's at the top.
fn draw_panel(buf: &mut Buffer, area: Rect, head: &Head, body: &Built, scroll: u16) {
    let height = panel(Line::default(), Line::default(), &head.hint).inner(area).height;
    let (shown, above) = body.shown(scroll.into(), height.into());
    let draw = |buf: &mut Buffer, title: Line, lines: Vec<Line>| {
        let p = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((above, 0));
        let block = panel(borrowed(&title), head.status.clone(), &head.hint);
        ratatui::widgets::Widget::render(p.block(block), area, buf);
    };
    let (title, lines) = (&head.title, &body.lines);
    let urls: Vec<&str> = title.urls().iter().chain(lines.urls()).map(String::as_str).collect();
    // A panel scrolled to a stretch with no links needs no second draw.
    let coded = (!title.urls().is_empty() || lines.links_in(&shown)).then(|| {
        let mut coded = Buffer::empty(area);
        draw(
            &mut coded,
            title.coded(0, 0..title.lines.len().min(1)).into_iter().next().unwrap_or_default(),
            lines.coded(title.urls().len(), shown.clone()),
        );
        coded
    });
    let own = title.lines.first().map(borrowed).unwrap_or_default();
    draw(buf, own, lines.lines[shown].iter().map(borrowed).collect());
    if let Some(coded) = coded {
        crate::links::mark_coded(buf, &coded, area, &urls);
    }
}

/// How long the board shows a ticket's latest message, in seconds: long enough to see what a
/// session was asked or said, and gone before the board fills with old talk.
const BOARD_MESSAGE_SECS: i64 = 3600;

/// The board beside an agent: for each ticket in its project, what the sidebar can't show (why it
/// needs you, its branch, failing and running checks, the latest review and comment, its latest
/// message while recent).
pub(super) fn draw_board(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(at) = app.in_view() else { return };
    let sel = &app.tickets[at];
    let Some(p) = app.project_of(&sel.t) else { return };
    let sel_cli = sel.t.cli;
    let name = app.projects[p].name.clone();
    let w = area.width.saturating_sub(6) as usize; // borders, padding, indent
    let members = app.members(p);
    let tickets: Vec<usize> =
        members.iter().copied().filter(|&i| app.tickets[i].t.agent.is_none()).collect();
    let agents: Vec<usize> =
        members.iter().copied().filter(|&i| app.tickets[i].t.agent.is_some()).collect();
    let mut lines = Linked::default();
    let indent = || Span::raw("  ");
    if tickets.is_empty() {
        lines.push(Line::from("No tickets in this project yet.".bold()));
        // A new one is sandboxed by default there, so it can't be messaged.
        let hint = if sel_cli.messages_agents() && !app.projects[p].sandboxed {
            format!("Add one with {} n; this agent can then message it by its key.", prefix())
        } else {
            format!("Add one with {} n.", prefix())
        };
        lines.push(Line::from(Span::styled(hint, dim())));
    }
    for &i in &tickets {
        let tv = &app.tickets[i];
        let mut head = vec![
            Span::styled(tv.t.key.clone(), Style::new().bold()),
            Span::raw("  "),
            state_badge(tv),
        ];
        if sel_cli.messages_agents() && !app.messageable(&tv.t) {
            let why = match app.sandboxed(&tv.t) {
                true => "sandboxed · can't message".to_string(),
                false => format!("{} · taskman send", tv.t.cli.label().to_lowercase()),
            };
            head.push(Span::styled(format!("  {why}"), dim()));
        }
        let used: usize = head.iter().map(|s| width(&s.content)).sum();
        let new = |n: String| Span::styled(n, Style::new().fg(yellow()).bold());
        // On a line of its own where it would wrap; shortened where even that is too narrow.
        let below = match new_label(app, tv, w.saturating_sub(2)) {
            Some(n) if used + 2 + width(&n) <= w => {
                head.push(new(format!("  {n}")));
                None
            }
            n => n,
        };
        lines.push(head);
        // The key opens the issue.
        lines.link(0, &app.issue_url(&tv.t).unwrap_or_default());
        if let Some(n) = below {
            lines.push(Line::from(vec![indent(), new(n)]));
        }
        if let Some(title) = tv.title() {
            lines
                .push(Line::from(vec![indent(), Span::raw(truncate(&untrusted::line(&title), w))]));
        }
        // Why Claude is waiting, in its own words, or why the ticket has no worktree.
        let why = match tv.stuck() {
            Some(_) => untrusted::line(&super::asks(tv)),
            None if tv.status.state == AgentState::Needs => tv.status.message.clone(),
            None => String::new(),
        };
        if !why.is_empty() {
            lines.push(Line::from(vec![
                indent(),
                Span::styled(truncate(&why, w), Style::new().fg(yellow())),
            ]));
        }
        if let Some(b) = &tv.t.branch {
            lines.push(Line::from(vec![
                indent(),
                Span::styled(truncate(&untrusted::line(b), w), dim()),
            ]));
        }
        let pr = tv.pr.data.as_ref().and_then(|p| p.as_ref());
        // Without GitHub there's none; the branch is on the line above.
        let summary = pr_spans(app, tv);
        if !summary.is_empty() {
            lines.push(Line::from([vec![indent()], summary].concat()));
        }
        if let Some(pr) = pr {
            // Checks that need attention, by name: failing first, then still running.
            let mut checks = vec![indent()];
            let mut runs = Vec::new();
            for c in pr.checks.iter().filter(|c| c.state == CheckState::Fail).take(2) {
                checks.push(Span::styled("✗ ", Style::new().fg(Color::Red)));
                runs.push((checks.len(), &c.url));
                checks.push(Span::raw(untrusted::line(&c.name)));
                if let Some(t) = c.when {
                    checks.push(Span::styled(format!(" · {}", ago(t)), dim()));
                }
                checks.push(Span::raw("   "));
            }
            for c in pr.checks.iter().filter(|c| c.state == CheckState::Pending).take(2) {
                checks.push(Span::styled("◷ ", Style::new().fg(yellow())));
                runs.push((checks.len(), &c.url));
                checks.push(Span::raw(untrusted::line(&c.name)));
                checks.push(Span::raw("   "));
            }
            if checks.len() > 1 {
                lines.push(checks);
                for (span, url) in runs {
                    lines.link(span, url);
                }
            }
            if let Some(r) = pr.latest_reviews().into_iter().max_by(|a, b| a.when.cmp(&b.when)) {
                lines.push(Line::from(vec![
                    indent(),
                    Span::styled(format!("{} ", r.state.glyph()), Style::new().fg(r.state.color())),
                    Span::raw(format!("{} {}", untrusted::line(&r.author), r.state.verb())),
                    Span::styled(format!(" · {}", ago_str(&r.when)), dim()),
                ]));
            }
        }
        // The latest comment from the tracker or the PR, on one line.
        let tracker =
            tv.jira.data.as_ref().and_then(|i| i.comments.first()).map(|c| {
                (c.created.clone(), c.author.clone(), c.body.clone(), tv.is_new_jira(&c.id))
            });
        let review = pr.and_then(|p| p.comments.first()).map(|c| {
            (c.when.clone(), c.author.clone(), c.body.clone(), tv.is_new_gh(&format!("c:{}", c.id)))
        });
        let latest = match (tracker, review) {
            (Some(a), Some(b)) => Some(if parse_ts(&a.0) >= parse_ts(&b.0) { a } else { b }),
            (a, b) => a.or(b),
        };
        if let Some((when, author, body, is_new)) = latest {
            let text = untrusted::line(&body);
            let lead = format!("{} · {}: ", untrusted::line(&author), ago_str(&when));
            let mut row = vec![indent()];
            if is_new {
                row.push(Span::styled("● ", Style::new().fg(yellow()).bold()));
            }
            row.push(Span::styled(lead.clone(), Style::new().fg(accent())));
            row.push(Span::raw(truncate(
                &text,
                w.saturating_sub(width(&lead) + 2 * usize::from(is_new)),
            )));
            lines.push(Line::from(row));
        }
        // What its own log saw go by: `←` it got, `→` it sent. That's all it says: not that one it
        // sent was read, or that any led to anything.
        if let Some(m) = tv.latest_message.as_ref().filter(|m| {
            let age = crate::util::now().saturating_sub(m.ts);
            (0..BOARD_MESSAGE_SECS).contains(&age)
        }) {
            // Cut here, as the panel wraps with no indent: a name with a word in it wider than the
            // panel would start a row like a ticket's, and leave no room for the text.
            let who = truncate(&m.label(), super::PEER_ROW_WIDTH.min(w / 2));
            let lead = format!("{} {who} · {}: ", m.arrow(), ago(m.ts));
            let room = w.saturating_sub(width(&lead));
            lines.push(Line::from(vec![
                indent(),
                Span::styled(lead, Style::new().fg(accent())),
                Span::raw(truncate(&untrusted::line(&m.text), room)),
            ]));
        }
        lines.push(Line::from(""));
    }
    // Listed when there are others to reach, or a role to show.
    if agents.len() > 1 || agents.iter().any(|&i| app.tickets[i].t.role.is_some()) {
        lines.push(Line::from("── Agents ──".bold()));
        for &i in &agents {
            let tv = &app.tickets[i];
            lines.push(Line::from(vec![
                Span::styled(format!("✦ {}", tv.t.display()), Style::new().bold()),
                Span::raw("  "),
                state_badge(tv),
            ]));
            if let Some(role) = &tv.t.role {
                lines.push(Line::from(vec![indent(), Span::styled(truncate(role, w), dim())]));
            }
        }
        lines.push(Line::from(""));
    }
    let reach = if sel_cli.messages_agents() {
        "This agent reaches tickets' Claude sessions by key with ListAgents and SendMessage.".into()
    } else {
        format!("This {0} agent messages the tickets' sessions through taskman.", sel_cli.label())
    };
    lines.push(Line::from(Span::styled(reach, dim())));
    // Built afresh each frame, as it reads every ticket in the project.
    let built = Built::new(lines, inner_width(area));
    let tv = &mut app.tickets[at];
    tv.jira_scroll = tv.jira_scroll.min(built.max_scroll());
    let mut title = Linked::default();
    title.push(vec![Span::styled(" Project ", Style::new().bold()), Span::raw(format!("{name} "))]);
    let count = format!(" {} ticket{} ", tickets.len(), if tickets.len() == 1 { "" } else { "s" });
    let status = Line::from(Span::styled(count, dim()));
    let hint = format!(" {} , settings ", prefix().short());
    let head = Head { title, status, hint };
    if let Some(p) = render_panel(f, app.selection.as_ref(), area, &head, &built, tv.jira_scroll) {
        app.panel = Some(p);
    }
}

/// A check's line, its name opening its run.
fn check_line(lines: &mut Linked, sym: &str, color: Color, c: &crate::github::Check, when: bool) {
    let mut v = vec![
        Span::styled(format!("{sym} "), Style::new().fg(color)),
        Span::raw(untrusted::line(&c.name)),
    ];
    if let Some(t) = c.when.filter(|_| when) {
        v.push(Span::styled(format!(" · {}", ago(t)), dim()));
    }
    lines.push(v);
    lines.link(1, &c.url);
}

fn pr_lines(pr: &Pr, is_new: impl Fn(&str) -> bool) -> Linked {
    let mut lines = Linked::default();
    lines.push(Line::from(untrusted::line(&pr.title).bold()));
    lines.link(0, &pr.url);
    lines.push(Span::styled(untrusted::line(&format!("{} → {}", pr.head, pr.base)), dim()));

    let mut status = vec![];
    let d = &pr.review_decision;
    if let Some(glyph) = d.glyph() {
        status.push(Span::styled(format!("{glyph} {d}"), Style::new().fg(d.color())));
    }
    if pr.mergeable == Mergeable::Conflicting {
        if !status.is_empty() {
            status.push(Span::raw("  "));
        }
        status.push(Span::styled("⚠ merge conflicts", Style::new().fg(Color::Red)));
    }
    if !status.is_empty() {
        lines.push(Line::from(status));
    }

    lines.push(Line::from(""));
    let (fail, pend, pass) =
        (pr.count(CheckState::Fail), pr.count(CheckState::Pending), pr.count(CheckState::Pass));
    lines.push(Line::from(vec![
        Span::styled("── Checks ", Style::new().bold()),
        Span::styled(format!("✓{pass} "), Style::new().fg(Color::Green)),
        Span::styled(format!("✗{fail} "), Style::new().fg(Color::Red)),
        Span::styled(format!("◷{pend} "), Style::new().fg(yellow())),
        Span::styled("──", Style::new().bold()),
    ]));
    if pr.checks.is_empty() {
        lines.push(Line::from(Span::styled("No checks reported.", dim())));
    }
    for c in pr.checks.iter().filter(|c| c.state == CheckState::Fail) {
        check_line(&mut lines, "✗", Color::Red, c, true);
    }
    for c in pr.checks.iter().filter(|c| c.state == CheckState::Pending) {
        check_line(&mut lines, "◷", yellow(), c, false);
    }
    let passed: Vec<_> = pr.checks.iter().filter(|c| c.state == CheckState::Pass).collect();
    if passed.len() <= 6 {
        for c in passed {
            check_line(&mut lines, "✓", Color::Green, c, false);
        }
    } else {
        lines.push(Span::styled(
            format!("✓ {} passed", passed.len()),
            Style::new().fg(Color::Green),
        ));
        lines.link(0, &format!("{}/checks", pr.url));
    }

    let latest = pr.latest_reviews();
    if !latest.is_empty() {
        lines.push(Line::from(""));
        let new = latest.iter().filter(|r| is_new(&format!("r:{}", r.id))).count();
        lines.push(section("Reviews", latest.len(), new));
        let text = pr.review_text();
        for r in latest {
            let mut row = new_tag(is_new(&format!("r:{}", r.id)));
            // The author and what they did open the review.
            let at = row.len() + 1;
            row.extend([
                Span::styled(format!("{} ", r.state.glyph()), Style::new().fg(r.state.color())),
                Span::styled(untrusted::line(&r.author), Style::new().bold()),
                Span::raw(format!(" {}", r.state.verb())),
                Span::styled(format!(" · {}", ago_str(&r.when)), dim()),
            ]);
            lines.push(row);
            lines.link(at, &r.url);
            lines.link(at + 1, &r.url);
            // What they said that still stands, this review's and their comments since.
            for t in text.iter().filter(|t| t.author == r.author) {
                if t.id != r.id {
                    lines.push(vec![
                        Span::raw("  "),
                        Span::styled(format!("commented · {}", ago_str(&t.when)), dim()),
                    ]);
                    lines.link(1, &t.url);
                }
                body_lines(&mut lines, &t.body, "  ");
            }
        }
    }

    match &pr.threads {
        Ok(t) if !t.list.is_empty() => {
            let open: Vec<_> = t.unresolved().collect();
            lines.push(Line::from(""));
            lines.push(section("Unresolved threads", open.len(), 0));
            for th in &open {
                lines.push(Line::from(""));
                let place = th.line.map_or(th.path.clone(), |l| format!("{}:{l}", th.path));
                let mut head =
                    vec![Span::styled(untrusted::line(&place), Style::new().fg(accent()))];
                if th.outdated {
                    head.push(Span::styled(" · outdated", dim()));
                }
                lines.push(head);
                // The place opens the thread; each author, their comment.
                if let Some(c) = th.comments.first() {
                    lines.link(0, &c.url);
                }
                for (i, c) in th.comments.iter().enumerate() {
                    if i == 1 && th.left_out > 0 {
                        lines.push(Span::styled(
                            format!("  … {}", count(th.left_out, "more reply", "more replies")),
                            dim(),
                        ));
                    }
                    lines.push(vec![
                        Span::raw("  "),
                        Span::styled(untrusted::line(&c.author), Style::new().bold()),
                        Span::styled(format!(" · {}", ago_str(&c.when)), dim()),
                    ]);
                    lines.link(1, &c.url);
                    body_lines(&mut lines, &c.body, "  ");
                }
            }
            let resolved = t.list.len() - open.len();
            if resolved > 0 {
                lines.push(Span::styled(
                    format!(
                        "{} not shown.",
                        count(resolved, "resolved thread", "resolved threads")
                    ),
                    dim(),
                ));
            }
            if t.left_out() > 0 {
                lines.push(Line::from(Span::styled(
                    format!(
                        "{} not loaded; p opens the PR.",
                        count(t.left_out(), "older thread", "older threads")
                    ),
                    dim(),
                )));
            }
        }
        Ok(_) => {}
        Err(e) => {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("⚠ review threads: {e}"),
                Style::new().fg(Color::Red),
            )));
        }
    }

    if !pr.comments.is_empty() {
        lines.push(Line::from(""));
        let new = pr.comments.iter().filter(|c| is_new(&format!("c:{}", c.id))).count();
        lines.push(section("Comments", pr.comments.len(), new));
        for c in pr.comments.iter().take(crate::links::SHOWN_COMMENTS.max(new)) {
            lines.push(Line::from(""));
            let mut head = new_tag(is_new(&format!("c:{}", c.id)));
            // The author opens the comment.
            let at = head.len();
            head.push(Span::styled(untrusted::line(&c.author), Style::new().fg(accent()).bold()));
            head.push(Span::styled(format!(" · {}", ago_str(&c.when)), dim()));
            lines.push(head);
            lines.link(at, &c.url);
            body_lines(&mut lines, &c.body, "");
        }
    }
    lines
}

/// A comment's first six non-blank lines, with `…` when there's more.
fn body_lines(out: &mut Linked, body: &str, pad: &str) {
    let body: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
    for l in body.iter().take(6) {
        out.text(pad, l);
    }
    if body.len() > 6 {
        out.push(Span::styled(format!("{pad}…"), dim()));
    }
}

/// What the PR panel's lines are built from: `gh_lines` reads only this and the globals `Common`
/// copies, so while it hashes the same they're kept (`PanelLines::get`).
#[derive(Hash)]
struct GhView<'a> {
    /// A stacked ticket's standing, above the PR.
    stack: Option<Line<'static>>,
    pr: Option<Option<&'a Pr>>,
    error: Option<&'a str>,
    key: &'a str,
    closed_pr: Option<u64>,
    new: New<'a>,
    /// The spinner's frame, while the PR is looked for.
    spinner: Option<&'static str>,
    common: Common,
}

pub(super) fn draw_gh(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(at) = app.in_view() else { return };
    let tv = &app.tickets[at];
    // A stacked ticket's standing, above the PR: yellow once the base merged, as there's
    // something to do.
    let stack = app.stack_of(&tv.t).and_then(|(base, state)| {
        let pr = tv.pr.data.as_ref().and_then(Option::as_ref);
        let text = crate::stack::hint(base, pr, state, &app.default_branch(&tv.t.repo))?;
        let style =
            if state == crate::stack::State::Open { dim() } else { Style::new().fg(yellow()) };
        Some(Line::from(Span::styled(format!("↳ {text}"), style)))
    });
    let view = GhView {
        stack,
        pr: tv.pr.data.as_ref().map(Option::as_ref),
        error: tv.pr.error.as_deref(),
        key: &tv.t.key,
        closed_pr: tv.closed_pr,
        new: tv.new_gh(),
        spinner: (tv.pr.data.is_none() && tv.pr.error.is_none()).then(spinner),
        common: Common::now(),
    };
    let mut title = vec![Span::styled(" GitHub ", Style::new().bold())];
    let mut url = String::new();
    if let Some(Some(pr)) = view.pr {
        url.clone_from(&pr.url);
        // The title line opens the PR, so the number doesn't (`panel_head`).
        title.extend([Span::raw(format!("PR #{}", pr.number)), Span::raw(" ")]);
        let (state, color) = pr_state(pr);
        title.push(Span::styled(format!("{state} "), Style::new().fg(color)));
    }
    let built = app.panel_lines.get(Which::Gh, &view, inner_width(area), gh_lines);

    let tv = &mut app.tickets[at];
    tv.gh_scroll = tv.gh_scroll.min(built.max_scroll());
    // A PR always comes with its title line.
    let head = Head {
        title: panel_head(title, &url, !url.is_empty()),
        status: freshness(&tv.pr),
        hint: format!(" {} r refresh · p open · g hide ", prefix().short()),
    };
    if let Some(p) = render_panel(f, app.selection.as_ref(), area, &head, built, tv.gh_scroll) {
        app.panel = Some(p);
    }
}

fn gh_lines(v: &GhView) -> Linked {
    let mut lines = Linked::default();
    if let Some(l) = &v.stack {
        lines.push(l.clone());
        lines.push("");
    }
    match (v.pr, v.error) {
        (Some(Some(pr)), err) => {
            refresh_failed(&mut lines, err);
            lines.append(pr_lines(pr, |id| v.new.is(id)));
        }
        (Some(None), err) => {
            refresh_failed(&mut lines, err);
            lines.push(Line::from("No pull request for this ticket yet.".bold()));
            if let Some(n) = v.closed_pr {
                lines.push(Line::from(Span::styled(
                    format!("#{n} was closed without merging."),
                    dim(),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!(
                    "Looking for a branch or PR mentioning {}. Checked every 20s while this ticket is open.",
                    v.key
                ),
                dim(),
            )));
        }
        (None, Some(e)) if e == crate::github::NO_REMOTE => {
            lines.push(Line::from(Span::styled(e.to_string(), dim())));
        }
        (None, Some(e)) => {
            lines.push(Line::from(Span::styled(format!("⚠ {e}"), Style::new().fg(Color::Red))));
        }
        (None, None) => {
            let spinner = v.spinner.unwrap_or_default();
            lines.push(Line::from(Span::styled(format!("{spinner} Loading…"), dim())));
        }
    }
    lines
}

/// A panel holding the selection, rendered whole, so text scrolled out of view can be copied and
/// wrapped lines are joined again.
fn note_panel(
    selection: Option<&Selection>,
    block: &Block,
    area: Rect,
    body: &Built,
) -> Option<Panel> {
    let inner = block.inner(area);
    selection
        .is_some_and(|s| s.rect == inner && s.snapshot.is_none())
        .then(|| Panel::new(inner, &body.lines.lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PR_URL: &str = "https://github.com/acme/web/pull/7";
    const RUN: &str = "https://github.com/acme/web/actions/runs/1/job/2";
    const LONG: &str = "https://logs.example/acme/web/runs/123456789/attempts/1";

    /// A PR with a failing check and a comment with a URL in it.
    fn linked_pr() -> Pr {
        use crate::github::{Check, PrComment};
        let (pr_url, run, long) = (PR_URL, RUN, LONG);
        Pr {
            number: 7,
            title: "Fix login".into(),
            url: pr_url.into(),
            state: crate::github::PrState::Open,
            is_draft: false,
            review_decision: crate::github::Decision::Unset,
            mergeable: crate::github::Mergeable::Unknown,
            head: "eng-52".into(),
            cross_repository: false,
            head_oid: String::new(),
            base: "main".into(),
            checks: vec![Check {
                name: "CI / lint".into(),
                state: CheckState::Fail,
                when: None,
                url: run.into(),
            }],
            reviews: vec![],
            comments: vec![PrComment {
                id: "c1".into(),
                author: "bo".into(),
                body: format!("Log: {long} here"),
                url: format!("{pr_url}#issuecomment-1"),
                ..Default::default()
            }],
            threads: Ok(Default::default()),
            stamp: Default::default(),
        }
    }

    #[test]
    fn panel_cells_carry_their_links() {
        let (pr_url, run, long, pr) = (PR_URL, RUN, LONG, linked_pr());
        let area = Rect::new(2, 1, 34, 20);
        let draw_with = |scroll, titled| {
            let title = vec![Span::raw(" GitHub "), Span::raw("PR #7"), Span::raw(" ")];
            let head = Head {
                title: panel_head(title, pr_url, titled),
                status: Line::from(""),
                hint: " p open ".into(),
            };
            let body = Built::new(pr_lines(&pr, |_| false), inner_width(area));
            let mut buf = Buffer::empty(Rect::new(0, 0, 40, 22));
            draw_panel(&mut buf, area, &head, &body, scroll);
            buf
        };
        let draw = |scroll| draw_with(scroll, true);
        // Each cell's link, and its text without the escapes.
        let cell = |buf: &Buffer, x: u16, y: u16| {
            let s = buf[(x, y)].symbol();
            match s.strip_prefix("\x1b]8;") {
                Some(rest) => {
                    let (params, rest) = rest.split_once(';').unwrap();
                    assert!(params.starts_with("id=taskman-"), "{params}");
                    let (url, rest) = rest.split_once('\x07').unwrap();
                    (Some(url.to_string()), rest.strip_suffix("\x1b]8;;\x07").unwrap().to_string())
                }
                None => (None, s.to_string()),
            }
        };
        let row = |buf: &Buffer, y: u16| {
            let cells: Vec<_> = (0..40).map(|x| cell(buf, x, y)).collect();
            let text: String = cells.iter().map(|(_, t)| t.as_str()).collect();
            let linked: String =
                cells.iter().map(|(u, t)| if u.is_some() { t.as_str() } else { "" }).collect();
            let urls: Vec<String> = cells.into_iter().filter_map(|(u, _)| u).collect();
            (text.trim_end().to_string(), linked, urls)
        };
        let buf = draw(0);
        // The title line links, so the border doesn't.
        let (text, linked, _) = row(&buf, 1);
        assert!(text.starts_with("  ╭ GitHub PR #7 "), "{text}");
        assert_eq!(linked, "");
        // Without one (a tracker panel loading its issue), only the key or number on it links.
        let (text, linked, urls) = row(&draw_with(0, false), 1);
        assert!(text.starts_with("  ╭ GitHub PR #7 "), "{text}");
        assert_eq!(linked, "PR #7");
        assert!(urls.iter().all(|u| u == pr_url));
        // Inside the border and a column of padding.
        let (text, linked, _) = row(&buf, 2);
        assert_eq!(
            (text.as_str(), linked.as_str()),
            ("  │ Fix login                      │", "Fix login")
        );
        assert_eq!(
            buf[(4, 2)].diff_option,
            ratatui::buffer::CellDiffOption::ForcedWidth(std::num::NonZeroU16::MIN)
        );
        let (_, linked, _) = row(&buf, 3);
        assert_eq!(linked, "", "head → base isn't a link");
        let find =
            |buf: &Buffer, needle: &str| (0..22).find(|&y| row(buf, y).0.contains(needle)).unwrap();
        let y = find(&buf, "CI / lint");
        let (_, linked, urls) = row(&buf, y);
        assert_eq!((linked.as_str(), urls[0].as_str()), ("CI / lint", run));
        // The author opens the comment; the URL in its text, wrapped over two rows, opens itself.
        let y = find(&buf, "Log: ");
        assert_eq!(row(&buf, y - 1).1, "bo");
        let (first, second) = (row(&buf, y + 1), row(&buf, y + 2));
        assert_eq!(
            (first.0.as_str(), second.0.as_str()),
            ("  │ https://logs.example/acme/web/ │", "  │ runs/123456789/attempts/1 here │")
        );
        assert_eq!(format!("{}{}", first.1, second.1), long);
        assert!(first.2.iter().chain(&second.2).all(|u| u == long));
        // Scrolled, the links move with their text.
        let scrolled = draw(2);
        let y2 = find(&scrolled, "CI / lint");
        assert_eq!(y2 + 2, find(&buf, "CI / lint"));
        assert_eq!(row(&scrolled, y2).1, "CI / lint");
        assert_eq!(row(&scrolled, 2).1, "", "the title's row scrolled away");
    }

    /// The panel as it was drawn before only the lines in view were: every line from the top,
    /// wrapped and scrolled by the paragraph, and coded likewise for the links.
    fn drawn_whole(area: Rect, head: &Head, body: &Linked, scroll: u16) -> Buffer {
        let draw = |buf: &mut Buffer, title: Line, lines: Vec<Line>| {
            let p = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((scroll, 0));
            let block = panel(title, head.status.clone(), &head.hint);
            ratatui::widgets::Widget::render(p.block(block), area, buf);
        };
        let urls: Vec<&str> =
            head.title.urls().iter().chain(body.urls()).map(String::as_str).collect();
        let mut buf = Buffer::empty(area);
        let mut coded = Buffer::empty(area);
        let title_coded = head.title.coded(0, 0..1).remove(0);
        draw(&mut coded, title_coded, body.coded(head.title.urls().len(), 0..body.lines.len()));
        draw(&mut buf, head.title.lines[0].clone(), body.lines.clone());
        crate::links::mark_coded(&mut buf, &coded, area, &urls);
        buf
    }

    /// Drawn from the line at the top of the view, from part-way into it, a panel shows what it
    /// did drawn from its first line: at every scroll, with links cut at the view's top (the
    /// comment's URL, wrapped over two rows) and rows of a wrapped line above it.
    #[test]
    fn the_lines_in_view_draw_as_the_whole_panel_did() {
        let mut pr = linked_pr();
        pr.comments[0].body = (0..6)
            .map(|n| format!("Step {n} of the log: {LONG}/{n} shows the failure here and there."))
            .collect::<Vec<_>>()
            .join("\n");
        let area = Rect::new(2, 1, 34, 20);
        let mut lines = pr_lines(&pr, |_| false);
        // Rows with no link, where the second draw is skipped while the title has none either.
        for n in 0..20 {
            lines.push(format!("Plain line {n}."));
        }
        let body = Built::new(lines, inner_width(area));
        // The border's number links while the panel has no title line.
        for titled in [false, true] {
            let title = vec![Span::raw(" GitHub "), Span::raw("PR #7"), Span::raw(" ")];
            let head = Head {
                title: panel_head(title, PR_URL, titled),
                status: Line::from(" updated just now "),
                hint: " p open ".into(),
            };
            let (mut cut, mut plain) = (0, 0);
            for scroll in 0..=body.max_scroll() {
                let mut buf = Buffer::empty(area);
                draw_panel(&mut buf, area, &head, &body, scroll);
                let whole = drawn_whole(area, &head, &body.lines, scroll);
                assert_eq!(buf, whole, "scrolled {scroll}, titled {titled}");
                let (shown, above) = body.shown(scroll.into(), 18);
                if above > 0 && body.lines.lines[shown.start].to_string().contains(LONG) {
                    cut += 1;
                }
                if !body.lines.links_in(&shown) {
                    plain += 1;
                }
            }
            assert!(cut >= 6, "views that start part-way into a line with a link: {cut}");
            assert!(plain > 0, "views with no link");
        }
    }

    /// A line of words, wide characters, URLs, spaces and tabs, and graphemes whose string is
    /// narrower or wider than its parts: a ligature, a coeng, a sound mark, a combining accent,
    /// joiners and an emoji's presentation. (The `\` ending its first line continues the Rust
    /// string; it's no escape in the pattern.)
    const LINE: &str = "([a-z]{1,12}|日本|https://x\\.example/[a-z/]{0,30}| {1,3}|\t\
        |لا|ក្ក|ｶﾞ|e\u{301}|👩\u{200D}💻|⚠\u{FE0F}|א\u{200D}ל)*";

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// Lines wrap on their own, so their rows add up to what the panel wraps them to whole,
        /// and `shown` finds the line each row is in.
        #[test]
        fn a_panels_rows_add_up_line_by_line(
            lines in proptest::collection::vec(LINE, 0..12),
            width in 1u16..30,
        ) {
            let mut linked = Linked::default();
            for l in &lines {
                linked.text("", l);
            }
            let whole = Paragraph::new(linked.lines.clone()).wrap(Wrap { trim: false });
            let rows = whole.line_count(width);
            let built = Built::new(linked, width);
            proptest::prop_assert_eq!(built.starts.last().copied(), Some(rows));
            for row in 0..rows {
                let (shown, above) = built.shown(row, 1);
                proptest::prop_assert_eq!(built.starts[shown.start] + usize::from(above), row);
                proptest::prop_assert!(row < built.starts[shown.start + 1]);
            }
        }
    }

    /// Lines at the widths where a line's string is narrower than its graphemes, or just fits:
    /// counted as ratatui's wrapper counts them, so the rows below them start where it puts them.
    #[test]
    fn a_lines_rows_are_counted_as_the_wrapper_counts_them() {
        let cases: &[(&str, &[u16])] = &[
            ("لالالا", &[3, 4, 6]),
            ("ｶﾞｶﾞ", &[2, 3, 4, 5, 6]),
            ("ក្កក្ក", &[2, 3, 4]),
            ("abc", &[3]),
            ("abc ", &[4]),
            ("日本", &[3, 4]),
            ("", &[1]),
            ("   ", &[3]),
        ];
        for &(text, widths) in cases {
            for &width in widths {
                let line = Line::from(text);
                let rows =
                    Paragraph::new(line.clone()).wrap(Wrap { trim: false }).line_count(width);
                let mut lines = Linked::default();
                lines.push(line);
                lines.push("x");
                let built = Built::new(lines, width);
                assert_eq!(built.starts, [0, rows, rows + 1], "{text:?} at {width}");
            }
        }
    }

    /// The screen `w` by 100, where all of the tracker and PR panels show, with its colours; and
    /// how many times the panels' lines were built.
    fn panels(app: &mut App, w: u16) -> (String, usize) {
        (crate::app::test_support::draw_colours(app, w, 100), app.panel_lines.builds)
    }

    /// Each thing the panels show their lines from builds them again once changed, to what
    /// building them afresh draws; at another width, they're wrapped again; while nothing changes,
    /// they're kept.
    #[test]
    fn the_panels_lines_are_built_again_when_what_they_show_changes() {
        use crate::app::test_support::{acme_app, attach};
        use crate::github::CheckState;
        // A minute turning would build them again, where the test says nothing should.
        fix_minute(crate::util::now() / 60);
        type Change = fn(&mut App);
        fn tv(app: &mut App) -> &mut crate::app::TicketView {
            &mut app.tickets[app.sel]
        }
        fn issue(app: &mut App) -> &mut Issue {
            tv(app).jira.data.as_mut().unwrap()
        }
        fn pr(app: &mut App) -> &mut Pr {
            tv(app).pr.data.as_mut().unwrap().as_mut().unwrap()
        }
        let changes: [(&str, Change); 18] = [
            ("the description", |app| issue(app).description.push_str("\nAnd on a phone.")),
            ("a comment", |app| issue(app).comments[0].body = "Moved to the spec.".into()),
            ("a new comment", |app| {
                let mut c = issue(app).comments[0].clone();
                c.id = "c3".into();
                issue(app).comments.insert(0, c);
            }),
            ("a failed refresh", |app| tv(app).jira.error = Some("timed out".into())),
            ("the comments hidden", |app| app.prefs.show_comments = false),
            ("comments seen", |app| tv(app).t.seen_jira = Some(vec!["c1".into(), "c2".into()])),
            ("the issue loading", |app| tv(app).jira.data = None),
            ("no account", |app| app.config.accounts.clear()),
            ("the token failing", |app| {
                crate::app::test_support::token_failed(app, "ACME_LINEAR_TOKEN is not set");
            }),
            ("a light terminal", |app| {
                let probe = crate::theme::Probe { fg: None, bg: Some([255; 3]), colorfgbg: None };
                app.theme = crate::theme::Theme::new(crate::theme::Setting::Auto, &probe);
            }),
            ("a check", |app| pr(app).checks[1].state = CheckState::Pass),
            ("a review", |app| {
                let mut r = pr(app).reviews[0].clone();
                r.id = "r3".into();
                r.author = "lee-park".into();
                pr(app).reviews.push(r);
            }),
            ("a thread resolved", |app| {
                if let Ok(t) = &mut pr(app).threads {
                    t.list[0].resolved = true;
                }
            }),
            ("a PR comment", |app| pr(app).comments[0].body = "Rebased again.".into()),
            ("the PR's refresh failed", |app| tv(app).pr.error = Some("gh: timed out".into())),
            ("PR comments new", |app| tv(app).t.seen_gh = Some(Vec::new())),
            ("the PR closed", |app| {
                tv(app).pr.data = Some(None);
                tv(app).closed_pr = Some(128);
            }),
            ("the PR loading", |app| tv(app).pr.data = None),
        ];
        // `app` changed by `change` shows the change, built again, as built afresh.
        let rebuilt = |what: &str, app: &mut App, change: &dyn Fn(&mut App)| {
            let (before, builds) = panels(app, 160);
            change(app);
            let (kept, built) = panels(app, 160);
            assert!(built > builds, "{what}: not built again");
            assert_ne!(kept, before, "{what}: shows no change");
            app.panel_lines = PanelLines::default();
            assert_eq!(kept, panels(app, 160).0, "{what}");
        };
        let eng_52 = || {
            let mut app = acme_app();
            panels(&mut app, 160);
            attach(&mut app, "ENG-52", "");
            app
        };
        for (what, change) in changes {
            rebuilt(what, &mut eng_52(), &change);
        }
        // The PR closed earlier, then which one it was.
        let mut app = eng_52();
        tv(&mut app).pr.data = Some(None);
        rebuilt("the closed PR", &mut app, &|app| tv(app).closed_pr = Some(128));
        // ENG-53 is stacked on ENG-52, whose PR merges.
        let mut app = eng_52();
        app.select(app.tickets.iter().position(|tv| tv.t.key == "ENG-53").unwrap());
        rebuilt("the base merged", &mut app, &|app| {
            let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
            let pr = app.tickets[i].pr.data.as_mut().unwrap().as_mut().unwrap();
            pr.state = crate::github::PrState::Merged;
        });
        // A Local files ticket's path needs a board on disk and a poll to find its file, so it's
        // keyed directly (`a_views_every_field_keys_its_lines`); likewise the issue's URL, which
        // the screen's text doesn't show.
        // Narrower, the same lines are wrapped again.
        let mut app = acme_app();
        panels(&mut app, 160);
        attach(&mut app, "ENG-52", "");
        let (before, builds) = panels(&mut app, 160);
        let (kept, built) = panels(&mut app, 150);
        assert_eq!(built, builds);
        assert_ne!(kept, before);
        app.panel_lines = PanelLines::default();
        assert_eq!(kept, panels(&mut app, 150).0);
        // Nothing changed, nothing's built.
        let mut app = acme_app();
        let (_, builds) = panels(&mut app, 160);
        assert_eq!(panels(&mut app, 160).1, builds);
    }

    /// Beside the data, the minute (the ages), the prefix the hints name, the colours and the
    /// spinner's frame (while loading) each key the lines.
    #[test]
    fn the_minute_prefix_colours_and_spinner_key_the_lines() {
        let app = crate::app::test_support::acme_app();
        let tv = &app.tickets[0];
        let view = |common, spinner| GhView {
            stack: None,
            pr: None,
            error: None,
            key: "ENG-52",
            closed_pr: None,
            new: tv.new_gh(),
            spinner,
            common,
        };
        let theme = Theme::default();
        let at = |minute| Common { prefix: Prefix::default(), theme, minute };
        let mut lines = PanelLines::default();
        let mut builds = |v: &GhView| {
            lines.get(Which::Gh, v, 30, gh_lines);
            lines.builds
        };
        assert_eq!(builds(&view(at(1), Some("⠋"))), 1);
        assert_eq!(builds(&view(at(1), Some("⠋"))), 1);
        assert_eq!(builds(&view(at(2), Some("⠋"))), 2);
        assert_eq!(builds(&view(at(2), Some("⠙"))), 3);
        let other = Prefix::ALL.into_iter().find(|&p| p != Prefix::default()).unwrap();
        assert_eq!(builds(&view(Common { prefix: other, ..at(2) }, Some("⠙"))), 4);
        let theme = Theme { light: !theme.light, ..theme };
        assert_eq!(builds(&view(Common { theme, ..at(2) }, Some("⠙"))), 5);
    }

    /// Each of a tracker view's fields keys its lines, those the screen tests can't change among
    /// them: the issue's URL, which links but isn't shown, and a Local files ticket's path.
    #[test]
    fn a_views_every_field_keys_its_lines() {
        let app = crate::app::test_support::acme_app();
        let tv = &app.tickets[0];
        let view = |url, file: Option<&str>, account| TrackerView {
            account,
            issue: tv.jira.data.as_ref(),
            error: None,
            url,
            file: file.map(String::from),
            local: false,
            show_comments: true,
            new: tv.new_jira(),
            spinner: None,
            common: Common { prefix: Prefix::default(), theme: Theme::default(), minute: 1 },
        };
        let mut lines = PanelLines::default();
        let mut builds = |v: &TrackerView| {
            lines.get(Which::Tracker, v, 30, tracker_lines);
            lines.builds
        };
        let url = "https://linear.app/acme/issue/ENG-52";
        assert_eq!(builds(&view(url, None, None)), 1);
        assert_eq!(builds(&view(url, None, None)), 1);
        assert_eq!(builds(&view("https://linear.app/acme/issue/ENG-53", None, None)), 2);
        assert_eq!(builds(&view(url, Some("plan/doing/WP-2.md"), None)), 3);
        assert_eq!(builds(&view(url, Some("plan/done/WP-2.md"), None)), 4);
        assert_eq!(builds(&view(url, None, Some(Err("no token")))), 5);
        assert_eq!(builds(&view(url, None, Some(Ok(("Linear", "acme".into()))))), 6);
    }

    /// What a frame costs beside a long ticket and a busy PR, scrolled to the top and to the end,
    /// against the same frame with both panels hidden. Not run by default; for numbers, run
    /// `cargo test --release panel_draw_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing to read, not a check"]
    fn panel_draw_cost() {
        use crate::app::test_support::{acme_app, iso, lay_out};
        use crate::github::{CheckState, PrComment, Review, ReviewState, Thread};
        use crate::tracker::Comment;
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = acme_app();
        let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
        app.select(i);
        let para = |n: u16| {
            format!(
                "Paragraph {n}: the link expires after 15 minutes, see \
                 https://docs.example/acme/auth/{n} for the design and the threat model, \
                 and works once on any device the user signs in from."
            )
        };
        let tv = &mut app.tickets[i];
        let issue = tv.jira.data.as_mut().unwrap();
        issue.description = (0..400u16).map(para).collect::<Vec<_>>().join("\n");
        issue.comments = (0..100u16)
            .map(|n| Comment {
                id: format!("c{n}"),
                author: format!("Author {n}"),
                created: iso(60 * i64::from(n) + 30),
                body: (0..8).map(para).collect::<Vec<_>>().join("\n"),
            })
            .collect();
        let pr = tv.pr.data.as_mut().unwrap().as_mut().unwrap();
        let check = pr.checks[0].clone();
        pr.checks = (0..40usize)
            .map(|n| crate::github::Check {
                name: format!("test ({n})"),
                state: [CheckState::Pass, CheckState::Fail, CheckState::Pending][n % 3],
                ..check.clone()
            })
            .collect();
        let comment = |n: u16| PrComment {
            id: format!("p{n}"),
            author: format!("reviewer-{n}"),
            when: iso(60 * i64::from(n) + 30),
            body: (0..8).map(para).collect::<Vec<_>>().join("\n"),
            url: format!("https://github.com/acme/acme/pull/128#issuecomment-{n}"),
        };
        pr.reviews = (0..10u16)
            .map(|n| Review {
                id: format!("r{n}"),
                author: format!("reviewer-{n}"),
                state: ReviewState::Commented,
                when: iso(60 * i64::from(n) + 30),
                body: (0..8).map(para).collect::<Vec<_>>().join("\n"),
                url: String::new(),
            })
            .collect();
        pr.comments = (0..30).map(comment).collect();
        if let Ok(t) = &mut pr.threads {
            t.list = (0..20u16)
                .map(|n| Thread {
                    path: format!("src/auth/file{n}.rs"),
                    line: Some(u64::from(n) + 1),
                    resolved: false,
                    outdated: false,
                    comments: (0..3).map(comment).collect(),
                    left_out: 0,
                })
                .collect();
            t.total = 20;
        }
        // What a kept frame pays to tell its panels are unchanged: hashing their data.
        let keys = RandomState::new();
        let tv = &app.tickets[i];
        let start = std::time::Instant::now();
        for _ in 0..200 {
            std::hint::black_box(keys.hash_one((&tv.jira.data, &tv.pr.data)));
        }
        let us = start.elapsed().as_micros() / 200;
        eprintln!("{:>14}: {us:>6} µs", "hashing");
        let (w, h) = (160, 40);
        lay_out(&mut app, w, h);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut time = |app: &mut App, name: &str| {
            const FRAMES: u32 = 200;
            term.draw(|f| crate::ui::draw(f, app)).unwrap();
            let start = std::time::Instant::now();
            for _ in 0..FRAMES {
                term.draw(|f| crate::ui::draw(f, app)).unwrap();
            }
            let us = start.elapsed().as_micros() / u128::from(FRAMES);
            eprintln!("{name:>14}: {us:>6} µs a frame");
        };
        time(&mut app, "top");
        let tv = &mut app.tickets[i];
        (tv.jira_scroll, tv.gh_scroll) = (u16::MAX, u16::MAX);
        time(&mut app, "end");
        app.prefs.show_jira = false;
        app.prefs.show_gh = false;
        time(&mut app, "panels hidden");
    }
}
