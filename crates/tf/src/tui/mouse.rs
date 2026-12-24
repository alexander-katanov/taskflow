use super::*;

impl App {
    /// Click a project to switch to it (the main session, if shown, follows), click a task to open
    /// its card, click a BACKLOG / CLOSED header to fold it. The wheel scrolls the list or the card.
    pub(super) fn on_mouse(&mut self, m: MouseEvent) {
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.pending_g = false;
        }
        self.on_mouse_inner(m);
        self.load_view();
    }

    fn on_mouse_inner(&mut self, m: MouseEvent) {
        // the top overlay takes the mouse; with none open it goes to the view
        match self.top_kind() {
            Some(OverlayKind::Form) => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    self.form_click(m.column, m.row);
                }
                return;
            }
            Some(OverlayKind::Settings | OverlayKind::General) => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    self.settings_click(m.column, m.row);
                }
                return;
            }
            Some(OverlayKind::DispSearch) | None => {}
            Some(_) => return,
        }
        let ba = self.banner_area;
        if m.kind == MouseEventKind::Down(MouseButton::Left) && ba.height > 0 && m.row == ba.y && m.column >= ba.x && m.column < ba.right()
        {
            self.ask_restart_tf();
            return;
        }
        let ua = self.update_area;
        if m.kind == MouseEventKind::Down(MouseButton::Left) && ua.height > 0 && m.row == ua.y && m.column >= ua.x && m.column < ua.right()
        {
            self.push_overlay(Overlay::UpdateInfo);
            return;
        }
        if self.border_mouse(&m) {
            return;
        }
        let sp = self.spaces_area;
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.clear_sess_sel();
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left)
            && m.row == sp.y
            && m.column + 18 >= sp.x + sp.width
            && m.column < sp.x + sp.width
        {
            self.toggle_dispatcher();
            return;
        }
        // [+] in the spaces title: " spaces " is 8 cells after the corner, then the 3-cell button
        if m.kind == MouseEventKind::Down(MouseButton::Left) && m.row == sp.y && m.column >= sp.x + 9 && m.column < sp.x + 12 {
            self.open_project_picker();
            return;
        }
        let inside = |r: Rect| m.column > r.x && m.column + 1 < r.x + r.width && m.row > r.y && m.row + 1 < r.y + r.height;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if inside(self.spaces_area) => {
                let rows = self.space_rows();
                let Some(at) = space_at((m.row - self.spaces_area.y - 1) as usize, self.spaces_off, rows.len()) else { return };
                let i = match rows[at] {
                    SpaceRow::Header { group, .. } | SpaceRow::More { group, .. } => return self.toggle_group(group),
                    SpaceRow::Project(i) => i,
                };
                let w = self.spaces_area.width.saturating_sub(2) as usize;
                let col = (m.column - self.spaces_area.x - 1) as usize;
                // an archived row has no ✕
                if !is_archived(&self.spaces[i].project) && w.checked_sub(col + 1).is_some_and(|from_end| from_end < 3) {
                    self.ask_remove_project(i);
                    return;
                }
                self.switch_project(i);
                if self.view == View::Session {
                    self.open_session();
                }
            }
            MouseEventKind::Down(MouseButton::Left) if inside(self.tasks_area) => {
                let i = self.list.offset() + (m.row - self.tasks_area.y - 1) as usize;
                let row = self.rows.get(i).cloned();
                let w = self.tasks_area.width.saturating_sub(2) as usize;
                let col = (m.column - self.tasks_area.x - 1) as usize;
                let btn = row.as_ref().and_then(|r| session_button(r, w, col));
                match row {
                    Some(Row::Header(_)) if btn == Some(SessBtn::Add) => {
                        self.open_input(InputKind::NewSession, "New session — name (empty = auto)".into());
                    }
                    Some(Row::Header(_)) if btn == Some(SessBtn::AddTerm) => self.ask_new_terminal(),
                    Some(Row::Terminal(t)) => {
                        let name = session::term_key(&t);
                        self.sel_sess = Some(name.clone());
                        self.list.select(Some(i));
                        match btn {
                            Some(SessBtn::Restart) => self.restart_selected_session(),
                            Some(SessBtn::Rename) => self.rename_selected_session(),
                            Some(_) => self.close_selected_session(),
                            None => self.open_session_named(&name),
                        }
                    }
                    Some(Row::Dispatcher) => {
                        self.sel_sess = Some(DISP_KEY.to_string());
                        self.list.select(Some(i));
                        if btn == Some(SessBtn::Dispatcher) && dispatch_events::action(self.disp_dot()).is_some() {
                            self.dispatcher_action();
                        } else {
                            self.show_dispatcher();
                        }
                    }
                    Some(Row::Session(name)) if btn.is_some() => {
                        // the buttons act through the key paths: the prompt, and y / esc for a running session
                        self.sel_sess = Some(name);
                        self.list.select(Some(i));
                        if btn == Some(SessBtn::Copy) {
                            self.copy_session_command();
                        } else if btn == Some(SessBtn::Restart) {
                            self.restart_selected_session();
                        } else if btn == Some(SessBtn::Rename) {
                            self.rename_selected_session();
                        } else {
                            self.close_selected_session();
                        }
                    }
                    Some(Row::Session(name)) => {
                        self.sel_sess = Some(name.clone());
                        self.list.select(Some(i));
                        self.open_session_named(&name);
                    }
                    Some(Row::Task(id)) => {
                        let same = self.sel.as_ref() == Some(&id) && self.sel_sess.is_none();
                        self.sel_sess = None;
                        if !same {
                            self.sel = Some(id);
                            self.scroll = 0;
                            self.follow = true;
                            self.list.select(Some(i));
                        }
                        if self.view == View::Session {
                            // the right pane holds one thing: the card replaces the session, which keeps
                            // running in tf server (ctrl+] or a click on its row brings it back)
                            self.hide_session();
                        }
                        self.view = View::Card;
                        self.mark_seen();
                    }
                    Some(Row::Toggle(k, _)) => {
                        if k == "b" {
                            self.show_backlog = !self.show_backlog;
                        } else {
                            self.show_closed = !self.show_closed;
                        }
                        self.build_rows();
                    }
                    _ => {}
                }
            }
            MouseEventKind::Down(MouseButton::Left) if self.sess_selects(&m) => {
                let a = self.sess_area;
                let p = (m.column - a.x, m.row - a.y);
                self.sess_sel = Some((p, p, self.screen.screen().scrollback()));
                self.sess_sel_text.clear();
            }
            MouseEventKind::Drag(MouseButton::Left) if self.sess_sel.is_some() => {
                let a = self.sess_area;
                let (x, y) = (m.column.clamp(a.x, a.right().saturating_sub(1)) - a.x, m.row.clamp(a.y, a.bottom().saturating_sub(1)) - a.y);
                if let Some(s) = self.sess_sel.as_mut() {
                    s.1 = (x, y);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.sess_sel.is_some() => {
                let (a, b, back) = self.sess_sel.unwrap();
                if a == b || back != self.screen.screen().scrollback() {
                    // no selection; a plain click goes to claude
                    self.clear_sess_sel();
                    if a == b {
                        self.session_click(a);
                    }
                } else {
                    self.sess_sel_text = screen_text(self.screen.screen(), a, b);
                    copy_to_clipboard(&self.sess_sel_text);
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if self.view == View::Card && self.author_rect.is_some_and(|a| m.column >= a.x && m.column < a.right() && m.row == a.y) =>
            {
                self.open_author();
            }
            MouseEventKind::Down(MouseButton::Left) if self.in_card(m.column, m.row) => {
                self.card_sel = Some(((m.column, m.row), (m.column, m.row)));
                self.card_sel_ctx = (self.view, self.sel.clone(), self.scroll, self.card_area);
                self.card_sel_text.clear();
            }
            MouseEventKind::Drag(MouseButton::Left) if self.card_sel.is_some() => {
                let a = self.card_area;
                let (x, y) = (m.column.clamp(a.x, a.right().saturating_sub(1)), m.row.clamp(a.y, a.bottom().saturating_sub(1)));
                if let Some(s) = self.card_sel.as_mut() {
                    s.1 = (x, y);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.card_sel.is_some() => {
                let (a, b) = self.card_sel.unwrap();
                if a == b {
                    // a plain click: no selection
                    self.card_sel = None;
                } else {
                    self.copy_pending = true;
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let d = if m.kind == MouseEventKind::ScrollDown { 1 } else { -1 };
                if inside(self.spaces_area) {
                    let h = self.spaces_area.height.saturating_sub(2) as usize;
                    let max = self.space_rows().len().saturating_sub(h);
                    self.spaces_off = (self.spaces_off as isize + d as isize).clamp(0, max as isize) as usize;
                } else if inside(self.tasks_area) {
                    self.move_sel(d);
                } else if self.view == View::Session && inside(self.sess_area) {
                    self.session_wheel(&m);
                } else if inside(self.right) && self.view != View::Session {
                    self.scroll_by(3 * d);
                }
            }
            _ => {}
        }
    }

    pub(super) fn clear_sess_sel(&mut self) {
        self.sess_sel = None;
        self.sess_sel_text.clear();
    }

    /// Does a left press at this event start a selection in the session pane? Always, also when
    /// claude asked for mouse reporting: a drag selects and is never forwarded, a click without a
    /// drag goes to claude on release (`session_click`).
    pub(super) fn sess_selects(&self, m: &MouseEvent) -> bool {
        let a = self.sess_area;
        let inside = m.column >= a.x && m.column < a.right() && m.row >= a.y && m.row < a.bottom();
        self.view == View::Session && inside
    }

    /// Is the cell inside the text area of the card, the task log or the dispatcher log?
    pub(super) fn in_card(&self, x: u16, y: u16) -> bool {
        let shown = matches!(self.view, View::Card | View::Log | View::Dispatcher);
        let a = self.card_area;
        shown && x >= a.x && x < a.right() && y >= a.y && y < a.bottom()
    }

    /// Highlights the selected cells of the card just drawn, remembers their text and, after a
    /// release, copies it. Cells are read back from the frame, so wrapped rows and scroll just work.
    pub(super) fn apply_card_selection(&mut self, f: &mut Frame) {
        let Some(((ax, ay), (bx, by))) = self.card_sel else { return };
        if self.card_sel_ctx != (self.view, self.sel.clone(), self.scroll, self.card_area) {
            self.card_sel = None;
            self.copy_pending = false;
            return;
        }
        let ((sx, sy), (ex, ey)) = if (ay, ax) <= (by, bx) { ((ax, ay), (bx, by)) } else { ((bx, by), (ax, ay)) };
        let a = self.card_area;
        let buf = f.buffer_mut();
        let mut rows: Vec<String> = vec![];
        let wrapped = matches!(self.view, View::Log | View::Dispatcher);
        for y in sy..=ey {
            let x0 = if y == sy { sx } else { a.x };
            let x1 = if y == ey { ex } else { a.right().saturating_sub(1) };
            // a row that continues a wrapped line: leave out the indent added for the wrap
            let cont = if wrapped { self.wrap_cont.get((self.scroll + (y - a.y)) as usize).copied().flatten() } else { None };
            let skip = cont.map_or(0, |(n, _)| a.x + n);
            let mut row = String::new();
            for x in x0..=x1 {
                let cell = &mut buf[(x, y)];
                if x >= skip {
                    row.push_str(cell.symbol());
                }
                cell.modifier.insert(ratatui::style::Modifier::REVERSED);
            }
            let row = row.trim_end().to_string();
            match (cont, rows.last_mut()) {
                (Some((_, join)), Some(prev)) => {
                    prev.push_str(join);
                    prev.push_str(&row);
                }
                _ => rows.push(row),
            }
        }
        self.card_sel_text = rows.join("\n");
        if self.copy_pending {
            self.copy_pending = false;
            (self.clip)(&self.card_sel_text);
            let n = rows.len();
            self.flash(format!("copied {n} line{}", if n == 1 { "" } else { "s" }), false);
        }
    }

    /// Moves the session view back in history by `d` lines (negative: towards the live bottom).
    pub(super) fn scroll_session(&mut self, d: i32) {
        scroll_history(&mut self.screen, d);
    }

    /// The wheel over the session: claude gets it when it asked for the mouse, otherwise it
    /// scrolls our history.
    pub(super) fn session_wheel(&mut self, m: &MouseEvent) {
        self.clear_sess_sel();
        let up = m.kind == MouseEventKind::ScrollUp;
        let scr = self.screen.screen();
        let mode = scr.mouse_protocol_mode();
        if mode == vt100::MouseProtocolMode::None {
            self.scroll_session(if up { 3 } else { -3 });
            return;
        }
        let a = self.sess_area;
        let b = wheel_bytes(up, m.column.saturating_sub(a.x) + 1, m.row.saturating_sub(a.y) + 1, scr.mouse_protocol_encoding());
        if let Some(a) = self.sess.as_mut() {
            a.input(&b);
        }
    }

    /// A left click (no drag) on the 0-based cell `(x, y)` of the session: sent to claude when it
    /// asked for the mouse. Not while scrolled back: the cell shown is not the one on its screen.
    fn session_click(&mut self, (x, y): (u16, u16)) {
        let scr = self.screen.screen();
        if scr.scrollback() != 0 {
            return;
        }
        let b = click_bytes(x + 1, y + 1, scr.mouse_protocol_mode(), scr.mouse_protocol_encoding());
        if let (false, Some(s)) = (b.is_empty(), self.sess.as_mut()) {
            s.input(&b);
        }
    }

    pub(super) fn on_paste(&mut self, text: &str) {
        let top = self.top_kind();
        if self.view == View::Session && matches!(top, None | Some(OverlayKind::DispSearch)) {
            self.screen.set_scrollback(0);
            let bracketed = self.screen.screen().bracketed_paste();
            if let Some(a) = self.sess.as_mut() {
                let mut b = Vec::new();
                if bracketed {
                    b.extend_from_slice(b"\x1b[200~");
                }
                b.extend_from_slice(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
                if bracketed {
                    b.extend_from_slice(b"\x1b[201~");
                }
                a.input(&b);
            }
        } else if let (Some(OverlayKind::Form), Some(f)) = (top, self.form_mut()) {
            match f.text.as_mut() {
                Some((_, i)) => i.insert(&text.replace('\n', " ")),
                None if f.tab == 1 => f.desc.insert(text),
                None => {}
            }
        } else if let (Some(OverlayKind::Input), Some(inp)) = (top, self.input_mut()) {
            inp.insert(text);
        }
    }
}
