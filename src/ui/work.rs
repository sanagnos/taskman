//! The work drawing does, counted in fixed scenarios on the mock project (`test_support::acme_app`)
//! and checked against `drawing_work.txt`: the frames drawn, the bytes written to the terminal
//! and the allocations made while drawing. A change that makes drawing do more, or less, changes a
//! count and fails `drawing_work` until the file is rewritten on purpose, so the change shows in
//! its diff:
//!
//! ```text
//! TASKMAN_UPDATE_DRAWING_WORK=1 cargo test drawing_work
//! ```
//!
//! Counts, not timings, which a busy CI runner would make flaky. Each is exact:
//! - Frames: a scenario draws when the event loop would, as `run` in main.rs decides, but without
//!   `tick`: after a change that asks for a frame (`App::dirty`, the selected session's output),
//!   and in `idle`, the frames the loop draws in a second with nothing happening. Most scenarios'
//!   frames are their events, one each; `background_output` and `idle` test the loop's decision.
//! - Bytes: what goes to the terminal, through the same terminal as taskman's own (`backend`,
//!   `links::Runs`, colours forced on as `main` forces them), so ratatui's diff counts: a cell
//!   changed for nothing costs bytes. Only the size is fixed (`FixedSize`), never asked of a
//!   terminal.
//! - Allocations: made on the scenario's own thread during `Terminal::draw`, which is the work of
//!   building a frame (its lines, layouts and markdown) where the bytes are only what changed.
//!   Each scenario runs on a thread of its own, so thread-local state (ratatui's layout cache) is
//!   always as new, whether the runner gives a test a thread (cargo test) or a process (nextest).
//!   They hold for the test profile only: an optimised build (`cargo test --release`) can leave
//!   allocations out, and fails.
//!
//! What would vary from run to run is fixed in each frame's buffer before it's written, where
//! `main` applies `ui::drop_colours`: the spinner, which follows the clock, steps once a frame, in
//! every scenario, so its cell is rewritten in each. The sidebar draws the version 0.0.0 in the
//! unit tests (`sidebar::VERSION`), as the version's length would move the allocations: a release
//! changes no count. Times are relative to now and in the middle of their age bucket
//! (`test_support::iso`), the minute the tracker and PR panels keep their lines for is fixed
//! (`panels::fix_minute`), and the screens have fixed sizes.

use crate::app::App;
use crate::app::test_support::{
    HOUR, MIN, acme_app, attach, ctrl, iso, key, lay_out, long_sidebar,
};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::{ClearType, WindowSize};
use ratatui::buffer::{Buffer, Cell as BufferCell};
use ratatui::layout::{Position, Rect, Size};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// The unit tests' allocator (main.rs): the system's, counting the allocations made on a thread
/// while it's `counting`.
pub(crate) struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn note() {
    // `try_with`: an allocation can come while the thread's locals are being torn down. Neither
    // local allocates, being `const` with nothing to drop.
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
    }
}

/// Runs `f` with this thread's allocations not counted.
fn uncounted<T>(f: impl FnOnce() -> T) -> T {
    let was = COUNTING.replace(false);
    let out = f();
    COUNTING.set(was);
    out
}

/// The allocations `f` makes on this thread.
fn allocations<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = ALLOCATIONS.get();
    COUNTING.set(true);
    let out = f();
    COUNTING.set(false);
    (out, ALLOCATIONS.get() - before)
}

// SAFETY: each method hands its arguments to the system allocator's own, unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: as the caller of `alloc` guarantees.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: as the caller of `alloc_zeroed` guarantees.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        // SAFETY: as the caller of `realloc` guarantees.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as the caller of `dealloc` guarantees.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// The terminal's output, counted.
struct Bytes(Rc<Cell<u64>>);

impl Write for Bytes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.set(self.0.get() + buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a scenario's drawing cost.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Work {
    frames: u64,
    bytes: u64,
    allocations: u64,
}

/// taskman's own terminal (`backend::Backend`) at a fixed size: crossterm would ask the terminal
/// the tests run in, or `tput`, and nothing else is asked of the terminal.
struct FixedSize {
    inner: crate::backend::Backend<crate::links::Runs<Bytes>>,
    size: Size,
}

impl ratatui::backend::Backend for FixedSize {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a BufferCell)>,
    {
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Err(io::Error::other("a scenario asked the terminal where its cursor is"))
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        Ok(self.size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize { columns_rows: self.size, pixels: Size::default() })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A scenario under way: the app, and the terminal it draws to, as taskman's event loop has them.
struct Run {
    app: App,
    term: Terminal<FixedSize>,
    bytes: Rc<Cell<u64>>,
    work: Work,
}

impl Run {
    fn new(app: App, w: u16, h: u16) -> Self {
        let bytes = Rc::new(Cell::new(0));
        let inner = crate::backend::Backend::new(crate::links::Runs::new(Bytes(bytes.clone())));
        // Full screen, as main.rs has it: `Terminal::draw` resizes it when the size changes.
        let term = Terminal::new(FixedSize { inner, size: Size::new(w, h) }).unwrap();
        // The default branches, which the sidebar asks for, are looked for on disk once a
        // project: not drawing's work, and what's found depends on the machine.
        for p in &app.projects {
            app.default_branch_of(&p.repo);
        }
        // The panels keep their lines while the minute holds: one turning mid-scenario would
        // build them again, so it's fixed for the scenario's thread.
        super::panels::fix_minute(crate::util::now() / 60);
        let mut run = Self { app, term, bytes, work: Work::default() };
        run.draw();
        run
    }

    /// A frame, as the event loop draws one.
    fn draw(&mut self) {
        // Laid out first, as `tick` lays it out before each frame: `ui::draw` then finds it done.
        let Size { width, height } = self.term.backend().size;
        lay_out(&mut self.app, width, height);
        self.app.take_redraw();
        let (app, frame) = (&mut self.app, self.work.frames);
        let (drawn, n) = allocations(|| {
            self.term.draw(|f| {
                super::draw(f, app);
                uncounted(|| fix(f.buffer_mut(), frame));
            })
        });
        drawn.unwrap();
        self.work.frames += 1;
        self.work.allocations += n;
    }

    /// A frame if the event loop would draw one now, after what came since the last.
    fn pass(&mut self) {
        if self.app.dirty.load(Ordering::Relaxed) || self.app.selected_fresh() {
            self.draw();
        }
    }

    /// The frames the event loop draws in a second with nothing happening: at the spinner's
    /// pace while the last frame showed one (`ui::animated`), else one, for the ages.
    fn second(&mut self) {
        let mut ms = 0;
        while ms < 1000 {
            ms += if super::animated() { 100 } else { 1000 };
            self.draw();
        }
    }

    /// An event read from the terminal, handled as the event loop handles it.
    fn event(&mut self, ev: Event) {
        crate::on_event(&mut self.app, ev);
        self.pass();
    }

    fn keys(&mut self, keys: &[crossterm::event::KeyEvent]) {
        for &k in keys {
            self.event(Event::Key(k));
        }
    }

    fn wheel(&mut self, kind: MouseEventKind, at: Rect) {
        let (column, row) = (at.x + 2, at.y + 2);
        self.event(Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }));
    }

    /// The terminal takes a new size, as the event loop finds it: the next frame clears the
    /// screen and draws it all (`Terminal::autoresize`).
    fn resize(&mut self, w: u16, h: u16) {
        self.term.backend_mut().size = Size::new(w, h);
        self.app.resized(std::time::Instant::now());
        self.app.dirty.store(true, Ordering::Relaxed);
        self.pass();
    }

    /// Output from ticket `key`'s session.
    fn output(&mut self, key: &str, bytes: &str) {
        let tv = self.app.tickets.iter().find(|tv| tv.t.key == key).unwrap();
        tv.session.as_ref().unwrap().output(bytes.replace('\n', "\r\n").as_bytes());
        self.pass();
    }

    fn done(self) -> Work {
        Work { bytes: self.bytes.get(), ..self.work }
    }
}

/// Sets the spinner to the step for the frame's number, rather than the clock's.
fn fix(buf: &mut Buffer, frame: u64) {
    let spinner = super::SPINNER;
    let step = spinner[usize::try_from(frame).unwrap_or(0) % spinner.len()];
    for cell in &mut buf.content {
        if spinner.contains(&cell.symbol()) {
            cell.set_symbol(step);
        }
    }
}

const SESSION: &str = "\x1b[1m✻ Welcome to Claude Code\x1b[0m\n\n> Add the magic link sign-in\n\n\
● I'll start with the token table.\n\n  ⎿  Wrote src/auth/link.rs\n\n> ";

/// `acme_app` at 160 by 40 with ENG-52, selected, showing a session.
fn eng_52() -> Run {
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    Run::new(app, 160, 40)
}

/// A step of a session's work, as a CLI writes it.
fn step(i: usize) -> String {
    format!(
        "● Step {i}: updated the token table\n  ⎿  Wrote src/auth/link_{i}.rs (+{} -3)\n",
        10 + i
    )
}

/// A second with nothing happening, while ENG-61 works and its card's spinner turns.
fn idle() -> Work {
    let mut run = eng_52();
    run.second();
    run.done()
}

/// The selected session writes, step by step.
fn streaming() -> Work {
    let mut run = eng_52();
    for i in 0..20 {
        run.output("ENG-52", &step(i));
    }
    run.done()
}

/// The needs-you view (`prefix W`) opened on ENG-53, waiting on the user, whose session writes
/// step by step: it's drawn as the selected one would be, the list in the sidebar's place.
fn needs_you_view() -> Work {
    let mut run = eng_52();
    attach(&mut run.app, "ENG-53", SESSION);
    let tv = run.app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-53").unwrap();
    tv.status.state = crate::app::AgentState::Needs;
    tv.status.waiting_since = Some(crate::util::now() - 30 * 60 - 30);
    run.keys(&[ctrl('a'), key(KeyCode::Char('W'))]);
    let shown = run.app.answer_shown().map(|i| run.app.tickets[i].t.key.clone());
    assert_eq!(shown.as_deref(), Some("ENG-53"), "the longest waiting shows first");
    for i in 0..20 {
        run.output("ENG-53", &step(i));
    }
    run.done()
}

/// Another ticket's session writes: no frame is due for it.
fn background_output() -> Work {
    let mut run = eng_52();
    attach(&mut run.app, "ENG-61", SESSION);
    for i in 0..20 {
        run.output("ENG-61", &step(i));
    }
    run.done()
}

/// A long issue in the tracker panel, scrolled down with the wheel and back up.
fn long_panel() -> Work {
    let mut app = acme_app();
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-52").unwrap();
    let issue = tv.jira.data.as_mut().unwrap();
    issue.description = (1..=30)
        .map(|i| {
            format!(
                "## Part {i}\n\nThe link in part {i} carries a **token** and the `next` page; \
                 see [the spec](https://example.com/spec/{i}) for why it expires.\n\n\
                 - one use only\n- 15 minutes\n"
            )
        })
        .collect();
    issue.comments = (0..20)
        .map(|i| crate::tracker::Comment {
            id: format!("c{i}"),
            author: if i % 2 == 0 { "Sam Okafor" } else { "Dana Reyes" }.into(),
            created: iso(i64::from(i + 1) * HOUR + 30 * MIN),
            body: format!("Comment {i}: can the link carry the page the user came from?"),
        })
        .collect();
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    let mut run = Run::new(app, 160, 40);
    let panel = run.app.areas.jira.unwrap();
    for _ in 0..10 {
        run.wheel(MouseEventKind::ScrollDown, panel);
    }
    for _ in 0..10 {
        run.wheel(MouseEventKind::ScrollUp, panel);
    }
    run.done()
}

/// The session's history scrolled back with the wheel and forward again.
fn pane_scrollback() -> Work {
    let mut run = eng_52();
    let history: String = (1..=300).map(|n| format!("line {n}\n")).collect();
    run.output("ENG-52", &history);
    let pane = run.app.areas.claude;
    for _ in 0..10 {
        run.wheel(MouseEventKind::ScrollUp, pane);
    }
    for _ in 0..10 {
        run.wheel(MouseEventKind::ScrollDown, pane);
    }
    run.done()
}

/// The terminal made smaller, then as it was.
fn resize() -> Work {
    let mut run = eng_52();
    run.resize(120, 30);
    run.resize(160, 40);
    run.done()
}

/// A sidebar longer than the screen, the selection moved down it and back with the prefix's
/// arrows.
fn long_sidebar_selection() -> Work {
    let mut run = Run::new(long_sidebar(40), 160, 40);
    for code in [KeyCode::Down; 15].into_iter().chain([KeyCode::Up; 15]) {
        run.keys(&[ctrl('a'), key(code)]);
    }
    run.done()
}

/// The Tiles layout through its three levels: every project, the cursor moved along them; into
/// acme, its cards moved through, down a long list and back; into a session; out again.
fn tiles() -> Work {
    let mut app = long_sidebar(20);
    app.set_layout(crate::store::Layout::Tiles);
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    let mut run = Run::new(app, 160, 40);
    run.keys(&[key(KeyCode::Right), key(KeyCode::Left), key(KeyCode::Enter)]);
    run.keys(&[key(KeyCode::Down); 8]);
    run.keys(&[key(KeyCode::Up); 8]);
    run.keys(&[key(KeyCode::Enter)]);
    run.keys(&[ctrl('a'), key(KeyCode::Esc), key(KeyCode::Esc)]);
    run.done()
}

/// A scenario's name, as the file has it, and the scenario.
type Scenario = (&'static str, fn() -> Work);

const SCENARIOS: &[Scenario] = &[
    ("idle", idle),
    ("streaming", streaming),
    ("background_output", background_output),
    ("needs_you_view", needs_you_view),
    ("long_panel", long_panel),
    ("pane_scrollback", pane_scrollback),
    ("resize", resize),
    ("long_sidebar", long_sidebar_selection),
    ("tiles", tiles),
];

const FILE: &str = "src/ui/drawing_work.txt";
const UPDATE: &str = "TASKMAN_UPDATE_DRAWING_WORK";

/// Each scenario's counts as the file's lines: scenario, measure, count.
fn lines(found: &[(&str, Work)]) -> Vec<(String, &'static str, u64)> {
    found
        .iter()
        .flat_map(|(name, w)| {
            [("frames", w.frames), ("bytes", w.bytes), ("allocations", w.allocations)]
                .map(|(measure, n)| (name.to_string(), measure, n))
        })
        .collect()
}

fn parse(text: &str) -> Vec<(String, String, u64)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut f = l.split_whitespace();
            let (Some(s), Some(m), Some(n), None) = (f.next(), f.next(), f.next(), f.next()) else {
                panic!("{FILE}: not `scenario measure count`: {l:?}");
            };
            (s.into(), m.into(), n.parse().unwrap_or_else(|_| panic!("{FILE}: {l:?}")))
        })
        .collect()
}

fn render(lines: &[(String, &str, u64)]) -> String {
    let mut out = String::from(
        "# The work drawing does in each scenario of src/ui/work.rs: frames drawn,\n\
         # bytes written to the terminal, allocations while drawing. Exact: a change\n\
         # either way fails drawing_work. Rewrite it with\n\
         # TASKMAN_UPDATE_DRAWING_WORK=1 cargo test drawing_work\n",
    );
    for (s, m, n) in lines {
        out.push_str(&format!("{s:<20} {m:<12} {n}\n"));
    }
    out
}

/// What differs between the counts expected and those found, a line each; empty when they agree.
fn compare(expected: &[(String, String, u64)], found: &[(String, &str, u64)]) -> Vec<String> {
    let mut out = Vec::new();
    for (s, m, n) in found {
        match expected.iter().find(|(es, em, _)| es == s && em == m) {
            None => out.push(format!("{s} {m}: {n}, not in the file")),
            Some(&(_, _, was)) if was != *n => {
                let change = i128::from(*n) - i128::from(was);
                // In tenths of a percent, as a small rise is still one.
                let tenths = (change * 1000 / i128::from(was.max(1))).abs();
                let sign = if change > 0 { '+' } else { '-' };
                let percent = format!("{sign}{}.{}%", tenths / 10, tenths % 10);
                let what = if change > 0 {
                    "higher: drawing does more work"
                } else {
                    "lower: tighten the file"
                };
                out.push(format!("{s} {m}: {was} -> {n} ({change:+}, {percent}), {what}"));
            }
            Some(_) => {}
        }
    }
    for (i, (s, m, _)) in expected.iter().enumerate() {
        if !found.iter().any(|(fs, fm, _)| fs == s && fm == m) {
            out.push(format!("{s} {m}: in the file, but no scenario counts it"));
        }
        // As a merge could leave it: only the first would be compared.
        if expected[..i].iter().any(|(es, em, _)| es == s && em == m) {
            out.push(format!("{s} {m}: in the file twice"));
        }
    }
    out
}

#[test]
fn drawing_work() {
    // As `main` does: under NO_COLOR, crossterm would write each colour as a reset.
    crossterm::style::force_color_output(true);
    let found: Vec<(&str, Work)> = SCENARIOS
        .iter()
        .map(|&(name, scenario)| (name, std::thread::spawn(scenario).join().unwrap()))
        .collect();
    let found = lines(&found);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FILE);
    if std::env::var_os(UPDATE).is_some() {
        std::fs::write(&path, render(&found)).unwrap();
        return;
    }
    let expected = parse(&std::fs::read_to_string(&path).unwrap_or_default());
    let diff = compare(&expected, &found);
    assert!(
        diff.is_empty(),
        "the work drawing does differs from {FILE}:\n  {}\n\nIf that's meant, rewrite the file and \
         commit it with the change:\n  {UPDATE}=1 cargo test drawing_work",
        diff.join("\n  ")
    );
}

#[test]
fn compares_counts_either_way() {
    let expected = parse("# note\nidle bytes 100\nidle frames 5\ngone bytes 1\nidle frames 4\n");
    let found = [("idle".to_string(), "bytes", 150), ("idle".to_string(), "frames", 4)];
    assert_eq!(
        compare(&expected, &found),
        [
            "idle bytes: 100 -> 150 (+50, +50.0%), higher: drawing does more work",
            "idle frames: 5 -> 4 (-1, -20.0%), lower: tighten the file",
            "gone bytes: in the file, but no scenario counts it",
            "idle frames: in the file twice",
        ]
    );
    let lines = [("idle".to_string(), "bytes", 7)];
    assert_eq!(compare(&parse(&render(&lines)), &lines), Vec::<String>::new());
}

/// The sidebar draws 0.0.0 rather than the version, so a release changes no count: a longer
/// version would take an allocation more in each frame. The version is fixed when the tests are
/// built, so one binary can't draw two; this checks the one drawn is the fixed one.
#[test]
fn draws_a_fixed_version() {
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    let mut term = Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
    term.draw(|f| super::draw(f, &mut app)).unwrap();
    let screen = term.backend().to_string();
    assert!(screen.contains(" taskman v0.0.0 "), "{screen}");
}

/// The spinner shows the step for the frame's number, whichever the clock gave.
#[test]
fn steps_the_spinner_with_the_frame() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
    buf.set_string(0, 0, super::SPINNER[3], ratatui::style::Style::default());
    fix(&mut buf, 5);
    assert_eq!(buf[(0, 0)].symbol(), super::SPINNER[5]);
}
