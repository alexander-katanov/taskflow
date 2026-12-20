//! Sizes of the left column and the spaces pane, changed by dragging the borders with the mouse.
use super::*;

/// A border that can be dragged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Border {
    /// between the left column and the right pane
    Vertical,
    /// between the spaces pane and the tasks pane
    Horizontal,
}

/// Sizes set by the user; None means automatic.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct PaneSizes {
    pub left_w: Option<u16>,
    pub sp_h: Option<u16>,
}

pub(super) const MIN_LEFT: u16 = 20;
pub(super) const MIN_RIGHT: u16 = 20;
pub(super) const MIN_PANE_H: u16 = 3;

impl PaneSizes {
    pub fn parse(s: &str) -> PaneSizes {
        let mut z = PaneSizes::default();
        for l in s.lines() {
            let Some((k, v)) = l.split_once('=') else { continue };
            let v = v.trim().parse::<u16>().ok();
            match k.trim() {
                "left" => z.left_w = v,
                "spaces" => z.sp_h = v,
                _ => {}
            }
        }
        z
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        if let Some(w) = self.left_w {
            s += &format!("left={w}\n");
        }
        if let Some(h) = self.sp_h {
            s += &format!("spaces={h}\n");
        }
        s
    }

    pub fn load(path: &std::path::Path) -> PaneSizes {
        fs::read_to_string(path).map(|s| PaneSizes::parse(&s)).unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) {
        if *self == PaneSizes::default() {
            let _ = fs::remove_file(path);
        } else {
            let _ = fs::write(path, self.render());
        }
    }

    /// The left column width for a main area `width` wide.
    pub fn left_width(&self, width: u16) -> u16 {
        match self.left_w {
            None => 38.min(width / 2),
            Some(w) => {
                let max = width.saturating_sub(MIN_RIGHT);
                if max < MIN_LEFT {
                    (width / 2).min(38)
                } else {
                    w.clamp(MIN_LEFT, max)
                }
            }
        }
    }

    /// The spaces pane height for a left column `height` tall with `n` projects.
    pub fn spaces_height(&self, height: u16, n: usize) -> u16 {
        let max = height.saturating_sub(MIN_PANE_H).max(MIN_PANE_H);
        match self.sp_h {
            None => (n as u16 + 2).clamp(3, 12.max(height / 3)).min(max),
            Some(h) => h.clamp(MIN_PANE_H, max),
        }
    }
}

impl App {
    /// Which border is under this cell, if any.
    pub(super) fn border_at(&self, x: u16, y: u16) -> Option<Border> {
        let (l, r) = (self.spaces_area, self.right);
        if l.width == 0 || r.width == 0 {
            return None;
        }
        let top = self.main_area.y;
        if y >= top && y < self.main_area.bottom() && (x + 1 == l.right() || x == r.x) {
            return Some(Border::Vertical);
        }
        let (sp, ta) = (self.spaces_area, self.tasks_area);
        if x >= sp.x && x < sp.right() && (y + 1 == sp.bottom() || y == ta.y) {
            return Some(Border::Horizontal);
        }
        None
    }

    /// Mouse handling for the borders; true when the event was theirs.
    pub(super) fn border_mouse(&mut self, m: &MouseEvent) -> bool {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(b) = self.border_at(m.column, m.row) else { return false };
                let now = Instant::now();
                if self.last_border_click.is_some_and(|(lb, t)| lb == b && now.duration_since(t) < Duration::from_millis(500)) {
                    match b {
                        Border::Vertical => self.sizes.left_w = None,
                        Border::Horizontal => self.sizes.sp_h = None,
                    }
                    self.last_border_click = None;
                    self.drag_border = None;
                    self.save_sizes();
                } else {
                    self.last_border_click = Some((b, now));
                    self.drag_border = Some(b);
                }
                self.clear_sess_sel();
                self.card_sel = None;
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag_border.is_some() => {
                match self.drag_border {
                    Some(Border::Vertical) => self.sizes.left_w = Some((m.column + 1).saturating_sub(self.main_area.x)),
                    Some(Border::Horizontal) => self.sizes.sp_h = Some((m.row + 1).saturating_sub(self.spaces_area.y)),
                    None => {}
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) if self.drag_border.is_some() => {
                self.drag_border = None;
                self.save_sizes();
                true
            }
            _ => false,
        }
    }

    pub(super) fn save_sizes(&self) {
        if let Some(p) = &self.layout_path {
            self.sizes.save(p);
        }
    }

    /// Highlights the border being dragged (called after the panes are drawn).
    pub(super) fn paint_drag_border(&self, f: &mut Frame) {
        let Some(b) = self.drag_border else { return };
        let (sp, ta, r) = (self.spaces_area, self.tasks_area, self.right);
        let st = Style::new().fg(Color::Yellow);
        let buf = f.buffer_mut();
        let mut paint = |x: u16, y: u16| {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.set_style(st);
            }
        };
        match b {
            Border::Vertical => {
                for y in self.main_area.y..self.main_area.bottom() {
                    paint(sp.right().saturating_sub(1), y);
                    paint(r.x, y);
                }
            }
            Border::Horizontal => {
                for x in sp.x..sp.right() {
                    paint(x, sp.bottom().saturating_sub(1));
                    paint(x, ta.y);
                }
            }
        }
    }
}
