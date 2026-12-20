// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

use super::*;

pub(super) const MODELS: &[&str] = &["opus", "sonnet", "haiku", "fable"];
pub(super) const EFFORTS: &[&str] = &["default", "low", "medium", "high", "xhigh", "max"];
/// Reviewer choices start with "worker": unset, the reviewer follows worker_model / worker_effort.
pub(super) const REVIEWER_MODELS: &[&str] = &["worker", "opus", "sonnet", "haiku"];
pub(super) const REVIEWER_EFFORTS: &[&str] = &["worker", "default", "low", "medium", "high", "xhigh", "max"];
pub(super) const SETTINGS: &[(&str, &[&str])] = &[
    ("workspace", &["in_place", "copy"]),
    ("max_leads", &[]),
    ("lead_model", MODELS),
    ("lead_effort", EFFORTS),
    ("lead_model_auto", &["off", "on"]),
    ("lead_advisor", &["off", "fable", "opus"]),
    ("pr", &["on", "off"]),
    ("pr_watch", &["on", "off"]),
    ("browser", &["off", "chrome"]),
    ("worker_model", MODELS),
    ("worker_effort", EFFORTS),
    ("reviewer_model", REVIEWER_MODELS),
    ("reviewer_effort", REVIEWER_EFFORTS),
    ("archive_after", &["off", "1", "2", "3", "4", "5", "7", "10", "14"]),
];
pub(super) const TABS: &[&str] = &["General", "Auto model", "Tools", "Accounts"];
pub(super) const ACCT_TAB: usize = 3;
const STRATEGIES: &[&str] = &["first", "others", "even"];
const RISK_ROWS: &[&str] = &["not rated", "low", "medium", "high"];

/// Where each tab label sits in the tab bar: (start, end) columns relative to the popup's inner area.
pub(super) fn tab_ranges() -> Vec<(u16, u16)> {
    let mut x = 1;
    TABS.iter()
        .map(|t| {
            let w = t.chars().count() as u16 + 2;
            let r = (x, x + w);
            x += w + 3;
            r
        })
        .collect()
}

/// The PROJECT.md key and choices of an Auto model cell. Row 0 ("not rated") is lead_model / lead_effort.
fn auto_cell(row: usize, col: usize) -> (String, &'static [&'static str]) {
    match (row, col) {
        (0, 0) => ("lead_model".into(), MODELS),
        (0, _) => ("lead_effort".into(), EFFORTS),
        (r, 0) => (format!("auto_{}_model", RISK_ROWS[r]), crate::auto::CELL_MODELS),
        (r, _) => (format!("auto_{}_effort", RISK_ROWS[r]), EFFORTS),
    }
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

/// Current `archive_after` as shown in the settings screen: `off` or a number of working days.
fn archive_after_label(p: &Project) -> String {
    tf_core::archive::threshold(&p.card).map_or("off".into(), |n| n.to_string())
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
        // tabs: General · Auto model · Tools
        match k.code {
            KeyCode::Tab => return self.settings_tab_go((self.settings_tab + 1) % TABS.len()),
            KeyCode::BackTab => return self.settings_tab_go((self.settings_tab + TABS.len() - 1) % TABS.len()),
            KeyCode::Char('g') => return self.settings_tab_go(0),
            KeyCode::Char('a') => return self.settings_tab_go(1),
            KeyCode::Char('t') => return self.settings_tab_go(2),
            KeyCode::Char('v') => return self.settings_tab_go(ACCT_TAB),
            _ => {}
        }
        if self.settings_tab == ACCT_TAB {
            return self.accounts_key(k);
        }
        if self.settings_tab == 1 {
            return self.auto_key(k);
        }
        let n = SETTINGS.len();
        match k.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('e') => self.close_overlay(OverlayKind::Settings),
            KeyCode::Up | KeyCode::Char('k') => self.set_settings((row + n - 1) % n),
            KeyCode::Down | KeyCode::Char('j') => self.set_settings((row + 1) % n),
            KeyCode::Left | KeyCode::Char('h') => self.change_setting(row, -1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => self.change_setting(row, 1),
            _ => {}
        }
    }

    /// Switches the settings tab: 0 General, 1 Auto model, 2 Tools (its own screen on top).
    pub(super) fn settings_tab_go(&mut self, tab: usize) {
        if tab == 2 {
            self.settings_tab = 0;
            self.open_tools();
        } else {
            self.settings_tab = tab;
        }
    }

    /// Writes accounts and strategy into config.yml (other keys stay) and re-reads them.
    pub(super) fn save_accounts(&mut self, accs: Vec<crate::accounts::Account>, strat: crate::accounts::Strategy) {
        match crate::accounts::save(&accs, strat) {
            Ok(()) => self.accounts = (accs, strat),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// Keys of the Accounts tab: row 0 is account_strategy, then one row per account, then "add".
    pub(super) fn accounts_key(&mut self, k: KeyEvent) {
        let (mut accs, mut strat) = self.accounts.clone();
        let n = accs.len() + 2;
        let r = self.acct_sel.min(n - 1);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('e') => self.settings_tab = 0,
            KeyCode::Up | KeyCode::Char('k') => self.acct_sel = (r + n - 1) % n,
            KeyCode::Down | KeyCode::Char('j') => self.acct_sel = (r + 1) % n,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') if r == 0 => {
                let d = if matches!(k.code, KeyCode::Left | KeyCode::Char('h')) { -1 } else { 1 };
                let i = STRATEGIES.iter().position(|s| *s == strat.name()).unwrap_or(0) as i32;
                strat = crate::accounts::Strategy::parse(STRATEGIES[(i + d).rem_euclid(STRATEGIES.len() as i32) as usize]);
                self.save_accounts(accs, strat);
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') | KeyCode::Char('c')
                if r >= 1 && r <= accs.len() =>
            {
                if accs[r - 1].is_token() {
                    return self.flash("a token account has no Claude in Chrome", true);
                }
                accs[r - 1].chrome = !accs[r - 1].chrome;
                self.save_accounts(accs, strat);
            }
            KeyCode::Char('x') if r >= 1 && r <= accs.len() => {
                accs.remove(r - 1);
                self.acct_sel = r.min(accs.len() + 1);
                self.save_accounts(accs, strat);
            }
            KeyCode::Enter | KeyCode::Char('n') if r >= 1 => {
                let idx = if matches!(k.code, KeyCode::Char('n')) { accs.len() } else { r - 1 };
                let cur = accs.get(idx).map(|a| a.name.clone()).unwrap_or_default();
                let mut inp = Input::new(InputKind::AcctText(idx, AcctField::Name), "Account name".into());
                inp.set(cur);
                self.show_input(inp);
            }
            _ => {}
        }
    }

    /// An account text was entered: the name step stores the name and asks the config dir next.
    pub(super) fn acct_text(&mut self, idx: usize, field: AcctField, text: &str) {
        let (mut accs, strat) = self.accounts.clone();
        let text = text.trim().to_string();
        match field {
            AcctField::Name => {
                if text.is_empty() {
                    return self.flash("account name is empty", true);
                }
                if accs.iter().enumerate().any(|(i, a)| i != idx && a.name == text) {
                    return self.flash(format!("there is already an account '{text}'"), true);
                }
                if idx >= accs.len() {
                    accs.push(crate::accounts::Account { name: text.clone(), ..Default::default() });
                } else {
                    accs[idx].name = text.clone();
                }
                let idx = idx.min(accs.len() - 1);
                let dir = accs[idx].config_dir.clone();
                self.save_accounts(accs, strat);
                let mut inp = Input::new(
                    InputKind::AcctText(idx, AcctField::Dir),
                    format!("Config dir of {text} (empty or ~/.claude = the default one)"),
                );
                inp.set(dir);
                self.show_input(inp);
            }
            AcctField::Dir => {
                if let Some(a) = accs.get_mut(idx) {
                    a.config_dir = text;
                    self.save_accounts(accs, strat);
                }
            }
        }
    }

    /// Lines of the Accounts tab.
    fn accounts_lines(&self) -> Vec<Line<'static>> {
        let dim = Style::new().dim();
        let (accs, strat) = &self.accounts;
        let r = self.acct_sel.min(accs.len() + 1);
        let mut lines = vec![
            Line::styled(
                " Global (config.yml): tf spreads runs over these Claude accounts. `tf help accounts` says how to set one up.",
                dim,
            ),
            Line::raw(""),
        ];
        let v = if r == 0 { format!("‹ {} ›", strat.name()) } else { format!("  {}  ", strat.name()) };
        lines.push(Line::from(vec![
            Span::raw(format!(" {:<17}", "account_strategy")),
            Span::styled(format!("{v:<12}"), if r == 0 { Style::new().reversed().bold() } else { Style::new().bold() }),
            Span::styled("  first: the first until limited · others: keep the first for main · even: round robin", dim),
        ]));
        for (i, a) in accs.iter().enumerate() {
            let dir = if a.is_token() {
                a.token.as_str()
            } else if a.config_dir.is_empty() {
                "(default)"
            } else {
                a.config_dir.as_str()
            };
            let line =
                format!(" {:<17}{:<16}{:<11}{:<30}chrome: {}", "account", a.name, a.kind(), dir, if a.can_chrome() { "yes" } else { "no" });
            lines.push(if r == i + 1 { Line::styled(line, Style::new().reversed()) } else { Line::raw(line) });
        }
        let add = " + add an account (n)";
        lines.push(if r == accs.len() + 1 { Line::styled(add, Style::new().reversed()) } else { Line::raw(add) });
        lines.push(Line::raw(""));
        lines.push(Line::styled(" ↑↓ row · ←→ change · enter edit · n new · x remove · c chrome (saved at once) · esc back", dim));
        lines
    }

    /// Keys of the Auto model tab: ↑↓ risk row, ←→ column, space / enter cycles and saves.
    fn auto_key(&mut self, k: KeyEvent) {
        let (r, c) = self.auto_sel;
        let on = self.spaces.get(self.cur).is_some_and(|s| crate::auto::is_on(&s.project.card.front));
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('e') => self.settings_tab = 0,
            _ if !on => {
                if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) {
                    self.change_key("lead_model_auto", &["off", "on"], 1);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.auto_sel = ((r + 3) % 4, c),
            KeyCode::Down | KeyCode::Char('j') => self.auto_sel = ((r + 1) % 4, c),
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => self.auto_sel = (r, 1 - c),
            KeyCode::Enter | KeyCode::Char(' ') => {
                let (key, choices) = auto_cell(r, c);
                self.change_key(&key, choices, 1);
            }
            _ => {}
        }
    }

    /// Mouse click while the settings overlay is open: a tab in the tab bar.
    pub(super) fn settings_click(&mut self, col: u16, row: u16) {
        let r = self.settings_rect.get();
        if row != r.y + 1 {
            return;
        }
        let x = r.x + 1;
        if let Some(i) = tab_ranges().iter().position(|(a, b)| col >= x + a && col < x + b) {
            self.settings_tab_go(i);
        }
    }

    /// Steps a setting to the previous / next value and saves PROJECT.md right away.
    pub(super) fn change_setting(&mut self, row: usize, d: i32) {
        let (key, choices) = SETTINGS[row];
        self.change_key(key, choices, d);
    }

    pub(super) fn change_key(&mut self, key: &str, choices: &[&str], d: i32) {
        let Some(sp) = self.spaces.get_mut(self.cur) else { return };
        let card = &mut sp.project.card;
        let cur = card.front.get(key).unwrap_or_default();
        let cur = if cur.is_empty() { crate::auto::cell_default(key).map_or(cur, String::from) } else { cur };
        let cur = if cur.is_empty() && key == "lead_model_auto" { "off".to_string() } else { cur };
        let cur = if cur.is_empty() && (key.ends_with("_effort") && !key.starts_with("reviewer")) { "default".to_string() } else { cur };
        let cur = if cur.is_empty() && key.starts_with("reviewer_") { "worker".to_string() } else { cur };
        let cur = if cur.is_empty() && key == "lead_advisor" { "off".to_string() } else { cur };
        let cur = if cur.is_empty() && (key == "pr" || key == "pr_watch") { "on".to_string() } else { cur };
        let cur = if cur.is_empty() && key == "browser" { "off".to_string() } else { cur };
        let cur = if key == "archive_after" { tf_core::archive::threshold(card).map_or("off".into(), |n| n.to_string()) } else { cur };
        let new = if choices.is_empty() {
            // a number: max_leads
            let v: i32 = cur.parse().unwrap_or(1);
            (v + d).clamp(1, 9).to_string()
        } else {
            let i = choices.iter().position(|c| *c == cur).map_or(0, |i| (i as i32 + d).rem_euclid(choices.len() as i32) as usize);
            choices[i].to_string()
        };
        if new == cur {
            return;
        }
        card.front.set_raw(key, &new);
        let r = store::write_atomic(&card.path, &card.render());
        let name = sp.project.name.clone();
        match r {
            Ok(()) if key == "workspace" && new == "copy" => match run::copy_check(&sp.project) {
                Ok(c) => self.flash(format!("{name}: workspace = copy ({c})"), false),
                Err(e) => self.flash(format!("{name}: workspace = copy, but tasks will not start: {e:#}"), true),
            },
            Ok(()) => self.flash(format!("{name}: {key} = {new}"), false),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn draw_settings(&self, f: &mut Frame, area: Rect) {
        let (Some(row), Some(sp)) = (self.settings(), self.spaces.get(self.cur)) else { return };
        let p = &sp.project;
        let w = area.width.saturating_sub(8).min(84);
        let h = (SETTINGS.len() as u16 + 12).min(area.height);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 3);
        f.render_widget(Clear, r);
        self.settings_rect.set(r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(Line::from(format!(" {} settings ", p.name)).bold())
            .title_bottom(Line::from(" ↑↓ select · ←→ change (saved at once) · tab / g a t switch tab · esc close ").dim());
        let mut lines = vec![self.tab_bar(), Line::raw("")];
        if self.settings_tab == ACCT_TAB {
            lines.extend(self.accounts_lines());
            f.render_widget(Paragraph::new(lines).block(block), r);
            return;
        }
        if self.settings_tab == 1 {
            lines.extend(self.auto_lines(p));
            f.render_widget(Paragraph::new(lines).block(block), r);
            return;
        }
        for (i, (key, _)) in SETTINGS.iter().enumerate() {
            let mut v = p.card.front.get(key).unwrap_or_default();
            if v.is_empty() {
                v = crate::auto::cell_default(key).map(String::from).unwrap_or_default();
            }
            if v.is_empty() && *key == "lead_model_auto" {
                v = "off".into();
            }
            if v.is_empty() && (key.ends_with("_effort") && !key.starts_with("reviewer")) {
                v = "default".into();
            }
            if v.is_empty() && key.starts_with("reviewer_") {
                v = "worker".into();
            }
            if v.is_empty() && *key == "lead_advisor" {
                v = "off".into();
            }
            if v.is_empty() && (*key == "pr" || *key == "pr_watch") {
                v = "on".into();
            }
            if v.is_empty() && *key == "browser" {
                v = "off".into();
            }
            if *key == "archive_after" {
                v = archive_after_label(p);
            }
            let help = match *key {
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
                "browser" => "chrome: leads drive your Chrome (one at a time; E sets it per task)",
                "pr" => "lead opens a PR when the task changed git files",
                "pr_watch" => "react to the PR of tasks in Review (feedback goes back to the lead)",
                _ => "",
            };
            let sel = i == row;
            let val = if sel { format!("‹ {v} ›") } else { format!("  {v}  ") };
            let st = if sel { Style::new().reversed() } else { Style::new() };
            lines.push(Line::from(vec![
                Span::raw(format!(" {key:<19}")),
                Span::styled(format!("{val:<12}"), st.bold()),
                Span::styled(format!("  {help}"), Style::new().dim()),
            ]));
        }
        let dim = Style::new().dim();
        let path = p.path.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![Span::raw(format!(" {:<19}", "folder")), Span::raw(path)]));
        if run::in_place(p) {
            // nothing to check
        } else {
            let (txt, style) = match self.io.copy_check.as_ref().filter(|c| c.0 == p.name).map(|c| &c.1) {
                Some(Ok(s)) => (s.clone(), Style::new().fg(Color::Green)),
                Some(Err(e)) => (e.clone(), Style::new().fg(Color::Red)),
                None => ("checking…".to_string(), Style::new().dim()),
            };
            lines.push(Line::from(vec![Span::raw(format!(" {:<19}", "copy check")), Span::styled(txt, style)]));
        }
        let dispatcher = if self.daemon_on { "on: ToDo tasks start by themselves" } else { "off: ToDo tasks wait for s (D turns it on)" };
        lines.push(Line::from(vec![Span::raw(format!(" {:<19}", "dispatcher")), Span::raw(dispatcher)]));
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Conventions (tests, linter, commit rules) and delivery steps live in", dim));
        lines.push(Line::styled(format!(" {}", p.card.path.display()), dim));
        lines.push(Line::styled(" Edit that file, or ask the main session to.", dim));
        f.render_widget(Paragraph::new(lines).block(block), r);
    }

    fn tab_bar(&self) -> Line<'static> {
        let mut spans = vec![Span::raw(" ")];
        for (i, t) in TABS.iter().enumerate() {
            let st = if i == self.settings_tab { Style::new().reversed().bold() } else { Style::new().dim() };
            spans.push(Span::styled(format!(" {t} "), st));
            spans.push(Span::raw("   "));
        }
        Line::from(spans)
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
                Span::raw(": turn it on in General, or press space / enter here"),
            ]));
            return lines;
        }
        lines.push(Line::styled(format!(" {:<12}{:<14}{:<14}", "risk", "lead model", "lead effort"), Style::new().bold()));
        for (r, name) in RISK_ROWS.iter().enumerate() {
            let mut spans = vec![Span::raw(format!(" {name:<12}"))];
            for c in 0..2 {
                let (key, _) = auto_cell(r, c);
                let raw = p.card.front.get(&key).unwrap_or_default();
                let def = crate::auto::cell_default(&key);
                let v = if raw.is_empty() {
                    def.map(String::from).unwrap_or_else(|| if c == 1 { "default".into() } else { String::new() })
                } else {
                    raw
                };
                let changed = def.is_some_and(|d| d != v);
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
