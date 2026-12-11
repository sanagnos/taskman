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
//! Counts, not timings, which a busy CI runner would make flaky. Each is exact and the same on
//! every run and OS:
//! - Frames: a scenario draws when the event loop would, as `run` in main.rs decides without its
//!   timers: after a change that asks for a frame (`App::dirty`, the selected session's output),
//!   and where a scenario says so, for the frame the loop draws once a second whatever happened.
//! - Bytes: what goes to the terminal, through the same terminal as taskman's own (`backend`,
//!   `links::Runs`), so ratatui's diff counts: a cell changed for nothing costs bytes.
//! - Allocations: made on the scenario's own thread during `Terminal::draw`, which is the work of
//!   building a frame (its lines, layouts and markdown) where the bytes are only what changed.
//!   Each scenario runs on a thread of its own, so thread-local state (ratatui's layout cache) is
//!   always as new, whether the runner gives a test a thread (cargo test) or a process (nextest).
//!
//! What varies the bytes from run to run is fixed in each frame, as `ui::drop_colours` edits it:
//! the spinner, which follows the clock, shows its first frame, and the version in the sidebar is
//! blanked, so a release whose version is longer changes no count. Times are relative to now and
//! in the middle of their age bucket (`test_support::iso`), and the screens have fixed sizes.

use crate::app::App;
use crate::app::test_support::{
    HOUR, MIN, acme_app, attach, ctrl, iso, key, lay_out, long_sidebar,
};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;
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

/// A scenario under way: the app, and the terminal it draws to, as taskman's event loop has them.
struct Run {
    app: App,
    term: Terminal<crate::backend::Backend<crate::links::Runs<Bytes>>>,
    size: (u16, u16),
    bytes: Rc<Cell<u64>>,
    work: Work,
}

impl Run {
    fn new(app: App, w: u16, h: u16) -> Self {
        let bytes = Rc::new(Cell::new(0));
        let backend = crate::backend::Backend::new(crate::links::Runs::new(Bytes(bytes.clone())));
        let viewport = Viewport::Fixed(Rect::new(0, 0, w, h));
        let term = Terminal::with_options(backend, TerminalOptions { viewport }).unwrap();
        let mut run = Self { app, term, size: (w, h), bytes, work: Work::default() };
        run.draw();
        run
    }

    /// A frame, as the event loop draws one.
    fn draw(&mut self) {
        // Laid out first, as `tick` lays it out before each frame: `ui::draw` then finds it done.
        let (w, h) = self.size;
        lay_out(&mut self.app, w, h);
        self.app.take_redraw();
        let app = &mut self.app;
        let (drawn, n) = allocations(|| {
            self.term.draw(|f| {
                super::draw(f, app);
                fix(f.buffer_mut());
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

    /// The terminal takes a new size, as the event loop finds it: cleared, and drawn again.
    fn resize(&mut self, w: u16, h: u16) {
        self.size = (w, h);
        self.term.resize(Rect::new(0, 0, w, h)).unwrap();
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

/// Sets what would vary from run to run in a frame: the spinner shows its first frame, and the
/// version's cells are blanks.
fn fix(buf: &mut Buffer) {
    let spinner = super::SPINNER;
    let version: Vec<String> =
        format!("v{}", env!("CARGO_PKG_VERSION")).chars().map(String::from).collect();
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if spinner[1..].contains(&buf[(x, y)].symbol()) {
                buf[(x, y)].set_symbol(spinner[0]);
            }
            let cells = x..area.right();
            if cells.len() >= version.len()
                && version.iter().zip(cells.clone()).all(|(c, x)| buf[(x, y)].symbol() == c)
            {
                for x in cells.take(version.len()) {
                    buf[(x, y)].set_symbol(" ");
                }
            }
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

/// Nothing happens: the loop draws once a second, for the ages.
fn idle() -> Work {
    let mut run = eng_52();
    for _ in 0..5 {
        run.draw();
    }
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

/// A scenario's name, as the file has it, and the scenario.
type Scenario = (&'static str, fn() -> Work);

const SCENARIOS: &[Scenario] = &[
    ("idle", idle),
    ("streaming", streaming),
    ("background_output", background_output),
    ("long_panel", long_panel),
    ("pane_scrollback", pane_scrollback),
    ("resize", resize),
    ("long_sidebar", long_sidebar_selection),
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
        "# The work drawing does in each scenario of src/ui/work.rs: frames drawn, bytes written to\n\
         # the terminal, allocations while drawing. Exact: a change either way fails drawing_work.\n\
         # Rewrite it with TASKMAN_UPDATE_DRAWING_WORK=1 cargo test drawing_work\n",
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
    for (s, m, _) in expected {
        if !found.iter().any(|(fs, fm, _)| fs == s && fm == m) {
            out.push(format!("{s} {m}: in the file, but no scenario counts it"));
        }
    }
    out
}

#[test]
fn drawing_work() {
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
    let expected = parse("# note\nidle bytes 100\nidle frames 5\ngone bytes 1\n");
    let found = [("idle".to_string(), "bytes", 150), ("idle".to_string(), "frames", 4)];
    assert_eq!(
        compare(&expected, &found),
        [
            "idle bytes: 100 -> 150 (+50, +50.0%), higher: drawing does more work",
            "idle frames: 5 -> 4 (-1, -20.0%), lower: tighten the file",
            "gone bytes: in the file, but no scenario counts it",
        ]
    );
    let lines = [("idle".to_string(), "bytes", 7)];
    assert_eq!(compare(&parse(&render(&lines)), &lines), Vec::<String>::new());
}

#[test]
fn fixes_the_spinner_and_the_version() {
    let area = Rect::new(0, 0, 30, 1);
    let mut buf = Buffer::empty(area);
    let text = format!(" taskman v{} {}", env!("CARGO_PKG_VERSION"), super::SPINNER[3]);
    buf.set_string(0, 0, &text, ratatui::style::Style::default());
    fix(&mut buf);
    let blank = " ".repeat(env!("CARGO_PKG_VERSION").len() + 1);
    let fixed = format!(" taskman {blank} {}", super::SPINNER[0]);
    let row: String = (0..30).map(|x| buf[(x, 0)].symbol()).collect();
    assert_eq!(row.trim_end(), fixed);
}
