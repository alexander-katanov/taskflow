//! When to draw and what reaches the terminal.
//!
//! [`Pace`] decides when a frame is rendered: only after something that can change it, and no more
//! than ~30 a second for session output alone. [`Quiet`] then writes to the terminal only what
//! differs from the frame on screen, so a rendered but unchanged frame costs no output at all.

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use std::io;
use std::time::{Duration, Instant};

/// Least time between two frames drawn for session output.
pub(super) const OUTPUT_GAP: Duration = Duration::from_millis(33);
/// The same for the first output after a key or paste, so that its echo does not wait.
const ECHO_GAP: Duration = Duration::from_millis(5);
/// How long after a key or paste output counts as its echo.
const ECHO_WINDOW: Duration = Duration::from_millis(100);

/// What a look at the attached session brought.
#[derive(Debug, PartialEq)]
pub(super) enum Pumped {
    Nothing,
    Output,
    /// it ended, failed or lost the server: the board is back
    Ended,
}

#[derive(Default)]
pub(super) struct Pace {
    /// something other than session output changed: draw at once
    now: bool,
    /// session output not drawn yet
    output: bool,
    last: Option<Instant>,
    echo_until: Option<Instant>,
}

impl Pace {
    /// Mouse, resize, focus, refreshed data or an ended flash message.
    pub(super) fn changed(&mut self) {
        self.now = true;
    }

    /// A key or paste: its echo (the next output) is not held back. Only that one frame: the rest
    /// of a busy session stays under the limit while you type.
    pub(super) fn typed(&mut self, at: Instant) {
        self.now = true;
        self.echo_until = Some(at + ECHO_WINDOW);
    }

    pub(super) fn output(&mut self) {
        self.output = true;
    }

    /// How long until the pending change is to be drawn (zero: now). None: nothing to draw.
    pub(super) fn due_in(&self, at: Instant) -> Option<Duration> {
        if self.now {
            return Some(Duration::ZERO);
        }
        if !self.output {
            return None;
        }
        let gap = if self.echo_until.is_some_and(|t| at < t) { ECHO_GAP } else { OUTPUT_GAP };
        Some(self.last.map_or(Duration::ZERO, |l| (l + gap).saturating_duration_since(at)))
    }

    pub(super) fn drawn(&mut self, at: Instant) {
        // the echo went out with this frame
        if self.output {
            self.echo_until = None;
        }
        self.now = false;
        self.output = false;
        self.last = Some(at);
    }
}

/// A backend that drops what would not change the screen. ratatui sends a colour reset for an empty
/// diff and a cursor command for every frame.
pub(super) struct Quiet<B> {
    inner: B,
    /// what the terminal was last told; None: unknown
    shown: Option<bool>,
    at: Option<Position>,
}

impl<B: Backend> Quiet<B> {
    pub(super) fn new(inner: B) -> Self {
        Quiet { inner, shown: None, at: None }
    }
}

impl<B: Backend> Backend for Quiet<B> {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        // writing cells moves the cursor
        self.at = None;
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.at = None;
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        if self.shown == Some(false) {
            return Ok(());
        }
        self.shown = Some(false);
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        if self.shown == Some(true) {
            return Ok(());
        }
        self.shown = Some(true);
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let p = position.into();
        if self.at == Some(p) {
            return Ok(());
        }
        self.at = Some(p);
        self.inner.set_cursor_position(p)
    }

    fn clear(&mut self) -> io::Result<()> {
        (self.shown, self.at) = (None, None);
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        (self.shown, self.at) = (None, None);
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
