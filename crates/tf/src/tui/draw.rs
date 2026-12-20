// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

use super::*;

impl App {
    pub(super) fn draw_session(&mut self, f: &mut Frame, area: Rect) {
        let (name, project) = self.sess.as_ref().map(|a| (a.name.clone(), a.project.clone())).unwrap_or_default();
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(Line::from(vec![Span::styled(format!(" {name} · {project} "), Style::new().bold())]))
            .title_top(Line::from(" ctrl+] hide ").right_aligned().dim());
        let inner = block.inner(area);
        f.render_widget(block, area);
        let (rows, cols) = self.screen.screen().size();
        if (rows, cols) != (inner.height, inner.width) && inner.width > 0 && inner.height > 0 {
            self.screen.set_size(inner.height, inner.width);
            if let Some(a) = self.sess.as_mut() {
                a.resize(inner.width, inner.height);
            }
        }
        self.sess_area = inner;
        let screen = self.screen.screen();
        render_screen(screen, inner, f.buffer_mut());
        if let Some((a, b, back)) = self.sess_sel {
            if back == screen.scrollback() {
                let ((sx, sy), (ex, ey)) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
                for y in sy..=ey.min(inner.height.saturating_sub(1)) {
                    let x0 = if y == sy { sx } else { 0 };
                    let x1 = if y == ey { ex } else { inner.width.saturating_sub(1) };
                    for x in x0..=x1.min(inner.width.saturating_sub(1)) {
                        f.buffer_mut()[(inner.x + x, inner.y + y)].modifier.insert(ratatui::style::Modifier::REVERSED);
                    }
                }
            }
        }
        let back = screen.scrollback();
        if back > 0 && inner.height > 0 {
            let msg = format!(" scrolled {back} lines · PageUp/PageDown · End or type to return ");
            let w = (msg.chars().count() as u16).min(inner.width);
            let r = Rect::new(inner.right() - w, inner.bottom() - 1, w, 1);
            f.render_widget(Paragraph::new(msg).style(Style::new().add_modifier(ratatui::style::Modifier::REVERSED)), r);
        } else if !screen.hide_cursor() {
            let (r, c) = screen.cursor_position();
            if r < inner.height && c < inner.width {
                f.set_cursor_position((inner.x + c, inner.y + r));
            }
        }
    }

    // ---------- drawing ----------

    pub(super) fn draw(&mut self, f: &mut Frame) {
        let [mut main, foot] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
        self.banner_area = Rect::default();
        if let Some(t) =
            crate::restart::banner_text(&self.outdated, &self.skipped_busy, self.tui_old.as_deref()).filter(|_| main.height > 4)
        {
            let [b, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(main);
            f.render_widget(
                Paragraph::new(Line::styled(format!(" {t}"), Style::new().fg(Color::Black).bg(Color::Yellow)))
                    .style(Style::new().bg(Color::Yellow)),
                b,
            );
            self.banner_area = b;
            main = rest;
        }
        self.update_area = Rect::default();
        if let Some(r) = self.update.clone().filter(|_| main.height > 4) {
            let t = crate::update::banner_text(&r, crate::update::current());
            let [b, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(main);
            f.render_widget(
                Paragraph::new(Line::styled(format!(" {t}"), Style::new().fg(Color::Black).bg(Color::Cyan)))
                    .style(Style::new().bg(Color::Cyan)),
                b,
            );
            self.update_area = b;
            main = rest;
        }
        self.main_area = main;
        let left_w = self.sizes.left_width(main.width);
        let [left, right] = Layout::horizontal([Constraint::Length(left_w), Constraint::Min(10)]).areas(main);
        let sp_h = self.sizes.spaces_height(left.height, self.spaces.len());
        let [sp, tasks] = Layout::vertical([Constraint::Length(sp_h), Constraint::Min(3)]).areas(left);

        self.spaces_area = sp;
        self.tasks_area = tasks;
        self.draw_spaces(f, sp);
        self.draw_tasks(f, tasks);
        match self.view {
            View::Card => self.draw_card(f, right),
            View::Log => self.draw_log(f, right),
            View::Empty => f.render_widget(Block::bordered().border_type(BorderType::Rounded), right),
            View::Session => self.draw_session(f, right),
            View::Dispatcher => self.draw_dispatcher(f, right),
        }
        self.right = right;
        self.paint_drag_border(f);
        self.draw_footer(f, foot);
        for i in 0..self.overlays.len() {
            match self.overlays[i].kind() {
                OverlayKind::Help => self.draw_help(f, f.area()),
                OverlayKind::UpdateInfo => self.draw_update_info(f, f.area()),
                OverlayKind::Input => self.draw_input(f, main),
                OverlayKind::Settings => self.draw_settings(f, main),
                OverlayKind::Tools => self.draw_tools(f, main),
                OverlayKind::Form => self.draw_form(f, main),
                OverlayKind::DispPick => self.draw_disp_pick(f, main),
                // drawn inside the dispatcher pane
                OverlayKind::DispSearch => {}
                OverlayKind::Picker => {
                    if let Some(p) = self.picker_mut() {
                        p.draw(f, main);
                    }
                }
            }
        }
        scrub(f.buffer_mut());
    }

    /// The `U` page: what is new and how to install it.
    pub(super) fn draw_update_info(&self, f: &mut Frame, area: Rect) {
        f.render_widget(Clear, area);
        let lines: Vec<Line> = match &self.io.update_lines {
            Some(l) => l.iter().cloned().map(Line::from).collect(),
            None => vec![Line::from("no newer release is known")],
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" update ")
            .title_bottom(Line::from(" x: don't show this version again · esc / U / q close ").dim());
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    /// The full-screen `?` page: every key by context, from the keymap table.
    pub(super) fn draw_help(&self, f: &mut Frame, area: Rect) {
        let top = self.help().unwrap_or(0);
        f.render_widget(Clear, area);
        let lines: Vec<Line> = keymap::help_lines()
            .into_iter()
            .map(|(head, t)| if head { Line::styled(t, Style::new().fg(Color::Yellow).bold()) } else { Line::from(t) })
            .collect();
        let h = area.height.saturating_sub(2);
        let max = (lines.len() as u16).saturating_sub(h);
        self.help_max.set(max);
        let top = top.min(max);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" keys ")
            .title_bottom(Line::from(" ↑↓ / j k / PgUp PgDn scroll · esc / ? / q close ").dim());
        f.render_widget(Paragraph::new(lines).block(block).scroll((top, 0)), area);
    }

    pub(super) fn draw_spaces(&mut self, f: &mut Frame, area: Rect) {
        let d = if self.daemon_on {
            Span::styled(" dispatcher on ", Style::new().fg(Color::Green))
        } else {
            Span::styled(" dispatcher off ", Style::new().fg(Color::Red))
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(Line::from(vec![Span::raw(" spaces "), Span::styled(ADD_BTN, Style::new().fg(Color::Green).bold()), Span::raw(" ")]))
            .title_top(Line::from(d).right_aligned());
        let w = area.width.saturating_sub(2) as usize;
        let lines: Vec<Line> = if self.spaces.is_empty() {
            vec![Line::from("no projects: press i or click [+]").dim()]
        } else {
            self.spaces
                .iter()
                .enumerate()
                .map(|(i, s)| space_line(s, i == self.cur, self.live.iter().any(|l| l.project == s.project.name), w))
                .collect()
        };
        let h = area.height.saturating_sub(2) as usize;
        let off = spaces_window(self.cur, self.spaces_off, lines.len(), h);
        self.spaces_off = off;
        let (above, below) = (off, lines.len().saturating_sub(off + h));
        let mut block = block;
        if above > 0 {
            block = block.title_bottom(Line::styled(format!(" ↑ {above} more "), Style::new().fg(Color::DarkGray)));
        }
        if below > 0 {
            block = block.title_bottom(Line::styled(format!(" ↓ {below} more "), Style::new().fg(Color::DarkGray)).right_aligned());
        }
        let lines: Vec<Line> = lines.into_iter().skip(off).take(h).collect();
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    pub(super) fn draw_tasks(&mut self, f: &mut Frame, area: Rect) {
        let title = self
            .tracker
            .as_ref()
            .map(|t| match self.io.usage.as_ref().filter(|u| u.0 == t.project.name && !u.1.is_empty()) {
                None => format!(" {} ", t.project.name),
                Some((_, l)) => format!(" {} · ≈ {l} ", t.project.name),
            })
            .unwrap_or_else(|| " tasks ".into());
        let block = Block::bordered().border_type(BorderType::Rounded).title(title);
        let Some(t) = &self.tracker else {
            f.render_widget(block, area);
            return;
        };
        let w = area.width.saturating_sub(2) as usize;
        let items: Vec<ListItem> = self
            .rows
            .iter()
            .map(|r| match r {
                Row::Header(h) if h == SESSIONS_HEADER => ListItem::new(sessions_header_line(w)),
                Row::Header(h) if h == TERMINALS_HEADER => ListItem::new(terminals_header_line(w)),
                Row::Terminal(n) => ListItem::new(terminal_line(n, w, self.is_live(&t.project.name, &session::term_key(n)))),
                Row::Header(h) => ListItem::new(Line::from(h.clone()).fg(Color::DarkGray).bold()),
                Row::Toggle(key, h) => ListItem::new(Line::from(vec![
                    Span::styled(h.clone(), Style::new().fg(Color::DarkGray).bold()),
                    Span::styled(format!("  {key}"), Style::new().fg(Color::DarkGray)),
                ])),
                Row::Dispatcher => ListItem::new(dispatcher_line(w, self.disp_dot())),
                Row::Session(n) => ListItem::new(session_line_on(
                    n,
                    w,
                    self.has_unseen(&t.project.name, n),
                    self.is_live(&t.project.name, n),
                    self.io.acct_labels.get(n).map(String::as_str),
                )),
                Row::Task(id) => match t.get(id) {
                    Ok(c) => ListItem::new(task_line(t, c, self.io.task_views.get(id), !self.is_seen(t, c))),
                    Err(_) => ListItem::new(id.clone()),
                },
            })
            .collect();
        let list = List::new(items).block(block).highlight_style(Style::new().reversed()).highlight_symbol("");
        let off = list_offset(&self.rows, self.list.selected(), self.list.offset(), area.height.saturating_sub(2) as usize);
        *self.list.offset_mut() = off;
        f.render_stateful_widget(list, area, &mut self.list);
    }

    pub(super) fn is_seen(&self, t: &Tracker, c: &Card) -> bool {
        attention_key(&t.project, c).is_none_or(|k| self.seen.contains(&k))
    }

    pub(super) fn draw_card(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().border_type(BorderType::Rounded);
        let (Some(t), Some(c)) = (&self.tracker, self.card()) else {
            let hint = if self.spaces.is_empty() {
                "No projects yet. Press i to create one: a name and the folder it lives in."
            } else {
                "No tasks yet. Press n to create one."
            };
            f.render_widget(Paragraph::new(hint).dim().block(block), area);
            return;
        };
        let title = Line::from(vec![Span::styled(format!(" {} ", c.id()), Style::new().bold()), Span::raw(format!("{} ", c.title()))]);
        let block = block.title(title);
        let inner = block.inner(area);
        let io = self.io.card.as_ref().filter(|(i, _)| *i == c.id()).map(|(_, x)| x.clone()).unwrap_or_default();
        let lines = card_lines(t, c, inner.width as usize, &io);
        let has_author = c.front.get("created_by").is_some_and(|v| !v.trim().is_empty());
        let lines_first_width = lines.first().map(|l| l.width()).unwrap_or(0);
        f.render_widget(block, area);
        // what the task waits for from you stays on top, whatever the scroll
        let pending = match self.input().map(|i| (&i.kind, &i.prompt)) {
            Some((InputKind::Confirm(id, Action::Accept | Action::AcceptDone), q)) if *id == c.id() => {
                let loud = Style::new().fg(Color::Black).bg(Color::Yellow).bold();
                Some((Color::Yellow, vec![Line::styled(format!(" ? {q} "), loud)]))
            }
            _ => None,
        };
        let body = match pending.or_else(|| attention_banner(c)) {
            Some((color, text)) => {
                let w = inner.width.max(1) as usize;
                let h = text.iter().map(|l| l.width().max(1).div_ceil(w)).sum::<usize>() as u16 + 1;
                let [top, rest] = Layout::vertical([Constraint::Length(h.min(inner.height / 2)), Constraint::Min(1)]).areas(inner);
                let mut text = text;
                text.push(Line::styled("─".repeat(w), Style::new().fg(color)));
                f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), top);
                rest
            }
            None => inner,
        };
        let p = card_paragraph(lines);
        self.pane_lines = card_rows(&p, body.width);
        self.pane_height = body.height;
        f.render_widget(p.scroll((self.scroll, 0)), body);
        self.card_area = inner;
        // the author line is the card's first line; a link only while it is in view
        self.author_rect = (self.scroll == 0 && has_author && body.height > 0).then(|| {
            let w = (lines_first_width as u16).min(body.width);
            Rect { x: body.x, y: body.y, width: w, height: 1 }
        });
        self.apply_card_selection(f);
    }

    pub(super) fn draw_log(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().border_type(BorderType::Rounded);
        if self.tracker.is_none() {
            return;
        }
        let Some(id) = self.sel.clone() else {
            f.render_widget(block, area);
            return;
        };
        let (runs, live) = self.io.log;
        let title = match runs {
            None => format!(" {id} log: no runs yet "),
            Some(n) => format!(" {id} log · run {n}{} ", if live { " · ▶ live" } else { "" }),
        };
        let empty = vec![];
        let lines = self.log_cache.as_ref().map(|c| &c.2).unwrap_or(&empty);
        let h = area.height.saturating_sub(2);
        let w = lines.iter().map(|(_, a, _)| a.chars().count()).max().unwrap_or(4);
        let width = area.width.saturating_sub(2) as usize;
        let styled: Vec<Line> = lines.iter().flat_map(|(ts, a, l)| log_lines(ts, a, l, w, width)).collect();
        self.wrap_cont = lines
            .iter()
            .flat_map(|(ts, a, l)| {
                let indent = (ts.chars().count() + 1 + w + 1) as u16;
                let n = log_lines(ts, a, l, w, width).len();
                (0..n).map(move |i| (i > 0).then_some((indent, " ")))
            })
            .collect();
        self.pane_lines = styled.len();
        self.pane_height = h;
        // a selection pins the scroll: new lines must not move it
        if self.follow && self.card_sel.is_none() {
            self.scroll = max_scroll(styled.len(), h, true) as u16;
        }
        self.card_area = block.inner(area);
        let p = Paragraph::new(styled).block(block.title(title)).scroll((self.scroll, 0));
        f.render_widget(p, area);
        self.apply_card_selection(f);
    }

    pub(super) fn draw_footer(&self, f: &mut Frame, area: Rect) {
        if self.view == View::Session {
            let spans = vec![
                Span::styled(" ctrl+] ", Style::new().fg(Color::Black).bg(Color::Yellow)),
                Span::raw(" back to the board · all other keys go to claude · click a session or [+] ✎ ✕ in the list · click a task: its card replaces the session · drag selects and copies"),
            ];
            f.render_widget(Paragraph::new(Line::from(spans)), area);
            return;
        }
        if let Some((m, err, at)) = &self.msg {
            if at.elapsed() < Duration::from_secs(6) {
                let st = if *err { Style::new().fg(Color::Red) } else { Style::new().fg(Color::Green) };
                f.render_widget(Paragraph::new(Line::styled(format!(" {m}"), st)), area);
                return;
            }
        }
        let st = if self.sel_sess.is_some() { String::new() } else { self.card().map(|c| c.status()).unwrap_or_default() };
        let state = keymap::BarState {
            no_project: self.spaces.is_empty(),
            session: self.sel_sess.as_ref().map(|s| s == session::MAIN || s == DISP_KEY),
            status: &st,
            log: self.view == View::Log || self.view == View::Dispatcher,
            delivery_failed: self.delivery_failed(),
        };
        let keys = keymap::bar(&state, area.width as usize);
        let mut spans = vec![];
        for (k, d) in keys {
            spans.push(Span::styled(format!(" {k} "), Style::new().fg(Color::Black).bg(Color::Gray)));
            spans.push(Span::raw(format!(" {d}  ")));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    pub(super) fn draw_pick(&self, f: &mut Frame, area: Rect, inp: &Input, st: &PickState) {
        let w = area.width.saturating_sub(8).min(100);
        let cap = area.height.saturating_sub(2) as usize;
        let h = (st.convs.len() + 4).clamp(5, cap.max(5)) as u16;
        let r = popup_rect(area, w, h, area.y + area.height / 3);
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(format!(" {} ", one_line(&inp.prompt, (w as usize).saturating_sub(4))))
            .title_bottom(Line::from(" up/down pick · enter ok · esc skip ").dim());
        let inner = r.height.saturating_sub(2) as usize;
        let mut lines = vec![Line::from(format!("id: {}", inp.buf))];
        let none = if st.new_name.is_some() { "(new conversation)" } else { "(none)" };
        let mut items: Vec<(bool, String)> = vec![(st.sel.is_none(), none.to_string())];
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for (i, c) in st.convs.iter().enumerate() {
            items.push((st.sel == Some(i), format!("{}  {}", age(now.saturating_sub(c.mtime)), one_line(&c.title, 70))));
        }
        let cur = items.iter().position(|x| x.0).unwrap_or(0);
        let room = inner.saturating_sub(1).max(1);
        let top = (cur + 1).saturating_sub(room);
        for (on, t) in items.into_iter().skip(top).take(room) {
            lines.push(if on { Line::styled(format!("> {t}"), Style::new().fg(Color::Cyan)) } else { Line::from(format!("  {t}")) });
        }
        f.render_widget(Paragraph::new(lines).block(block), r);
        let cx = r.x + 1 + 4 + inp.cur as u16;
        if cx < r.right().saturating_sub(1) {
            f.set_cursor_position((cx, r.y + 1));
        }
    }

    pub(super) fn draw_input(&self, f: &mut Frame, area: Rect) {
        let Some(inp) = self.input() else { return };
        let w = area.width.saturating_sub(8).min(100);
        let confirm = matches!(inp.kind, InputKind::Confirm(..));
        if let InputKind::Pick(st) = &inp.kind {
            return self.draw_pick(f, area, inp, st);
        }
        if let InputKind::Account(p) = &inp.kind {
            let h = (p.labels.len() as u16 + 2).min(area.height);
            let r = popup_rect(area, w, h, area.y + area.height / 3);
            f.render_widget(Clear, r);
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(Color::Yellow))
                .title(format!(" {} ", one_line(&inp.prompt, (w as usize).saturating_sub(4))))
                .title_bottom(Line::from(" up/down pick · enter ok · esc cancel ").dim());
            let lines: Vec<Line> =
                p.labels
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        if i == p.sel {
                            Line::styled(format!("> {t}"), Style::new().fg(Color::Cyan))
                        } else {
                            Line::from(format!("  {t}"))
                        }
                    })
                    .collect();
            f.render_widget(Paragraph::new(lines).block(block), r);
            return;
        }
        let inner_w = w.saturating_sub(2).max(1) as usize;
        let (rows, (crow, ccol)) = inp.layout(inner_w);
        let cap = area.height.saturating_sub(2);
        let h = if confirm { 3 } else { (rows.len() as u16 + 3).clamp(5.min(cap), cap) };
        let r = popup_rect(area, w, h, area.y + area.height / 3);
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(format!(" {} ", one_line(&inp.prompt, (w as usize).saturating_sub(4))));
        if confirm {
            // a question waiting for a key: loud, so it is not mistaken for a hung screen
            let loud = Style::new().fg(Color::Black).bg(Color::Yellow).bold();
            let block = block.border_style(loud).title_style(loud).style(loud);
            f.render_widget(Paragraph::new("y / enter: yes    any other key: no").style(loud).block(block), r);
            return;
        }
        let hint = Line::from(if KBD_ENHANCED.load(std::sync::atomic::Ordering::Relaxed) {
            " enter send · shift/alt+enter newline · esc cancel "
        } else {
            " enter send · alt+enter newline · esc cancel "
        })
        .dim();
        // keep the cursor row visible when the text is taller than the box
        let visible = (r.height as usize).saturating_sub(2).max(1);
        let top = (crow + 1).saturating_sub(visible);
        let lines: Vec<Line> = rows.iter().skip(top).take(visible).map(|l| Line::from(l.as_str())).collect();
        f.render_widget(Paragraph::new(lines).block(block.title_bottom(hint)), r);
        let (cx, cy) = (r.x + 1 + ccol as u16, r.y + 1 + (crow - top) as u16);
        if cx < r.right().saturating_sub(1) && cy < r.bottom().saturating_sub(1) {
            f.set_cursor_position((cx, cy));
        }
    }
}

/// A w×h box with its top at `y` where possible, always inside `area`: shrunk to fit, moved up when it would run past the bottom.
pub(super) fn popup_rect(area: Rect, w: u16, h: u16, y: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    let y = y.min(area.bottom() - h).max(area.y);
    Rect { x: area.x + (area.width - w) / 2, y, width: w, height: h }
}

/// Refuses to change a task whose lead is running right now.
pub(super) fn guard_lead(t: &Tracker, id: &str) -> Result<()> {
    if let Some(pid) = run::running_lead(t, id) {
        anyhow::bail!("{id}: a lead is running (pid {pid}); wait for it to stop");
    }
    Ok(())
}

/// "5m", "3h", "2d": how long ago, in seconds.
pub(super) fn age(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

pub(super) fn one_line(s: &str, max: usize) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    } else {
        s
    }
}

pub(super) fn status_color(s: &str) -> Color {
    match s {
        "needs_input" => Color::Yellow,
        "impediment" => Color::Red,
        "review" => Color::Cyan,
        "in_progress" | "doing" => Color::Green,
        "done" => Color::DarkGray,
        "failed" => Color::Red,
        "cancelled" => Color::DarkGray,
        "backlog" => Color::DarkGray,
        _ => Color::Reset,
    }
}

fn level_color(l: crate::phase::Level) -> Color {
    match l {
        crate::phase::Level::Warn => Color::Yellow,
        crate::phase::Level::Dim => Color::DarkGray,
        crate::phase::Level::Normal => Color::Green,
    }
}

/// One row in the task list.
pub(super) fn task_line<'a>(t: &Tracker, c: &Card, view: Option<&crate::phase::View>, unseen: bool) -> Line<'a> {
    let st = c.status();
    let delivery_failed = st == "done" && c.front.get("delivered").as_deref() == Some("failed");
    let (icon, color) = if delivery_failed { ("⚠", Color::Red) } else { (model::icon(&st), status_color(&st)) };
    let icon = view.map(|v| v.icon).unwrap_or(icon);
    let (icon, color) = match view.map(|v| v.level) {
        Some(crate::phase::Level::Warn) => (icon, Color::Yellow),
        _ => (icon, color),
    };
    let mut spans = vec![
        Span::styled(if unseen { "●" } else { " " }, Style::new().fg(Color::Yellow)),
        Span::styled(format!("{icon} "), Style::new().fg(color)),
        Span::styled(format!("{:<5} ", c.id()), Style::new().fg(Color::DarkGray)),
    ];
    match st.as_str() {
        "in_progress" => {
            let (d, n) = progress(&t.subtree(&c.id()));
            if n > 0 {
                spans.push(Span::styled(format!("{d}/{n} "), Style::new().fg(Color::Green)));
            }
            if let Some(v) = &view {
                spans.push(Span::styled(format!("{} ", v.short), Style::new().fg(level_color(v.level))));
            }
        }
        "todo" | "backlog" => {
            let b = blockers_str(t, c);
            if !b.is_empty() {
                spans.push(Span::styled(b, Style::new().fg(Color::Red)));
            } else if let Some(v) = &view {
                spans.push(Span::styled(format!("{} ", v.short), Style::new().fg(level_color(v.level))));
            }
        }
        _ => {}
    }
    let mut title = Style::new();
    if unseen {
        title = title.bold();
    }
    if matches!(st.as_str(), "done" | "failed" | "cancelled" | "backlog") && !delivery_failed {
        title = title.fg(Color::DarkGray);
    }
    spans.push(Span::styled(c.title(), title));
    Line::from(spans)
}

/// First visible project of the spaces panel: the current one always stays in view.
pub(super) fn spaces_window(cur: usize, off: usize, len: usize, height: usize) -> usize {
    if height == 0 || len <= height {
        return 0;
    }
    let mut off = off.min(len - height);
    if cur < off {
        off = cur;
    } else if cur >= off + height {
        off = cur + 1 - height;
    }
    off
}

/// The project under a click on panel row `row` (0 = first row inside the border), if any.
pub(super) fn space_at(row: usize, off: usize, len: usize) -> Option<usize> {
    Some(row + off).filter(|i| *i < len)
}

/// The first visible row of the task list. The selected row stays in view, and so do the
/// non-selectable rows (headers) right above it, so scrolling up reaches every section header.
pub(super) fn list_offset(rows: &[Row], sel: Option<usize>, offset: usize, height: usize) -> usize {
    let Some(sel) = sel.filter(|s| *s < rows.len()) else { return offset.min(rows.len().saturating_sub(height)) };
    let mut top = sel;
    while top > 0 && matches!(rows[top - 1], Row::Header(_) | Row::Toggle(..)) {
        top -= 1;
    }
    // nothing selectable above: show the very top
    if rows[..top].iter().all(|r| matches!(r, Row::Header(_) | Row::Toggle(..))) {
        top = 0;
    }
    let mut off = offset.min(top);
    if height > 0 && sel >= off + height {
        off = sel + 1 - height;
    }
    off
}

/// Last line of defense: a control character in a cell would move the real terminal's cursor
/// and corrupt cells ratatui thinks are unchanged. Show a visible placeholder instead.
pub(super) fn scrub(buf: &mut ratatui::buffer::Buffer) {
    for cell in buf.content.iter_mut() {
        if cell.symbol().chars().any(|c| c.is_control()) {
            let s: String = cell
                .symbol()
                .chars()
                .map(|c| match c {
                    '\r' => '␍',
                    '\t' | '\n' => ' ',
                    c if c.is_control() => '�',
                    c => c,
                })
                .collect();
            cell.set_symbol(&s);
        }
    }
}
