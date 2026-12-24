// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

//! The project settings screen (`e`, this project only) and what it shares with the general one
//! (`S`, general.rs). Keys, choices, defaults and sources come from `tf_core::settings`.

use super::*;
use tf_core::settings::{self, Kind, Scope};

pub(super) const TABS: &[&str] = &["Project", "Auto model", "Tools"];
const RISK_ROWS: &[&str] = &["not rated", "low", "medium", "high"];
/// The rows of the Project tab.
pub(super) const PROJECT_ROWS: &[&str] = &[
    "workspace",
    "max_leads",
    "lead_model",
    "lead_effort",
    "lead_model_auto",
    "lead_advisor",
    "pr",
    "pr_watch",
    "escalate",
    "models_unavailable",
    "escalate_max_rounds",
    "browser",
    "worker_model",
    "worker_effort",
    "reviewer_model",
    "reviewer_effort",
    "archive_after",
    "favorite",
    FOLDER_ROW,
];
/// The project folder: not a plain setting, enter opens the folder picker.
pub(super) const FOLDER_ROW: &str = "folder";
/// `archive_after` takes any number of days; these are the ones ← → step through.
const DAY_STEPS: &[&str] = &["off", "1", "2", "3", "4", "5", "7", "10", "14"];

/// What ← → cycle through for `key`; empty for keys that are typed (or `max_leads`, a counter).
pub(super) fn choices(key: &str) -> Vec<&'static str> {
    match settings::find(key).map(|s| s.kind) {
        Some(Kind::Choice(c)) => c.to_vec(),
        Some(Kind::Model(extra)) => extra.iter().chain(settings::MODEL_ALIASES).copied().collect(),
        Some(Kind::Days) => DAY_STEPS.to_vec(),
        _ => vec![],
    }
}

/// Is `key` entered as text (not cycled)?
pub(super) fn is_typed(key: &str) -> bool {
    key != "max_leads" && choices(key).is_empty()
}

/// Where each tab label sits in the tab bar: (start, end) columns relative to the popup's inner area.
pub(super) fn tab_ranges(tabs: &[&str]) -> Vec<(u16, u16)> {
    let mut x = 1;
    tabs.iter()
        .map(|t| {
            let w = t.chars().count() as u16 + 2;
            let r = (x, x + w);
            x += w + 3;
            r
        })
        .collect()
}

pub(super) fn tab_bar(tabs: &[&str], cur: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (i, t) in tabs.iter().enumerate() {
        let st = if i == cur { Style::new().reversed().bold() } else { Style::new().dim() };
        spans.push(Span::styled(format!(" {t} "), st));
        spans.push(Span::raw("   "));
    }
    Line::from(spans)
}

/// A settings popup: `header` stays, `body` scrolls so that its line `sel` is visible (at the last
/// selectable line, `last`, as much of what follows as fits is shown too).
pub(super) fn draw_popup(f: &mut Frame, r: Rect, block: Block, header: Vec<Line>, body: Vec<Line>, sel: usize, last: bool) {
    let inner = block.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(block, r);
    let head = (header.len() as u16).min(inner.height);
    f.render_widget(Paragraph::new(header), Rect { height: head, ..inner });
    let rest = Rect { y: inner.y + head, height: inner.height - head, ..inner };
    let h = rest.height as usize;
    let off = if last { body.len().saturating_sub(h).min(sel) } else { (sel + 1).saturating_sub(h) };
    f.render_widget(Paragraph::new(body).scroll((off as u16, 0)), rest);
}

pub(super) fn popup_block(title: String, hint: &'static str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(Color::Yellow))
        .title(Line::from(format!(" {title} ")).bold())
        .title_bottom(Line::from(hint).dim())
}

/// `s` in at most `max` characters, ending in `…` when cut.
pub(super) fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max.saturating_sub(1)).chain(['…']).collect()
}

/// ` key  ‹ value ›  [source]  help` (source only for keys a project can override). A long value is
/// cut so that the source stays inside `width`.
pub(super) fn setting_line(key: &str, value: &str, source: Option<&str>, help: &str, sel: bool, width: usize) -> Line<'static> {
    // 21 for the key, 4 around the value, ` [source]`
    let value = clip(value, width.saturating_sub(25 + source.map_or(0, |s| s.len() + 3)));
    let val = if sel { format!("‹ {value} ›") } else { format!("  {value}  ") };
    let st = if sel { Style::new().reversed() } else { Style::new() };
    let mut spans = vec![Span::raw(format!(" {key:<20}")), Span::styled(format!("{val:<12}"), st.bold())];
    if let Some(s) = source {
        spans.push(Span::styled(format!(" [{s}]"), Style::new().fg(Color::Cyan)));
    }
    spans.push(Span::styled(format!("  {help}"), Style::new().dim()));
    Line::from(spans)
}

/// The settings-screen hint for `max_leads`: with `workspace: in_place` the dispatcher runs only one
/// lead at a time whatever max_leads says (see `run::lead_limit`), so say that instead.
pub(super) fn max_leads_help(p: &Project) -> &'static str {
    if run::in_place(p) {
        "in_place: 1 at a time (workspace: copy for more)"
    } else {
        "tasks of this project worked on at the same time"
    }
}

fn help_of(key: &str, p: &Project) -> &'static str {
    match key {
        "workspace" => "copy: each task in its own git worktree",
        "max_leads" => max_leads_help(p),
        "lead_model" => "the lead: plans, delegates, checks (new tasks)",
        "lead_model_auto" => "on: the lead's model / effort follow the task's risk (Auto model tab)",
        "lead_effort" => "how hard the lead thinks",
        "worker_model" => "subagents that do the subtasks",
        "worker_effort" => "how hard the subagents think",
        "reviewer_model" => "worker = same as worker_model (sonnet advised)",
        "reviewer_effort" => "worker = same as worker_effort (medium advised)",
        "lead_advisor" => "a model the lead consults (costly: resent uncached)",
        "archive_after" => "closed tasks older than this many working days leave the list",
        "favorite" => "on: listed first, under FAVORITES (F on the board)",
        "browser" => "chrome: leads drive your Chrome (one at a time; E sets it per task)",
        "pr" => "lead opens a PR when the task changed git files",
        "pr_watch" => "react to the PR of tasks in Review (feedback goes back to the lead)",
        _ => settings::find(key).map_or("", |s| s.help),
    }
}

/// The PROJECT.md key of an Auto model cell. Row 0 ("not rated") is lead_model / lead_effort.
fn auto_cell(row: usize, col: usize) -> String {
    match (row, col) {
        (0, 0) => "lead_model".into(),
        (0, _) => "lead_effort".into(),
        (r, 0) => format!("auto_{}_model", RISK_ROWS[r]),
        (r, _) => format!("auto_{}_effort", RISK_ROWS[r]),
    }
}

impl App {
    // ---------- dispatcher and settings ----------

    pub(super) fn toggle_dispatcher(&mut self) {
        if self.daemon_on {
            match daemon::stop() {
                Ok(()) => self.flash("dispatcher stopped: ToDo tasks wait for s; running leads finish their work", false),
                Err(e) => self.flash(format!("{e:#}"), true),
            }
            self.refresh();
        } else {
            self.show_input(Input::new(
                InputKind::Confirm(String::new(), Action::Dispatcher),
                "Turn the dispatcher on? Leads start by themselves for ToDo tasks in every project (y / esc)".into(),
            ));
        }
    }

    pub(super) fn dispatcher_on(&mut self) {
        match daemon::start() {
            Ok((pid, child)) => {
                self.children.extend(child);
                self.daemon_on = true;
                self.flash(format!("dispatcher on (pid {pid}): ToDo tasks start by themselves, until D, logout or reboot"), false)
            }
            Err(e) => self.flash(format!("dispatcher: {e:#}"), true),
        }
        std::thread::sleep(Duration::from_millis(300));
        self.refresh();
    }

    pub(super) fn settings_key(&mut self, k: KeyEvent) {
        let Some(row) = self.settings() else { return };
        self.load_config();
        // tabs: Project · Auto model · Tools
        match k.code {
            KeyCode::Tab => return self.settings_tab_go((self.settings_tab + 1) % TABS.len()),
            KeyCode::BackTab => return self.settings_tab_go((self.settings_tab + TABS.len() - 1) % TABS.len()),
            KeyCode::Char('g') => return self.settings_tab_go(0),
            KeyCode::Char('a') => return self.settings_tab_go(1),
            KeyCode::Char('t') => return self.settings_tab_go(2),
            _ => {}
        }
        if self.settings_tab == 1 {
            return self.auto_key(k);
        }
        let n = PROJECT_ROWS.len();
        let row = row.min(n - 1);
        let key = PROJECT_ROWS[row];
        match k.code {
            KeyCode::Enter if key == FOLDER_ROW => self.open_folder_picker(),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l' | ' ') if key == FOLDER_ROW => {}
            KeyCode::Enter if is_typed(key) => self.ask_setting(false, key),
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('e') => self.close_overlay(OverlayKind::Settings),
            KeyCode::Up | KeyCode::Char('k') => self.set_settings((row + n - 1) % n),
            KeyCode::Down | KeyCode::Char('j') => self.set_settings((row + 1) % n),
            KeyCode::Left | KeyCode::Char('h') => self.change_key(key, -1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => self.change_key(key, 1),
            KeyCode::Char('x') if settings::find(key).is_some_and(|s| s.scope == Scope::Override) => self.reset_project(key),
            _ => {}
        }
    }

    /// Switches the settings tab: 0 Project, 1 Auto model, 2 Tools (its own screen on top).
    pub(super) fn settings_tab_go(&mut self, tab: usize) {
        if tab == 2 {
            self.settings_tab = 0;
            self.open_tools(false);
        } else {
            self.settings_tab = tab;
        }
    }

    /// Keys of the Auto model tab: ↑↓ risk row, ←→ column, space / enter cycles and saves.
    fn auto_key(&mut self, k: KeyEvent) {
        let (r, c) = self.auto_sel;
        let on = self.spaces.get(self.cur).is_some_and(|s| crate::auto::is_on(&s.project.card.front));
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('e') => self.settings_tab = 0,
            _ if !on => {
                if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) {
                    self.change_key("lead_model_auto", 1);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.auto_sel = ((r + 3) % 4, c),
            KeyCode::Down | KeyCode::Char('j') => self.auto_sel = ((r + 1) % 4, c),
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => self.auto_sel = (r, 1 - c),
            KeyCode::Enter | KeyCode::Char(' ') => self.change_key(&auto_cell(r, c), 1),
            _ => {}
        }
    }

    /// Mouse click while a settings screen is open: a tab in the tab bar.
    pub(super) fn settings_click(&mut self, col: u16, row: u16) {
        let r = self.settings_rect.get();
        if row != r.y + 1 {
            return;
        }
        let general = self.top_kind() == Some(OverlayKind::General);
        let tabs = if general { general::TABS } else { TABS };
        let x = r.x + 1;
        if let Some(i) = tab_ranges(tabs).iter().position(|(a, b)| col >= x + a && col < x + b) {
            if general {
                self.general_tab_go(i);
            } else {
                self.settings_tab_go(i);
            }
        }
    }

    /// Steps a setting to the previous / next value and saves PROJECT.md right away.
    pub(super) fn change_key(&mut self, key: &str, d: i32) {
        let Some(sp) = self.spaces.get(self.cur) else { return };
        let cur = settings::effective(key, Some(&sp.project.card.front), &self.io.config).value.unwrap_or_default();
        let cur = if key == "archive_after" { settings::archive_label(&cur) } else { cur };
        let choices = choices(key);
        let new = if key == "max_leads" {
            let v: i32 = cur.parse().unwrap_or(1);
            (v + d).clamp(1, 9).to_string()
        } else if choices.is_empty() {
            return;
        } else {
            let i = choices.iter().position(|c| *c == cur).map_or(0, |i| (i as i32 + d).rem_euclid(choices.len() as i32) as usize);
            choices[i].to_string()
        };
        if new != cur {
            self.save_project(key, Some(&new));
        }
    }

    /// Removes the project's line of an override key: back to the general default.
    pub(super) fn reset_project(&mut self, key: &str) {
        let Some(sp) = self.spaces.get(self.cur) else { return };
        let e = settings::effective(key, Some(&sp.project.card.front), &self.io.config);
        if e.source != settings::Source::Project {
            return self.flash(format!("{key}: the project does not set it"), false);
        }
        self.save_project(key, None);
    }

    /// Writes (None: removes) one key in PROJECT.md.
    pub(super) fn save_project(&mut self, key: &str, value: Option<&str>) {
        if self.refuse_archived() {
            return;
        }
        let Some(sp) = self.spaces.get_mut(self.cur) else { return };
        // the loaded card is a copy from the last refresh: edit what is on disk now
        let mut card = match store::read_project_card(&sp.project) {
            Ok(c) => c,
            Err(e) => return self.flash(format!("{e:#}"), true),
        };
        let mut front = card.front.clone();
        match value {
            Some(v) => {
                if let Err(e) = settings::project_set(&mut front, key, v) {
                    return self.flash(format!("{e:#}"), true);
                }
            }
            None => settings::project_unset(&mut front, key),
        }
        card.front = front;
        let r = store::write_atomic(&card.path, &card.render());
        sp.project.card = card;
        let name = sp.project.name.clone();
        match r {
            Ok(()) if key == "workspace" && value == Some("copy") => match run::copy_check(&sp.project) {
                Ok(c) => self.flash(format!("{name}: workspace = copy ({c})"), false),
                Err(e) => self.flash(format!("{name}: workspace = copy, but tasks will not start: {e:#}"), true),
            },
            Ok(()) => match value {
                Some(v) => self.flash(format!("{name}: {key} = {}", settings::mask(v)), false),
                None => self.flash(format!("{name}: {key} removed from PROJECT.md (general default)"), false),
            },
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn draw_settings(&self, f: &mut Frame, area: Rect) {
        let (Some(row), Some(sp)) = (self.settings(), self.spaces.get(self.cur)) else { return };
        let p = &sp.project;
        let w = area.width.saturating_sub(4).min(100);
        let h = (PROJECT_ROWS.len() as u16 + 16).min(area.height);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 3);
        self.settings_rect.set(r);
        let block = popup_block(
            format!("{}: project settings (this project only)", p.name),
            " ↑↓ row · ←→ change · enter type · x default · tab tabs · esc close ",
        );
        let header = vec![tab_bar(TABS, self.settings_tab), Line::raw("")];
        if self.settings_tab == 1 {
            let sel = 4 + self.auto_sel.0;
            draw_popup(f, r, block, header, self.auto_lines(p), sel, self.auto_sel.0 == 3);
            return;
        }
        let row = row.min(PROJECT_ROWS.len() - 1);
        let mut lines = vec![];
        for (i, key) in PROJECT_ROWS.iter().enumerate() {
            let Some(spec) = settings::find(key) else { continue };
            let e = settings::effective(key, Some(&p.card.front), &self.io.config);
            let source = (spec.scope == Scope::Override).then(|| e.source.label());
            let value = settings::display_value(spec, &e);
            lines.push(setting_line(key, &value, source, help_of(key, p), i == row, w.saturating_sub(2) as usize));
        }
        let dim = Style::new().dim();
        let info = |name: &str, v: String| Line::from(vec![Span::raw(format!(" {name:<20}")), Span::raw(v)]);
        let path = p.path.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
        lines.push(Line::raw(""));
        let selected = PROJECT_ROWS[row] == FOLDER_ROW;
        let sel_line = if selected { lines.len() } else { row };
        lines.push(setting_line(FOLDER_ROW, &path, None, "enter: change", selected, w.saturating_sub(2) as usize));
        if !run::in_place(p) {
            let (txt, style) = match self.io.copy_check.as_ref().filter(|c| c.0 == p.name).map(|c| &c.1) {
                Some(Ok(s)) => (s.clone(), Style::new().fg(Color::Green)),
                Some(Err(e)) => (e.clone(), Style::new().fg(Color::Red)),
                None => ("checking…".to_string(), dim),
            };
            lines.push(Line::from(vec![Span::raw(format!(" {:<20}", "copy check")), Span::styled(txt, style)]));
        }
        let dispatcher = if self.daemon_on { "on: ToDo tasks start by themselves" } else { "off: ToDo tasks wait for s (D turns it on)" };
        lines.push(info("dispatcher", dispatcher.into()));
        // shown only: edited in PROJECT.md or with `tf project settings`
        for key in ["repos", "delivery.before_review", "delivery.after_accept"] {
            if let Some(v) = settings::project_value(&p.card.front, key).filter(|v| !v.is_empty()) {
                lines.push(info(key.trim_start_matches("delivery."), format!("{} (read-only here)", settings::mask(&v))));
            }
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Conventions (tests, linter, commit rules) and delivery steps live in", dim));
        lines.push(Line::styled(format!(" {}", p.card.path.display()), dim));
        lines.push(Line::styled(" Edit that file, or ask the main session to.", dim));
        draw_popup(f, r, block, header, lines, sel_line, selected);
    }

    /// The Auto model tab: a short explanation and the risk → model / effort matrix.
    fn auto_lines(&self, p: &Project) -> Vec<Line<'static>> {
        let dim = Style::new().dim();
        let on = crate::auto::is_on(&p.card.front);
        let mut lines = vec![
            Line::styled(" The lead rates the task's risk while planning; tf then runs it with this model / effort.", dim),
            Line::styled(" A model or effort set on the task (E) wins.", dim),
            Line::raw(""),
        ];
        if !on {
            lines.push(Line::from(vec![
                Span::raw(" lead_model_auto is "),
                Span::styled("off", Style::new().bold()),
                Span::raw(": turn it on in Project, or press space / enter here"),
            ]));
            return lines;
        }
        lines.push(Line::styled(format!(" {:<12}{:<14}{:<14}", "risk", "lead model", "lead effort"), Style::new().bold()));
        for (r, name) in RISK_ROWS.iter().enumerate() {
            let mut spans = vec![Span::raw(format!(" {name:<12}"))];
            for c in 0..2 {
                let key = auto_cell(r, c);
                let v = settings::effective(&key, Some(&p.card.front), &self.io.config).value.unwrap_or_default();
                let changed = crate::auto::cell_default(&key).is_some_and(|d| d != v);
                let sel = self.auto_sel == (r, c);
                let txt = if sel { format!("‹ {v} ›") } else { format!("  {v}  ") };
                let mut st = if changed {
                    Style::new().bold()
                } else if r == 0 {
                    Style::new()
                } else {
                    dim
                };
                if sel {
                    st = st.reversed();
                }
                spans.push(Span::styled(format!("{txt:<14}"), st));
            }
            if r == 0 {
                spans.push(Span::styled("= lead_model / lead_effort", dim));
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            " ↑↓ row · ←→ column · space / enter cycles (saved at once) · esc back · dim = default, bold = changed",
            dim,
        ));
        lines
    }
}
