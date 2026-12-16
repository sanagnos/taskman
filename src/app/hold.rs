//! Keys held back from a session that has just come to be shown, until the keyboard has been
//! quiet for a moment: the needs-you view's session (`answer::Answer::arming`) and one opened from
//! the tiles (`tiles::Tiles::hold`). Each key or paste dropped meanwhile starts the wait again,
//! so typing that began before the session showed, or a key held down, can't land in a prompt
//! not seen yet however long it goes on.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyHold {
    /// Until when keys are dropped: None once they go through.
    until: Option<Instant>,
    /// How long the keyboard must be quiet before they do.
    quiet: Duration,
}

impl KeyHold {
    /// Keys held from now, until the keyboard has been quiet for `quiet`.
    pub fn from_now(quiet: Duration) -> KeyHold {
        KeyHold { until: Some(Instant::now() + quiet), quiet }
    }

    /// Keys go through; a hold of `quiet` once one starts.
    pub fn off(quiet: Duration) -> KeyHold {
        KeyHold { until: None, quiet }
    }

    pub fn held(&self) -> bool {
        self.until.is_some()
    }

    /// How long until keys go through, if they're held, should none come meanwhile.
    pub fn ends_in(&self) -> Option<Duration> {
        self.until.map(|t| t.saturating_duration_since(Instant::now()))
    }

    /// Lets keys through once the keyboard has been quiet long enough: true when that's now.
    pub fn settle(&mut self) -> bool {
        let over = self.until.is_some_and(|t| Instant::now() >= t);
        if over {
            self.until = None;
        }
        over
    }

    /// The session has just come into sight: the wait, if keys are held, counts from now.
    pub fn restart(&mut self) {
        if self.until.is_some() {
            self.until = Some(Instant::now() + self.quiet);
        }
    }

    /// A key or paste came: true when it's to be dropped, which starts the wait again.
    pub fn hold_key(&mut self) -> bool {
        if self.until.is_none() {
            return false;
        }
        self.until = Some(Instant::now() + self.quiet);
        true
    }

    /// For tests: the wait, if keys are held, ends at `at` (`Instant::now()` for one just over).
    #[cfg(test)]
    pub fn end_at(&mut self, at: Instant) {
        if self.until.is_some() {
            self.until = Some(at);
        }
    }

    /// For tests: keys go through from now.
    #[cfg(test)]
    pub fn release(&mut self) {
        self.until = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_while_held_is_dropped_and_starts_the_wait_again() {
        let quiet = Duration::from_millis(500);
        let mut hold = KeyHold::from_now(quiet);
        hold.end_at(Instant::now() + Duration::from_millis(10));
        assert!(hold.hold_key());
        assert!(hold.ends_in().unwrap() > Duration::from_millis(400), "not restarted");
        assert!(!hold.settle(), "settled mid-wait");
        hold.end_at(Instant::now());
        assert!(hold.settle() && !hold.held());
        assert!(!hold.hold_key(), "a key after the wait was dropped");
        assert!(!KeyHold::off(quiet).held());
    }
}
