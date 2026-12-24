// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

//! The tools screen (t in settings): which built-in tools and whether skills each role gets. For one
//! project (PROJECT.md, on top of `e`) or the general default (config.yml, on top of `S`).

use super::*;
use crate::{stats, tools};
use std::collections::BTreeMap;
use tf_core::front::Front;
use tf_core::settings::{self, Source};

/// Columns: the key prefix of the setting and the role name in the stats records.
pub(super) const ROLES: [(&str, &str); 3] = [("lead", "lead"), ("worker", "tf-worker"), ("reviewer", "tf-reviewer")];
/// Fallback list when no run log has an init event yet.
const DEFAULT_TOOLS: &[&str] = &["Agent", "Bash", "Edit", "Glob", "Grep", "NotebookEdit", "Read", "WebFetch", "WebSearch", "Write"];
const STATS_DAYS: i64 = 30;

type Counts = BTreeMap<String, BTreeMap<String, u64>>;

pub(super) struct ToolsView {
    /// the general default (config.yml), not one project
    pub general: bool,
    pub row: usize,
    pub col: usize,
    /// built-in tool names; the skills row follows them
    pub items: Vec<String>,
    pub skills_known: usize,
    pub calls: Counts,
    pub req: Counts,
    pub have_stats: bool,
}

impl ToolsView {
    pub fn rows(&self) -> usize {
        self.items.len() + 1
    }
    pub fn is_skills(&self, row: usize) -> bool {
        row == self.items.len()
    }
    /// The tool name stats use for a row: skills are called through `Skill`.
    fn stat_name(&self, row: usize) -> &str {
        if self.is_skills(row) {
            "Skill"
        } else {
            &self.items[row]
        }
    }
    pub fn calls_of(&self, role: usize, row: usize) -> u64 {
        self.calls.get(ROLES[role].1).and_then(|m| m.get(self.stat_name(row))).copied().unwrap_or(0)
    }
    pub fn req_of(&self, role: usize, row: usize) -> u64 {
        let m = self.req.get(ROLES[role].1);
        let n = |k: &str| m.and_then(|m| m.get(k)).copied().unwrap_or(0);
        if self.is_skills(row) {
            n("Skill") + n("skills")
        } else {
            n(&self.items[row])
        }
    }
    pub fn total_calls(&self, row: usize) -> u64 {
        self.calls.values().map(|m| m.get(self.stat_name(row)).copied().unwrap_or(0)).sum::<u64>()
    }
    pub fn total_req(&self, row: usize) -> u64 {
        (0..ROLES.len()).map(|r| self.req_of(r, row)).sum()
    }
    /// The key a cell is stored in.
    fn key_of(&self, role: usize, row: usize) -> String {
        format!("{}_{}", ROLES[role].0, if self.is_skills(row) { "skills" } else { "tools_off" })
    }
}

/// Is `row` turned off for `role` (a ROLES index) in these settings?
fn is_off(off: &tools::RoleOff, view: &ToolsView, row: usize) -> bool {
    if view.is_skills(row) {
        !off.skills_on
    } else {
        off.tools.contains(&view.items[row])
    }
}

/// The effective lists of a role: with the project's lines, or the general default only.
fn role_off(front: Option<&Front>, config: &str, role: &str) -> tools::RoleOff {
    tools::resolve_with(front.unwrap_or(&Front::default()), role, &|k| settings::config_value(config, k))
}

/// Every (role, row) cell to turn off by `u`: nothing called in the last 30 days by any role and
/// nothing requested; never the lead's essential tools.
pub(super) fn unused_cells(view: &ToolsView) -> Vec<(usize, usize)> {
    let mut v = vec![];
    for row in 0..view.rows() {
        if view.total_calls(row) > 0 || view.total_req(row) > 0 {
            continue;
        }
        for role in 0..ROLES.len() {
            if role == 0 && !view.is_skills(row) && tools::LEAD_PROTECTED.contains(&view.items[row].as_str()) {
                continue;
            }
            v.push((role, row));
        }
    }
    v
}

impl App {
    pub(super) fn open_tools(&mut self, general: bool) {
        // the general screen judges by the runs of every project
        let projects: Vec<&Project> = if general {
            self.spaces.iter().map(|s| &s.project).filter(|p| !is_archived(p)).collect()
        } else {
            self.spaces.get(self.cur).map(|s| &s.project).into_iter().collect()
        };
        if !general && projects.is_empty() {
            return;
        }
        let mut items: Vec<String> = DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect();
        let (mut calls, mut req, mut have_stats, mut skills_known) = (Counts::new(), Counts::new(), false, 0);
        for p in projects {
            // only tools that exist (init events of any run, plus the built-in defaults); names seen
            // only in tool_use events (e.g. a model calling a non-existent 'bash') are not rows
            let (known, skills) = tools::known_items(&p.runs_dir());
            items.extend(known.into_iter().filter(|t| !t.starts_with("mcp__")));
            items.extend(tools::known_tools_all(&p.runs_dir()).into_iter().filter(|t| !t.starts_with("mcp__")));
            skills_known = skills_known.max(skills.len());
            let (c, r, have) = stats::usage(p, STATS_DAYS);
            have_stats |= have;
            for (from, to) in [(c, &mut calls), (r, &mut req)] {
                for (role, m) in from {
                    for (k, n) in m {
                        *to.entry(role.clone()).or_default().entry(k).or_insert(0) += n;
                    }
                }
            }
        }
        items.sort();
        items.dedup();
        self.show_tools(ToolsView { general, row: 0, col: 0, items, skills_known, calls, req, have_stats });
    }

    pub(super) fn tools_key(&mut self, k: KeyEvent) {
        self.load_config();
        let Some(v) = self.tools_mut() else { return };
        let (n, row, col) = (v.rows(), v.row, v.col);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('t') => self.close_overlay(OverlayKind::Tools),
            KeyCode::Up | KeyCode::Char('k') => v.row = (row + n - 1) % n,
            KeyCode::Down | KeyCode::Char('j') => v.row = (row + 1) % n,
            KeyCode::Left | KeyCode::Char('h') => v.col = (col + ROLES.len() - 1) % ROLES.len(),
            KeyCode::Right | KeyCode::Char('l') => v.col = (col + 1) % ROLES.len(),
            KeyCode::Char(' ') | KeyCode::Enter => self.tools_toggle(),
            KeyCode::Char('x') => self.tools_reset(),
            KeyCode::Char('u') => {
                if !v.have_stats {
                    self.flash("no tool stats for the last 30 days yet: nothing to judge by", true);
                } else if unused_cells(v).is_empty() {
                    self.flash("nothing unused: every tool was called in the last 30 days", false);
                } else {
                    let k = unused_cells(v).len();
                    self.open_input(
                        InputKind::Confirm(String::new(), Action::ToolsUnused),
                        format!("Turn off {k} unused cells (0 calls in 30 days, all roles; lead keeps its essential tools)? (y / esc)"),
                    );
                }
            }
            _ => {}
        }
    }

    /// The project's front, or None on the general screen.
    fn tools_front(&self, v: &ToolsView) -> Option<&Front> {
        if v.general {
            None
        } else {
            self.spaces.get(self.cur).map(|s| &s.project.card.front)
        }
    }

    fn tools_toggle(&mut self) {
        let Some(v) = self.tools() else { return };
        let (role, row) = (v.col, v.row);
        let off = role_off(self.tools_front(v), &self.io.config, ROLES[role].0);
        let to_off = !is_off(&off, v, row);
        if to_off && role == 0 && !v.is_skills(row) && tools::LEAD_PROTECTED.contains(&v.items[row].as_str()) {
            self.flash(format!("{}: the lead needs it, it stays on", v.items[row]), true);
            return;
        }
        self.tools_apply(&[(role, row)], to_off);
    }

    /// `x`: removes the line of the selected cell's key, back to the default below it.
    fn tools_reset(&mut self) {
        let Some(v) = self.tools() else { return };
        let (key, general) = (v.key_of(v.col, v.row), v.general);
        if general {
            self.save_general(&key, None);
        } else {
            self.reset_project(&key);
        }
    }

    pub(super) fn tools_off_unused(&mut self) {
        self.load_config();
        let Some(v) = self.tools() else { return };
        let cells = unused_cells(v);
        self.tools_apply(&cells, true);
    }

    /// Sets the cells off or on, starting from the effective lists, and writes only the keys that
    /// change (the project's lines, or config.yml).
    fn tools_apply(&mut self, cells: &[(usize, usize)], to_off: bool) {
        let Some(v) = self.tools() else { return };
        let general = v.general;
        let mut writes: Vec<(String, String)> = vec![];
        // all roles are read before anything is written: the reviewer follows the worker
        for (ri, (role, _)) in ROLES.iter().enumerate() {
            if !cells.iter().any(|c| c.0 == ri) {
                continue;
            }
            let before = role_off(self.tools_front(v), &self.io.config, role);
            let mut off = before.clone();
            // names that aren't real tools are dropped whenever a project's list is saved
            if !general {
                off.tools.retain(|t| v.items.contains(t));
            }
            for &(_, row) in cells.iter().filter(|c| c.0 == ri) {
                if v.is_skills(row) {
                    off.skills_on = !to_off;
                } else {
                    let name = &v.items[row];
                    off.tools.retain(|t| t != name);
                    if to_off {
                        off.tools.push(name.clone());
                    }
                }
            }
            if off.tools != before.tools {
                writes.push((format!("{role}_tools_off"), off.tools.join(", ")));
            }
            if off.skills_on != before.skills_on {
                writes.push((format!("{role}_skills"), if off.skills_on { "on" } else { "off" }.into()));
            }
        }
        if writes.is_empty() {
            return;
        }
        if general {
            for (key, value) in writes {
                // an empty value reads as unset (the reviewer would follow the worker again)
                let value = if value.is_empty() { "[]".into() } else { value };
                self.save_general(&key, Some(&value));
            }
            return;
        }
        let Some(sp) = self.spaces.get_mut(self.cur) else { return };
        // the loaded card is a copy from the last refresh: edit what is on disk now
        let mut card = match store::read_project_card(&sp.project) {
            Ok(c) => c,
            Err(e) => return self.flash(format!("{e:#}"), true),
        };
        for (key, value) in &writes {
            card.front.set_raw(key, value);
        }
        let r = store::write_atomic(&card.path, &card.render());
        sp.project.card = card;
        let name = sp.project.name.clone();
        match r {
            Ok(()) => self.flash(format!("{name}: tools saved to PROJECT.md"), false),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn draw_tools(&self, f: &mut Frame, area: Rect) {
        let Some(v) = self.tools() else { return };
        let title = match self.spaces.get(self.cur) {
            _ if v.general => "General settings: all projects · Tools".to_string(),
            Some(sp) => format!("{}: project tools (this project only)", sp.project.name),
            None => return,
        };
        let front = self.tools_front(v);
        let w = area.width.saturating_sub(4).min(96);
        let h = (v.rows() as u16 + 16).min(area.height);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 3);
        let block = popup_block(title, " ↑↓←→ move · space on/off · x reset · u unused off · esc back ");
        let dim = Style::new().dim();
        let offs: Vec<tools::RoleOff> = ROLES.iter().map(|(role, _)| role_off(front, &self.io.config, role)).collect();
        let mut header = vec![Line::from(vec![
            Span::styled(format!(" {:<22}", ""), dim),
            Span::styled(format!("{:<18}{:<18}{:<18}", "lead", "worker", "reviewer"), Style::new().bold()),
            Span::styled("calls 30d / requested", dim),
        ])];
        for (label, what) in [("tools from", "tools_off"), ("skills from", "skills")] {
            let mut spans = vec![Span::styled(format!(" {label:<22}"), dim)];
            for (role, _) in ROLES {
                let e = settings::effective(&format!("{role}_{what}"), front, &self.io.config);
                let mut src = e.source.label().to_string();
                if e.via.is_some() {
                    src.push_str(" (worker)");
                }
                let color = if e.source == Source::Project { Color::Yellow } else { Color::Cyan };
                spans.push(Span::styled(format!("{src:<18}"), Style::new().fg(color)));
            }
            header.push(Line::from(spans));
        }
        let cell = |row: usize| -> Vec<Span<'static>> {
            let mut out = vec![];
            for (role, role_off) in offs.iter().enumerate() {
                let off = is_off(role_off, v, row);
                let prot = role == 0 && !v.is_skills(row) && tools::LEAD_PROTECTED.contains(&v.items[row].as_str());
                let txt = format!("{}{}", if off { "off" } else { "on" }, if prot { " *" } else { "" });
                let calls = v.calls_of(role, row);
                let req = v.req_of(role, row);
                let mark = if req > 0 { format!(" ?{req}") } else { String::new() };
                let body = format!("{txt}{mark} ({calls})");
                let mut st = if off { Style::new().fg(Color::Red) } else { Style::new().fg(Color::Green) };
                if req > 0 {
                    st = st.bold().underlined();
                }
                if row == v.row && role == v.col {
                    st = st.reversed();
                }
                out.push(Span::styled(format!("{body:<17}"), st));
                out.push(Span::raw(" "));
            }
            out
        };
        let mut lines = vec![Line::styled(" Built-in", dim)];
        for (i, name) in v.items.iter().enumerate() {
            let mut spans = vec![Span::raw(format!(" {name:<22}"))];
            spans.extend(cell(i));
            lines.push(Line::from(spans));
        }
        lines.push(Line::styled(format!(" Skills ({} known)", v.skills_known), dim));
        let mut spans = vec![Span::raw(format!(" {:<22}", "skills (all)"))];
        spans.extend(cell(v.items.len()));
        lines.push(Line::from(spans));
        lines.push(Line::raw(""));
        let stats_note =
            if v.have_stats { "counts: calls in the last 30 days" } else { "no stats for the last 30 days yet (counts 0; u is disabled)" };
        lines.push(Line::styled(format!(" (n) = {stats_note}; ?n = the role asked to turn it on n times"), dim));
        lines.push(Line::styled(" * the lead needs it: stays on. Skills are all-or-nothing (claude has no per-skill switch).", dim));
        lines.push(Line::styled(" Worker/reviewer skills off only adds a line to the prompt, they are not removed.", dim));
        lines.push(Line::styled(" Cost per agent start (measured): skills ~6.8k tokens, unused built-in tools ~4.7k.", dim));
        // body: "Built-in" first, "Skills" before the skills row
        let sel = v.row + if v.is_skills(v.row) { 2 } else { 1 };
        draw_popup(f, r, block, header, lines, sel, v.is_skills(v.row));
    }
}
