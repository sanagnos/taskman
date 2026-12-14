//! The terminal's background, against the binary in a pty with a stub session: a terminal that
//! says it's white gets a light footer and selection, the selected card's name a dark teal, and a
//! session asking for the background is told white; one that doesn't say is taken as dark, as
//! before.

mod common;

use common::{Tui, project, scratch_dir, script, stub_tools, stubbed};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(60);

/// taskman on the project in `dir` as if in tmux: `TMUX` set, to a socket that isn't there, and a
/// tmux that fails, so nothing reaches a real tmux server.
fn in_tmux(dir: &Path) -> Command {
    script(
        &stub_tools(dir),
        "tmux",
        "#!/bin/sh\necho \"tmux is stubbed in the tests\" >&2\nexit 1\n",
    );
    let mut cmd = stubbed(dir);
    cmd.env("TMUX", "/nonexistent/tmux-socket,1,0");
    cmd
}

/// The footer's background, at the start of the bottom row `row`.
fn footer(tui: &Tui, row: u16) -> Option<vt100::Color> {
    tui.with(|t| t.screen().cell(row, 0).map(|c| c.bgcolor()))
}

/// Waits for the footer, at the start of the bottom row `row`, to be on a colour `done` takes,
/// and returns it; fails with `what` and the colour it has.
fn wait_footer(
    tui: &Tui,
    row: u16,
    what: &str,
    done: impl Fn(vt100::Color) -> bool,
) -> vt100::Color {
    let ok = common::wait_until(|| footer(tui, row).is_some_and(&done));
    let has = footer(tui, row);
    assert!(ok, "{what}: the footer's first cell has {has:?}; the screen:\n{}", tui.text());
    has.unwrap()
}

/// The footer's background, at the start of the bottom row `row`, once it's drawn: a frame can
/// reach the screen in more than one read, and the footer, its last row, comes after the session's
/// lines above it.
fn footer_drawn(tui: &Tui, row: u16) -> vt100::Color {
    wait_footer(tui, row, "the footer drawn with a background", |c| c != vt100::Color::Default)
}

fn quit(tui: &mut Tui) {
    tui.send(b"\x01q");
    tui.wait_text("Quit taskman?");
    tui.send(b"\r");
    assert!(tui.wait_exit().success());
}

#[test]
fn a_light_terminal_draws_light_and_tells_the_sessions() {
    let dir = scratch_dir("theme-light");
    project(&dir, &["ENG-1"]);
    let mut tui = Tui::start_light("theme-light", &dir, stubbed(&dir), LIMIT);
    tui.wait_text("stub ready for ENG-1");
    // The footer, the bottom row, on the light grey; the selected card too.
    assert_eq!(footer_drawn(&tui, 39), vt100::Color::Idx(254));
    let (col, row) = tui.wait_text("┃ ENG-1");
    let card = tui.with(|t| t.screen().cell(row, col + 2).map(|c| (c.fgcolor(), c.bgcolor())));
    assert_eq!(card, Some((vt100::Color::Idx(24), vt100::Color::Idx(254))));

    tui.send(b"colour\r");
    tui.wait_text("colour ]11;rgb:ffff/ffff/ffff");
    quit(&mut tui);
}

#[test]
fn a_terminal_that_does_not_say_is_dark() {
    let dir = scratch_dir("theme-dark");
    project(&dir, &["ENG-1"]);
    let mut tui = Tui::start("theme-dark", &dir, stubbed(&dir), LIMIT);
    tui.wait_text("stub ready for ENG-1");
    assert_eq!(footer_drawn(&tui, 39), vt100::Color::Idx(236));
    // The selected card's name in the terminal's own cyan.
    let (col, row) = tui.wait_text("┃ ENG-1");
    let card = tui.with(|t| t.screen().cell(row, col + 2).map(|c| c.fgcolor()));
    assert_eq!(card, Some(vt100::Color::Idx(6)));

    tui.send(b"colour\r");
    tui.wait_text("colour ]11;rgb:1e1e/1e1e/1e1e");
    quit(&mut tui);
}

/// In tmux, where the background service runs taskman, the terminal is asked again when the focus
/// comes back, as it does when a client attaches: its answer redraws light and is what sessions
/// are told from then, and keys typed around it all reach the session.
#[test]
fn in_tmux_the_colours_come_again_with_the_focus() {
    let dir = scratch_dir("theme-again");
    project(&dir, &["ENG-1"]);
    let mut tui = Tui::start("theme-again", &dir, in_tmux(&dir), LIMIT);
    tui.wait_text("stub ready for ENG-1");
    assert_eq!(footer_drawn(&tui, 39), vt100::Color::Idx(236), "nothing answered at start");
    let asked =
        |tui: &Tui| tui.with(|t| t.raw.windows(7).filter(|w| w == b"\x1b]11;?\x07").count());
    let before = asked(&tui);

    tui.send(b"\x1b[I");
    tui.wait_until("the colours asked for again", || asked(&tui) > before);
    tui.send(b"ec\x1b]10;rgb:0000/0000/0000\x07\x1b]11;rgb:ffff/ffff/ffff\x07ho\r");
    tui.wait_text("got: echo");
    wait_footer(&tui, 39, "a light footer", |c| c == vt100::Color::Idx(254));

    tui.send(b"colour\r");
    tui.wait_text("colour ]11;rgb:ffff/ffff/ffff");
    quit(&mut tui);
}

/// A client attaching to tmux at another size gives the pane a new size and the focus at once, and
/// crossterm can read a focus report that comes with a resize only with the next input (seen with
/// tmux 3.4; a pty here doesn't time them so): so the new size alone asks again too.
#[test]
fn in_tmux_the_colours_come_again_with_a_new_size() {
    let dir = scratch_dir("theme-resize");
    project(&dir, &["ENG-1"]);
    let mut tui = Tui::start("theme-resize", &dir, in_tmux(&dir), LIMIT);
    tui.wait_text("stub ready for ENG-1");
    let asked =
        |tui: &Tui| tui.with(|t| t.raw.windows(7).filter(|w| w == b"\x1b]11;?\x07").count());
    let before = asked(&tui);

    tui.resize(30, 120);
    tui.wait_until("the colours asked for again", || asked(&tui) > before);
    tui.send(b"\x1b]11;rgb:ffff/ffff/ffff\x07");
    wait_footer(&tui, 29, "a light footer", |c| c == vt100::Color::Idx(254));
    quit(&mut tui);
}
