// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

//! The general settings screen (`S`): config.yml, all projects. Tabs: General, Tools (the tools
//! screen on top), Accounts.

use super::*;
use tf_core::settings::{self, Kind, Spec};

pub(super) const TABS: &[&str] = &["General", "Tools", "Accounts"];
pub(super) const ACCT_TAB: usize = 2;
const STRATEGIES: &[&str] = &["first", "others", "even"];

/// The rows of the General tab: every general and override key but the account list (its own tab).
pub(super) fn rows() -> Vec<&'static Spec> {
    settings::keys_for(false).filter(|s| s.kind != Kind::Accounts).collect()
}

/// A stored list without its brackets, as the input box shows it.
fn unbracket(v: &str) -> &str {
    v.trim_start_matches('[').trim_end_matches(']')
}

impl App {
    pub(super) fn open_general(&mut self) {
        self.gen_tab = 0;
        self.acct_sel = 0;
        self.set_general(0);
    }

    /// Switches the tab: 0 General, 1 Tools (its own screen on top), 2 Accounts.
    pub(super) fn general_tab_go(&mut self, tab: usize) {
        if tab == 1 {
            self.gen_tab = 0;
            self.open_tools(true);
        } else {
            self.gen_tab = tab;
        }
    }

    pub(super) fn general_key(&mut self, k: KeyEvent) {
        let Some(row) = self.general() else { return };
        self.load_config();
        match k.code {
            KeyCode::Tab => return self.general_tab_go((self.gen_tab + 1) % TABS.len()),
            KeyCode::BackTab => return self.general_tab_go((self.gen_tab + TABS.len() - 1) % TABS.len()),
            KeyCode::Char('g') => return self.general_tab_go(0),
            KeyCode::Char('t') => return self.general_tab_go(1),
            KeyCode::Char('v') => return self.general_tab_go(ACCT_TAB),
            KeyCode::Char('S') => return self.close_overlay(OverlayKind::General),
            _ => {}
        }
        if self.gen_tab == ACCT_TAB {
            return self.accounts_key(k);
        }
        let rows = rows();
        let n = rows.len();
        let row = row.min(n - 1);
        let s = rows[row];
        let d = match k.code {
            KeyCode::Esc | KeyCode::Char('q') => return self.close_overlay(OverlayKind::General),
            KeyCode::Up | KeyCode::Char('k') => return self.set_general((row + n - 1) % n),
            KeyCode::Down | KeyCode::Char('j') => return self.set_general((row + 1) % n),
            KeyCode::Left | KeyCode::Char('h') => -1,
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => 1,
            KeyCode::Enter => 1,
            KeyCode::Char('x') => 0,
            _ => return,
        };
        if let Some(why) = settings::read_only(s, &self.io.config) {
            return self.flash(format!("{} is read-only: {why}", s.key), true);
        }
        if d == 0 {
            return self.save_general(s.key, None);
        }
        if is_typed(s.key) {
            if k.code == KeyCode::Enter {
                self.ask_setting(true, s.key);
            }
            return;
        }
        let cur = settings::effective(s.key, None, &self.io.config).value.unwrap_or_default();
        let c = choices(s.key);
        let i = c.iter().position(|v| *v == cur).map_or(0, |i| (i as i32 + d).rem_euclid(c.len() as i32) as usize);
        self.save_general(s.key, Some(c[i]));
    }

    /// The configured value of a key on one of the two screens ("" = unset).
    fn screen_value(&self, general: bool, key: &str) -> String {
        let front = if general { None } else { self.spaces.get(self.cur).map(|s| &s.project.card.front) };
        settings::effective(key, front, &self.io.config).value.unwrap_or_default()
    }

    /// Opens the input of a typed setting, prefilled unless the value holds a secret.
    pub(super) fn ask_setting(&mut self, general: bool, key: &'static str) {
        let Some(s) = settings::find(key) else { return };
        let cur = self.screen_value(general, key);
        let hidden = settings::mask(&cur) != cur;
        let note = if hidden { " — the current value is hidden, type a new one" } else { "" };
        let mut inp = Input::new(InputKind::Setting(general, key), format!("{key}: {}{note}", s.kind.allowed()));
        if !hidden {
            inp.set(unbracket(&cur).to_string());
        }
        self.show_input(inp);
    }

    /// A typed setting was entered: checked by the core rules, then written.
    pub(super) fn setting_text(&mut self, general: bool, key: &'static str, text: &str) {
        self.load_config();
        let Some(s) = settings::find(key) else { return };
        let cur = self.screen_value(general, key);
        // enter on the prefilled value changes nothing: an inherited value stays inherited
        if !text.is_empty() && text == unbracket(&cur) {
            return;
        }
        // an empty box empties a list; over a hidden value it changes nothing
        if text.is_empty() && (!s.kind.is_list() || settings::mask(&cur) != cur) {
            return self.flash(format!("{key}: nothing entered (x removes the setting)"), false);
        }
        match settings::validate(key, text) {
            Ok(v) if general => self.save_general(key, Some(&v)),
            Ok(v) => self.save_project(key, Some(&v)),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// Writes (None: removes) one key of config.yml; other keys and comments stay.
    pub(super) fn save_general(&mut self, key: &str, value: Option<&str>) {
        let old = match self.read_config() {
            Ok(t) => t,
            Err(e) => return self.flash(format!("config.yml: {e}"), true),
        };
        let new = match value {
            Some(v) => match settings::general_set(&old, key, v) {
                Ok(t) => t,
                Err(e) => return self.flash(format!("{e:#}"), true),
            },
            None => settings::config_set(&old, key, None),
        };
        if new == old {
            return;
        }
        match store::write_private(&crate::stats::config_path(), new.as_bytes()) {
            Ok(()) => {
                self.io.config = new;
                self.accounts = crate::accounts::load();
                match value {
                    Some(v) => self.flash(format!("all projects: {key} = {}", settings::mask(v)), false),
                    None => self.flash(format!("all projects: {key} removed from config.yml"), false),
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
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
    fn accounts_key(&mut self, k: KeyEvent) {
        let (mut accs, mut strat) = self.accounts.clone();
        let n = accs.len() + 2;
        let r = self.acct_sel.min(n - 1);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.gen_tab = 0,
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

    pub(super) fn draw_general(&self, f: &mut Frame, area: Rect) {
        let Some(row) = self.general() else { return };
        let rows = rows();
        let w = area.width.saturating_sub(4).min(100);
        let h = (rows.len() as u16 + 10).min(area.height);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 3);
        self.settings_rect.set(r);
        let block =
            popup_block("General settings: all projects".into(), " ↑↓ row · ←→ change · enter type · x unset · tab tabs · esc close ");
        let header = vec![tab_bar(TABS, self.gen_tab), Line::raw("")];
        if self.gen_tab == ACCT_TAB {
            let (lines, sel, last) = self.accounts_lines(w.saturating_sub(2) as usize);
            return draw_popup(f, r, block, header, lines, sel, last);
        }
        let row = row.min(rows.len() - 1);
        let mut lines = vec![];
        for (i, s) in rows.iter().enumerate() {
            let e = settings::effective(s.key, None, &self.io.config);
            let help = match settings::read_only(s, &self.io.config) {
                Some(why) => format!("read-only: {why}"),
                None => s.help.to_string(),
            };
            let value = settings::display_value(s, &e);
            lines.push(setting_line(s.key, &value, Some(e.source.label()), &help, i == row, w.saturating_sub(2) as usize));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Saved in config.yml. A project can override the first keys (e on the project).", Style::new().dim()));
        draw_popup(f, r, block, header, lines, row, row == rows.len() - 1);
    }

    /// Lines of the Accounts tab, the selected line and whether it is the last row. Tokens are
    /// never shown.
    fn accounts_lines(&self, width: usize) -> (Vec<Line<'static>>, usize, bool) {
        // what is left of a row after the label (9), name (16), kind (11) and `chrome: yes` (11)
        let dir_w = width.saturating_sub(47).clamp(10, 40);
        let dim = Style::new().dim();
        let (accs, strat) = &self.accounts;
        let r = self.acct_sel.min(accs.len() + 1);
        let mut lines = vec![
            Line::styled(" tf spreads runs over these Claude accounts. `tf help accounts` says how to set one up.", dim),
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
                "token: set".to_string()
            } else if a.config_dir.is_empty() {
                "(default)".to_string()
            } else {
                settings::mask(&a.config_dir)
            };
            let line = format!(
                " {:<8}{:<16}{:<11}{:<dir_w$}chrome: {}",
                "account",
                clip(&settings::mask(&a.name), 15),
                a.kind(),
                clip(&dir, dir_w - 1),
                if a.can_chrome() { "yes" } else { "no" }
            );
            lines.push(if r == i + 1 { Line::styled(line, Style::new().reversed()) } else { Line::raw(line) });
        }
        let add = " + add an account (n)";
        lines.push(if r == accs.len() + 1 { Line::styled(add, Style::new().reversed()) } else { Line::raw(add) });
        lines.push(Line::raw(""));
        lines.push(Line::styled(" ↑↓ row · ←→ change · enter edit · n new · x remove · c chrome · esc back", dim));
        (lines, 2 + r, r == accs.len() + 1)
    }
}
