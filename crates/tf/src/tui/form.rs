// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

//! The task form: opened with E (edit) and n (new task). Two tabs: Settings (one row per field:
//! label · value · where it comes from) and Description (the multi-line editor, nothing else).
//! Nothing is saved until ctrl+s (or enter on the Description tab); esc cancels.
use super::*;

pub(super) const TAB_NAMES: [&str; 2] = [" Settings ", " Description "];
/// Settings rows.
pub(super) const ROWS: [&str; 8] = ["title", "model", "effort", "browser", "base branch", "blocked by", "risk", "repos"];
const R_TITLE: usize = 0;
const R_MODEL: usize = 1;
const R_EFFORT: usize = 2;
const R_BROWSER: usize = 3;
const R_BASE: usize = 4;
const R_REPOS: usize = 7;

pub(super) struct Form {
    /// None: a new task
    pub(super) id: Option<String>,
    /// 0 Settings, 1 Description
    pub(super) tab: usize,
    pub(super) row: usize,
    pub(super) status: String,
    pub(super) title: String,
    pub(super) model: String,
    pub(super) effort: String,
    /// "" = the project's setting, "off" or "chrome"
    pub(super) browser: String,
    pub(super) base: String,
    pub(super) orig_title: String,
    pub(super) orig_model: String,
    pub(super) orig_effort: String,
    pub(super) orig_browser: String,
    pub(super) orig_base: String,
    /// the project's repos this task works in (empty = all), as saved and as chosen
    pub(super) repos: Vec<String>,
    pub(super) orig_repos: Vec<String>,
    /// the project's repos to choose from
    pub(super) project_repos: Vec<String>,
    /// the repos picker is open: the cursor
    pub(super) pick: Option<usize>,
    /// the description as it was when the form opened (a save is refused if it changed since)
    pub(super) orig_desc: String,
    /// the card sets its own model / effort (otherwise they come from the project)
    pub(super) model_set: bool,
    pub(super) effort_set: bool,
    pub(super) blocked_by: String,
    pub(super) risk: String,
    pub(super) project_model: String,
    pub(super) project_effort: String,
    pub(super) project_browser: String,
    pub(super) desc: Input,
    /// a text field (title / base branch) is being typed into
    pub(super) text: Option<(usize, Input)>,
    /// where the form was drawn (for clicks)
    pub(super) rect: std::cell::Cell<Rect>,
}

/// One Settings row as shown.
pub(super) struct RowView {
    pub(super) label: &'static str,
    pub(super) value: String,
    pub(super) source: String,
    /// differs from the project's default
    pub(super) bold: bool,
    /// inherited, or locked
    pub(super) dim: bool,
}

impl Form {
    /// Model and effort can be changed only before the lead has started.
    pub(super) fn early(&self) -> bool {
        matches!(self.status.as_str(), "backlog" | "todo")
    }
    fn locked(&self, row: usize) -> Option<&'static str> {
        match row {
            R_MODEL | R_EFFORT if !self.early() => Some("only in Backlog / ToDo"),
            5 | 6 => Some("read-only here"),
            R_REPOS if !self.early() => Some("only in Backlog / ToDo"),
            R_REPOS if self.project_repos.len() < 2 => Some("the project has one repo"),
            _ => None,
        }
    }
    pub(super) fn rows(&self) -> Vec<RowView> {
        let mut v = vec![];
        let mut add = |label, value: String, source: String, bold: bool, dim: bool| v.push(RowView { label, value, source, bold, dim });
        add(ROWS[0], self.title.clone(), String::new(), false, false);
        let m_inh = !self.model_set && self.model == self.orig_model;
        let lock = |r| self.locked(r).map(|s| format!("({s})"));
        add(
            ROWS[1],
            self.model.clone(),
            lock(R_MODEL).unwrap_or_else(|| {
                if m_inh {
                    format!("(project: {})", self.project_model)
                } else {
                    format!("(project: {}) ← → change", self.project_model)
                }
            }),
            self.model != self.project_model && !m_inh,
            m_inh || !self.early(),
        );
        let e_inh = !self.effort_set && self.effort == self.orig_effort;
        let pe = if self.project_effort.is_empty() { "claude default" } else { self.project_effort.as_str() };
        let (ev, es) = if self.effort == "default" {
            ("project".to_string(), format!("(= {pe})"))
        } else {
            (self.effort.clone(), format!("(project: {pe})"))
        };
        add(ROWS[2], ev, lock(R_EFFORT).unwrap_or(es), self.effort != "default" && !e_inh, e_inh || !self.early());
        let (bv, bs, bb) = match self.browser.as_str() {
            "" => ("project".to_string(), format!("(= {})", self.project_browser), false),
            "chrome" => ("🌐 chrome".to_string(), format!("(project: {}) ← → off / chrome / project", self.project_browser), true),
            b => (b.to_string(), format!("(project: {}) ← → off / chrome / project", self.project_browser), b != self.project_browser),
        };
        add(ROWS[3], bv, bs, bb, self.browser.is_empty());
        if self.base.is_empty() {
            add(ROWS[4], "default branch".into(), "(repo default)  enter: type a branch".into(), false, true);
        } else {
            add(ROWS[4], self.base.clone(), "(set on the task)  enter: change".into(), true, false);
        }
        let bl = if self.blocked_by.is_empty() { "—".to_string() } else { self.blocked_by.clone() };
        add(ROWS[5], bl, lock(5).unwrap(), false, true);
        let (rv, rs) = if self.risk.is_empty() {
            ("—".to_string(), "(set by the lead)".to_string())
        } else {
            (self.risk.clone(), "(set by the lead, read-only here)".to_string())
        };
        add(ROWS[6], rv, rs, false, true);
        if let Some(why) = self.locked(R_REPOS) {
            let v = if self.repos.is_empty() { "all".to_string() } else { self.repos.join(", ") };
            add(ROWS[7], v, format!("({why})"), false, true);
        } else if self.repos == [crate::run::REPOS_NONE] {
            add(ROWS[7], "none".into(), "(no code needed)  enter: choose".into(), true, false);
        } else if self.repos.is_empty() {
            add(ROWS[7], "all".into(), format!("(all {} repos of the project)  enter: choose", self.project_repos.len()), false, true);
        } else {
            add(
                ROWS[7],
                self.repos.join(", "),
                format!("({} of {})  enter: choose", self.repos.len(), self.project_repos.len()),
                true,
                false,
            );
        }
        v
    }
    /// Steps a choice row (d = ±1); false when the row has no choices or is locked.
    pub(super) fn step(&mut self, row: usize, d: i32) -> bool {
        if self.locked(row).is_some() {
            return false;
        }
        let pick = |list: &[&str], cur: &str| -> String {
            let n = list.len() as i32;
            let i = list.iter().position(|x| *x == cur).map_or(0, |i| i as i32 + d);
            list[i.rem_euclid(n) as usize].to_string()
        };
        match row {
            R_MODEL => self.model = pick(ops::MODELS, &self.model),
            R_EFFORT => self.effort = pick(ops::EFFORTS, &self.effort),
            R_BROWSER => self.browser = pick(&["", "off", "chrome"], &self.browser),
            _ => return false,
        }
        true
    }
    pub(super) fn is_text_row(row: usize) -> bool {
        matches!(row, R_TITLE | R_BASE)
    }
    pub(super) fn open_text(&mut self, row: usize) {
        let mut i = Input::new(InputKind::NewSession, String::new());
        i.set(if row == R_TITLE { self.title.clone() } else { self.base.clone() });
        self.text = Some((row, i));
    }
}

/// Column ranges of the two tab labels inside the box (relative to the inner left edge).
pub(super) fn form_tab_ranges() -> [(u16, u16); 2] {
    let a = TAB_NAMES[0].chars().count() as u16;
    let b = TAB_NAMES[1].chars().count() as u16;
    [(0, a), (a + 3, a + 3 + b)]
}

/// Display width where the globe counts two cells.
fn cells(s: &str) -> usize {
    s.chars().count() + s.chars().filter(|c| *c == '🌐').count()
}
fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(cells(s))))
}

impl App {
    /// E: the form for a task.
    pub(super) fn open_editor(&mut self, id: &str) {
        let Some(t) = &self.tracker else { return };
        let r = (|| -> Result<Form> {
            let c = t.get(id)?;
            if c.parent().is_some() {
                anyhow::bail!("{id}: only tasks can be edited, not subtasks");
            }
            guard_lead(t, id)?;
            let mut f = blank_form(&t.project);
            let model = c.front.get("lead_model").filter(|m| !m.is_empty());
            let effort = c.front.get("lead_effort").filter(|m| !m.is_empty());
            f.id = Some(id.to_string());
            f.status = c.status();
            f.title = c.title();
            f.model_set = model.is_some();
            f.effort_set = effort.is_some();
            f.model = model.unwrap_or_else(|| f.project_model.clone());
            f.effort = effort.unwrap_or_else(|| "default".into());
            f.browser = c.front.get("browser").unwrap_or_default();
            f.base = c.front.get("base").unwrap_or_default();
            f.blocked_by = c.blocked_by().join(", ");
            f.risk = c.front.get("risk").unwrap_or_default();
            f.orig_desc = c.section("Description").unwrap_or_default();
            f.orig_title = f.title.clone();
            f.orig_model = f.model.clone();
            f.orig_effort = f.effort.clone();
            f.orig_browser = f.browser.clone();
            f.orig_base = f.base.clone();
            f.repos = c.front.get_list("repos");
            f.orig_repos = f.repos.clone();
            f.desc.set(f.orig_desc.clone());
            Ok(f)
        })();
        match r {
            Ok(f) => self.show_form(f),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// n: the same form for a new task (Backlog); the title is typed first.
    pub(super) fn open_new_task(&mut self) {
        let Some(sp) = self.spaces.get(self.cur) else { return };
        let mut f = blank_form(&sp.project);
        f.status = "backlog".into();
        f.model = f.project_model.clone();
        f.orig_model = f.model.clone();
        f.open_text(R_TITLE);
        self.show_form(f);
    }

    pub(super) fn form_key(&mut self, k: KeyEvent) {
        let Some(f) = self.form_mut() else { return };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // the repos picker is open: ↑↓ move, space toggles, enter / esc close
        if let Some(cur) = f.pick {
            let n = f.project_repos.len().max(1);
            match k.code {
                KeyCode::Up => f.pick = Some(cur.checked_sub(1).unwrap_or(n - 1)),
                KeyCode::Down => f.pick = Some((cur + 1) % n),
                KeyCode::Char(' ') => {
                    if let Some(r) = f.project_repos.get(cur).cloned() {
                        f.repos.retain(|x| x != crate::run::REPOS_NONE);
                        match f.repos.iter().position(|x| *x == r) {
                            Some(i) => {
                                f.repos.remove(i);
                            }
                            None => f.repos.push(r),
                        }
                        // keep the project's order; every repo chosen = all
                        let all = f.project_repos.clone();
                        f.repos.sort_by_key(|x| all.iter().position(|a| a == x));
                        if f.repos.len() == all.len() {
                            f.repos.clear();
                        }
                    }
                }
                KeyCode::Char('a') => f.repos.clear(),
                KeyCode::Char('n') => f.repos = vec![crate::run::REPOS_NONE.to_string()],
                KeyCode::Enter | KeyCode::Esc => f.pick = None,
                _ => {}
            }
            return;
        }
        // a text field is open: it takes everything
        if let Some((row, inp)) = f.text.as_mut() {
            match k.code {
                KeyCode::Esc => f.text = None,
                KeyCode::Enter => {
                    let text = inp.buf.trim().to_string();
                    let row = *row;
                    if row == R_BASE {
                        match ops::clean_base(&text) {
                            Ok(b) => f.base = b,
                            Err(e) => return self.flash(format!("{e:#}"), true),
                        }
                    } else {
                        f.title = text;
                    }
                    f.text = None;
                }
                _ => {
                    edit_key(inp, &k);
                }
            }
            return;
        }
        // keys that work on both tabs (the older editor's keys stay as aliases)
        match k.code {
            KeyCode::Esc => return self.close_overlay(OverlayKind::Form),
            KeyCode::Char('s' | 'S') if ctrl => return self.save_form(),
            KeyCode::Tab | KeyCode::BackTab => {
                f.tab = 1 - f.tab;
                return;
            }
            KeyCode::Char('o' | 'O') if ctrl => {
                f.step(R_BROWSER, 1);
                return;
            }
            KeyCode::Char('t' | 'T') if ctrl => {
                let ok = f.step(R_EFFORT, 1);
                f.tab = 0;
                f.row = R_EFFORT;
                if !ok {
                    self.flash("effort can be changed only in Backlog or ToDo", true);
                }
                return;
            }
            KeyCode::Char('b' | 'B') if ctrl => {
                f.tab = 0;
                f.row = R_BASE;
                f.open_text(R_BASE);
                return;
            }
            _ => {}
        }
        if f.tab == 1 {
            match k.code {
                KeyCode::Enter if !k.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) => self.save_form(),
                _ => {
                    edit_key(&mut f.desc, &k);
                }
            }
            return;
        }
        let d = match k.code {
            KeyCode::Up => {
                f.row = f.row.checked_sub(1).unwrap_or(ROWS.len() - 1);
                return;
            }
            KeyCode::Down => {
                f.row = (f.row + 1) % ROWS.len();
                return;
            }
            KeyCode::Left => -1,
            KeyCode::Right | KeyCode::Char(' ') => 1,
            KeyCode::Enter => 2,
            KeyCode::Char('s') => return self.save_form(),
            _ => return,
        };
        let row = f.row;
        self.form_change(row, d);
    }

    /// Changes one row: d = ±1 steps a choice, 2 = enter (a text row opens its input, a choice steps).
    fn form_change(&mut self, row: usize, d: i32) {
        let Some(f) = self.form_mut() else { return };
        f.row = row;
        if let Some(why) = f.locked(row) {
            let m = format!("{}: {why}", ROWS[row]);
            return self.flash(m, true);
        }
        if row == R_REPOS {
            if d == 2 || d == 1 {
                f.pick = Some(0);
            }
            return;
        }
        if Form::is_text_row(row) {
            if d == 2 || d == 1 {
                f.open_text(row);
            }
            return;
        }
        f.step(row, if d == 2 { 1 } else { d });
    }

    pub(super) fn form_click(&mut self, col: u16, row: u16) {
        let Some(f) = self.form_mut() else { return };
        let r = f.rect.get();
        if col <= r.x || col + 1 >= r.x + r.width || row <= r.y || row + 1 >= r.y + r.height {
            return;
        }
        if f.text.is_some() {
            return;
        }
        let x = col - r.x - 1;
        if row == r.y + 1 {
            if let Some(i) = form_tab_ranges().iter().position(|(a, b)| x >= *a && x < *b) {
                f.tab = i;
            }
            return;
        }
        if f.tab != 0 || row < r.y + 3 {
            return;
        }
        let i = (row - r.y - 3) as usize;
        if i < ROWS.len() {
            self.form_change(i, 2);
        }
    }

    fn save_form(&mut self) {
        let Some(f) = self.form() else { return };
        let desc = f.desc.buf.trim().to_string();
        let title = f.title.trim().to_string();
        match &f.id {
            Some(id) => {
                let id = id.clone();
                let e = ops::TaskEdit {
                    title: (title != f.orig_title).then(|| title.clone()),
                    desc: Some(desc),
                    model: (f.model != f.orig_model).then(|| f.model.clone()),
                    effort: (f.effort != f.orig_effort).then(|| f.effort.clone()),
                    base: (f.base != f.orig_base).then(|| f.base.clone()),
                    repos: (f.repos != f.orig_repos).then(|| f.repos.clone()),
                    browser: (f.browser != f.orig_browser).then(|| f.browser.clone()),
                    expect_desc: Some(f.orig_desc.clone()),
                };
                self.close_overlay(OverlayKind::Form);
                self.act(|t| ops::edit_task(t, &id, &e, WHO));
            }
            None => {
                if title.is_empty() {
                    let f = self.form_mut().unwrap();
                    f.tab = 0;
                    f.row = R_TITLE;
                    f.open_text(R_TITLE);
                    return self.flash("a task needs a title", true);
                }
                let (model, effort, browser, base, repos) =
                    (f.model.clone(), f.effort.clone(), f.browser.clone(), f.base.clone(), f.repos.clone());
                let pm = f.project_model.clone();
                self.close_overlay(OverlayKind::Form);
                let mut new_id = String::new();
                let tui_cb = self.tui_created_by();
                self.act(|t| {
                    let m = (model != pm).then(|| model.clone());
                    let id = t.create(NewTask {
                        title,
                        description: desc,
                        base: Some(base).filter(|b| !b.is_empty()),
                        model: m,
                        repos,
                        author: WHO.into(),
                        created_by: tui_cb.clone(),
                        ..Default::default()
                    })?;
                    new_id = id.clone();
                    if effort != "default" || !browser.is_empty() {
                        let e = ops::TaskEdit {
                            effort: (effort != "default").then(|| effort.clone()),
                            browser: Some(browser).filter(|b| !b.is_empty()),
                            ..Default::default()
                        };
                        ops::edit_task(t, &id, &e, WHO)?;
                    }
                    Ok(format!("{id} created in Backlog (t: move to ToDo)"))
                });
                if !new_id.is_empty() {
                    self.show_backlog = true;
                    self.sel = Some(new_id);
                    self.build_rows();
                }
            }
        }
    }

    pub(super) fn draw_form(&self, f: &mut Frame, area: Rect) {
        let Some(fm) = self.form() else { return };
        let w = area.width.saturating_sub(4).min(140);
        let h = (area.height.saturating_sub(2)).clamp(10.min(area.height), 30);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 2);
        f.render_widget(Clear, r);
        fm.rect.set(r);
        let title = match &fm.id {
            Some(id) => format!(" {id} · edit task "),
            None => " new task (Backlog) ".to_string(),
        };
        let block =
            Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(Color::Yellow)).title(Line::from(title).bold());
        let inner = block.inner(r);
        f.render_widget(block, r);
        let bar: Vec<Span> = TAB_NAMES
            .iter()
            .enumerate()
            .flat_map(|(i, n)| {
                let s = if i == fm.tab { Span::styled(*n, Style::new().bold().reversed()) } else { Span::styled(*n, Style::new().dim()) };
                [s, Span::raw(if i == 0 { " · " } else { "" })]
            })
            .collect();
        let foot_h = 2.min(inner.height);
        let body =
            Rect { x: inner.x, y: inner.y + 2.min(inner.height), width: inner.width, height: inner.height.saturating_sub(2 + foot_h) };
        f.render_widget(Paragraph::new(Line::from(bar)), Rect { height: 1.min(inner.height), ..inner });
        let foot: Vec<Line> = if fm.tab == 0 {
            vec![
                Line::from("↑↓ row · ←→ / space / enter change · ctrl+s save (not saved before) · tab: Description · esc cancel").dim(),
                Line::from("repos: enter opens the list (↑↓ move · space toggle · a all · n none · enter close) · also: ctrl+o browser · ctrl+t effort · ctrl+b base · mouse: click a tab, a row or a value").dim(),
            ]
        } else {
            vec![
                Line::from("enter / ctrl+s save · alt+enter newline · tab: Settings · esc cancel").dim(),
                Line::from("←→↑↓ move · alt+←→ word · ctrl+a / ctrl+e line start / end · ctrl+w delete word · ctrl+k / ctrl+u delete to end / start").dim(),
            ]
        };
        f.render_widget(Paragraph::new(foot), Rect { y: inner.bottom().saturating_sub(foot_h), height: foot_h, ..inner });
        if fm.tab == 1 {
            let (rows, (crow, ccol)) = fm.desc.layout(body.width.max(1) as usize);
            let visible = (body.height as usize).max(1);
            let top = (crow + 1).saturating_sub(visible);
            let lines: Vec<Line> = rows.iter().skip(top).take(visible).map(|l| Line::from(l.as_str())).collect();
            f.render_widget(Paragraph::new(lines), body);
            let (cx, cy) = (body.x + ccol as u16, body.y + (crow - top) as u16);
            if cx < body.right() && cy < body.bottom() {
                f.set_cursor_position((cx, cy));
            }
            return;
        }
        if let Some(cur) = fm.pick {
            let visible = (body.height as usize).max(1);
            let top = (cur + 1).saturating_sub(visible);
            let lines: Vec<Line> = fm
                .project_repos
                .iter()
                .enumerate()
                .skip(top)
                .take(visible)
                .map(|(i, r)| {
                    let on = fm.repos.is_empty() || fm.repos.contains(r);
                    let s = format!("{} [{}] {r}", if i == cur { "▸" } else { " " }, if on { "x" } else { " " });
                    Line::from(if i == cur { Span::styled(s, Style::new().reversed()) } else { Span::raw(s) })
                })
                .collect();
            f.render_widget(Paragraph::new(lines), body);
            return;
        }
        let mut lines = vec![];
        for (i, rv) in fm.rows().iter().enumerate() {
            let sel = i == fm.row;
            let mut vs = Style::new();
            if rv.bold {
                vs = vs.bold();
            }
            if rv.dim {
                vs = vs.dim();
            }
            if sel {
                vs = vs.reversed();
            }
            let marker = if sel { "▸ " } else { "  " };
            let mut spans = vec![
                Span::styled(marker, Style::new().fg(Color::Yellow)),
                Span::styled(pad(rv.label, 13), if sel { Style::new().bold() } else { Style::new() }),
            ];
            match fm.text.as_ref().filter(|(row, _)| *row == i) {
                Some((_, inp)) => spans.push(Span::styled(format!("{}▏", inp.buf), Style::new().fg(Color::Yellow).underlined())),
                None => {
                    spans.push(Span::styled(pad(&rv.value, 18), vs));
                    spans.push(Span::styled(format!(" {}", rv.source), Style::new().dim()));
                }
            }
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines), body);
    }
}

fn blank_form(p: &Project) -> Form {
    let pm = |k: &str, d: &str| p.card.front.get(k).filter(|v| !v.is_empty()).unwrap_or_else(|| d.into());
    Form {
        id: None,
        tab: 0,
        row: 0,
        status: String::new(),
        title: String::new(),
        model: String::new(),
        effort: "default".into(),
        browser: String::new(),
        base: String::new(),
        orig_title: String::new(),
        orig_model: String::new(),
        orig_effort: "default".into(),
        orig_browser: String::new(),
        orig_base: String::new(),
        repos: vec![],
        orig_repos: vec![],
        project_repos: crate::run::resolve_repos(p.path.as_deref().unwrap_or(std::path::Path::new("")), p.card.front.get_list("repos"))
            .map(|r| r.0)
            .unwrap_or_default(),
        pick: None,
        orig_desc: String::new(),
        model_set: false,
        effort_set: false,
        blocked_by: String::new(),
        risk: String::new(),
        project_model: pm("lead_model", "opus"),
        project_effort: pm("lead_effort", ""),
        project_browser: pm("browser", "off"),
        desc: Input::new(InputKind::NewSession, String::new()),
        text: None,
        rect: Default::default(),
    }
}
