//! The spaces panel: projects in the groups favorites / projects / archived, what is drawn and
//! clicked there, moving between projects, and the read-only guard of an archived project.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Group {
    Favorites,
    Projects,
    Archived,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Favorites => "FAVORITES",
            Group::Projects => "PROJECTS",
            Group::Archived => "ARCHIVED",
        }
    }
}

/// Which groups are open; saved in the tf home (`tui-groups`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Groups {
    favorites: bool,
    projects: bool,
    archived: bool,
}

impl Default for Groups {
    fn default() -> Groups {
        Groups { favorites: true, projects: true, archived: false }
    }
}

impl Groups {
    pub fn is_open(&self, g: Group) -> bool {
        match g {
            Group::Favorites => self.favorites,
            Group::Projects => self.projects,
            Group::Archived => self.archived,
        }
    }

    fn flag(&mut self, g: Group) -> &mut bool {
        match g {
            Group::Favorites => &mut self.favorites,
            Group::Projects => &mut self.projects,
            Group::Archived => &mut self.archived,
        }
    }

    pub fn toggle(&mut self, g: Group) {
        let f = self.flag(g);
        *f = !*f;
    }

    pub fn parse(s: &str) -> Groups {
        let mut z = Groups::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')) {
            let g = match k.trim() {
                "favorites" => Group::Favorites,
                "projects" => Group::Projects,
                "archived" => Group::Archived,
                _ => continue,
            };
            match v.trim() {
                "open" => *z.flag(g) = true,
                "closed" => *z.flag(g) = false,
                _ => {}
            }
        }
        z
    }

    pub fn render(&self) -> String {
        [Group::Favorites, Group::Projects, Group::Archived]
            .iter()
            .map(|g| format!("{}={}\n", g.title().to_lowercase(), if self.is_open(*g) { "open" } else { "closed" }))
            .collect()
    }

    pub fn load(path: &std::path::Path) -> Groups {
        fs::read_to_string(path).map(|s| Groups::parse(&s)).unwrap_or_default()
    }
}

pub(super) fn groups_path() -> std::path::PathBuf {
    store::home().join("tui-groups")
}

pub(super) fn is_favorite(p: &Project) -> bool {
    p.card.front.get("favorite").is_some_and(|v| v.trim() == "on")
}

pub(super) fn is_archived(p: &Project) -> bool {
    p.archived().is_some()
}

/// Archived wins over favorite.
fn group_of(p: &Project) -> Group {
    if is_archived(p) {
        Group::Archived
    } else if is_favorite(p) {
        Group::Favorites
    } else {
        Group::Projects
    }
}

/// One row of the spaces panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SpaceRow {
    Header {
        group: Group,
        open: bool,
        count: usize,
        /// sums over the projects of the group
        waiting: usize,
        unseen: usize,
        running: usize,
    },
    /// index into `spaces`
    Project(usize),
    /// below the current project of a closed group: how many others it hides
    More { group: Group, hidden: usize },
}

/// Is there anything to group? Without favorites and archived projects the panel is a plain list.
fn grouped(spaces: &[Space]) -> bool {
    spaces.iter().any(|s| group_of(&s.project) != Group::Projects)
}

/// The rows of the panel. A closed group still shows the current project, and says how many it hides.
pub(super) fn panel_rows(spaces: &[Space], groups: &Groups, cur: usize) -> Vec<SpaceRow> {
    if !grouped(spaces) {
        return (0..spaces.len()).map(SpaceRow::Project).collect();
    }
    let mut rows = vec![];
    for group in [Group::Favorites, Group::Projects, Group::Archived] {
        let members: Vec<usize> = (0..spaces.len()).filter(|&i| group_of(&spaces[i].project) == group).collect();
        if members.is_empty() {
            continue;
        }
        let sum = |f: fn(&Space) -> usize| members.iter().map(|&i| f(&spaces[i])).sum::<usize>();
        let open = groups.is_open(group);
        rows.push(SpaceRow::Header {
            group,
            open,
            count: members.len(),
            waiting: sum(|s| s.waiting),
            unseen: sum(|s| s.unseen),
            running: sum(|s| s.running),
        });
        let (count, has_cur) = (members.len(), members.contains(&cur));
        rows.extend(members.into_iter().filter(|&i| open || i == cur).map(SpaceRow::Project));
        if !open && has_cur && count > 1 {
            rows.push(SpaceRow::More { group, hidden: count - 1 });
        }
    }
    rows
}

/// columns a project row is indented by under its group header
const INDENT: usize = 2;

/// A project row of the panel, indented when the panel has group headers.
pub(super) fn project_line(s: &Space, cur: bool, live: bool, w: usize, indent: bool) -> Line<'static> {
    let by = if indent { INDENT } else { 0 };
    let mut line = space_line(s, cur, live, w.saturating_sub(by));
    if indent {
        line.spans.insert(0, Span::raw(" ".repeat(by)));
    }
    line
}

/// `… 12 more`, under the current project of a closed group.
fn more_line(hidden: usize) -> Line<'static> {
    // under the project name: the indent and the row's marker column
    Line::styled(format!("{}… {hidden} more", " ".repeat(INDENT + 2)), Style::new().fg(Color::DarkGray))
}

/// `▾ FAVORITES (2)`; a closed header also says what waits and runs inside.
#[deny(clippy::disallowed_methods)]
fn header_line(row: &SpaceRow, w: usize) -> Line<'static> {
    let SpaceRow::Header { group, open, count, waiting, unseen, running } = *row else { return Line::default() };
    let head = Style::new().fg(Color::DarkGray).bold();
    let title = format!("{} {} ({count})", if open { "▾" } else { "▸" }, group.title());
    if open {
        return Line::from(Span::styled(title, head));
    }
    let leads = if running > 0 { format!(" w:{running}") } else { String::new() };
    let dot = if unseen > 0 { "● " } else { "" };
    let n = if waiting > 0 { waiting.to_string() } else { String::new() };
    let right = dot.chars().count() + n.len() + SPACE_BTN;
    let title: String = title.chars().take(w.saturating_sub(leads.len() + right).max(1)).collect();
    let pad = w.saturating_sub(title.chars().count() + leads.len() + right);
    let yellow = if unseen > 0 { Style::new().fg(Color::Yellow).bold() } else { Style::new().fg(Color::Yellow) };
    Line::from(vec![
        Span::styled(title, head),
        Span::styled(leads, Style::new().fg(Color::Green)),
        Span::raw(" ".repeat(pad)),
        Span::styled(dot, yellow),
        Span::styled(n, yellow),
    ])
}

/// Keys that only look: the ones an archived project accepts. Everything else is refused.
fn read_only_key(k: &KeyEvent) -> bool {
    use KeyCode::{BackTab, Char, Down, End, Enter, Esc, Home, PageDown, PageUp, Tab, Up};
    !k.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(
            k.code,
            Up | Down
                | Home
                | End
                | Tab
                | BackTab
                | Enter
                | PageUp
                | PageDown
                | Esc
                | Char(
                    'q' | '?' | 'U' | 'j' | 'k' | 'J' | 'K' | ' ' | 'l' | 'b' | 'd' | 'i' | 'o' | 'D' | 'S' | 'g' | 'f' | '/' | '1'..='9'
                )
        )
}

impl App {
    pub(super) fn space_rows(&self) -> Vec<SpaceRow> {
        panel_rows(&self.spaces, &self.groups, self.cur)
    }

    pub(super) fn toggle_group(&mut self, g: Group) {
        self.groups.toggle(g);
        if let Some(p) = &self.groups_path {
            let _ = store::write_atomic(p, &self.groups.render());
        }
    }

    /// The first key of `g f` / `g p` / `g a`.
    pub(super) fn start_group_key(&mut self) {
        self.pending_g = true;
        self.flash("g: f favorites · p projects · a archived (any other key cancels)", false);
    }

    pub(super) fn group_key(&mut self, k: KeyEvent) {
        self.msg = None;
        let g = match k.code {
            KeyCode::Char('f') => Group::Favorites,
            KeyCode::Char('p') => Group::Projects,
            KeyCode::Char('a') => Group::Archived,
            _ => return,
        };
        if grouped(&self.spaces) && self.spaces.iter().any(|s| group_of(&s.project) == g) {
            self.toggle_group(g);
        } else {
            self.flash(format!("no {} group to open or close", g.title().to_lowercase()), false);
        }
    }

    /// `F`: marks or unmarks the current project as a favorite.
    pub(super) fn toggle_favorite(&mut self) {
        let Some(s) = self.spaces.get(self.cur) else { return self.no_project() };
        let (name, on) = (s.project.name.clone(), is_favorite(&s.project));
        self.save_project("favorite", (!on).then_some("on"));
        if !self.msg.as_ref().is_some_and(|m| m.1) {
            let what = if on { "removed from favorites" } else { "added to favorites" };
            self.flash(format!("{name}: {what}"), false);
        }
    }

    /// The project rows of the open groups: panel position and index into `spaces`.
    fn reachable(&self, rows: &[SpaceRow]) -> Vec<(usize, usize)> {
        let plain = !grouped(&self.spaces);
        rows.iter()
            .enumerate()
            .filter_map(|(pos, r)| match r {
                SpaceRow::Project(i) if plain || self.groups.is_open(group_of(&self.spaces[*i].project)) => Some((pos, *i)),
                _ => None,
            })
            .collect()
    }

    /// Tab (`forward`) / shift+Tab: the next project of an open group, by panel position.
    pub(super) fn tab_project(&mut self, forward: bool) {
        let rows = self.space_rows();
        let list = self.reachable(&rows);
        let at = rows.iter().position(|r| *r == SpaceRow::Project(self.cur)).unwrap_or(0);
        let next =
            if forward { list.iter().find(|x| x.0 > at).or(list.first()) } else { list.iter().rev().find(|x| x.0 < at).or(list.last()) };
        if let Some(&(_, i)) = next {
            self.switch_project(i);
        }
    }

    /// Keys 1–9: the Nth project row of the open groups.
    pub(super) fn nth_project(&mut self, n: usize) {
        let rows = self.space_rows();
        if let Some(&(_, i)) = self.reachable(&rows).get(n) {
            self.switch_project(i);
        }
    }

    /// The name of the current project when it is archived.
    pub(super) fn cur_archived(&self) -> Option<String> {
        self.spaces.get(self.cur).filter(|s| is_archived(&s.project)).map(|s| s.project.name.clone())
    }

    /// Flashes why nothing happens when the current project is archived; true then.
    pub(super) fn refuse_archived(&mut self) -> bool {
        // also asks the disk: it may have been archived since the last refresh
        let on_disk = || {
            let s = self.spaces.get(self.cur)?;
            let card = store::read_project_card(&s.project).ok()?;
            card.front.get("archived").filter(|d| !d.is_empty()).map(|_| s.project.name.clone())
        };
        let Some(name) = self.cur_archived().or_else(on_disk) else { return false };
        self.flash_archived(&name);
        true
    }

    pub(super) fn flash_archived(&mut self, name: &str) {
        self.flash(format!("project {name} is archived: bring it back with `tf project restore {name}`"), true);
    }

    /// The central guard: refuses any key that is not read-only on an archived project.
    pub(super) fn refuse_archived_key(&mut self, k: &KeyEvent) -> bool {
        !read_only_key(k) && self.refuse_archived()
    }

    /// The current project was archived while selected: drop what could still act on it.
    pub(super) fn drop_archived(&mut self, name: &str) {
        if self.sess.as_ref().is_some_and(|a| a.project == name) {
            self.hide_session();
            self.view = View::Empty;
        }
        self.last_sess.remove(name);
        self.sel_sess = None;
        for k in [OverlayKind::Input, OverlayKind::Form, OverlayKind::Settings, OverlayKind::Tools, OverlayKind::Folder] {
            self.close_overlay(k);
        }
        if self.picker_mut().is_some_and(|p| p.change.as_deref() == Some(name)) {
            self.close_overlay(OverlayKind::Picker);
        }
    }

    #[deny(clippy::disallowed_methods)]
    pub(super) fn draw_spaces(&mut self, f: &mut Frame, area: Rect) {
        let d = if self.daemon_on {
            Span::styled(" dispatcher on ", Style::new().fg(Color::Green))
        } else {
            Span::styled(" dispatcher off ", Style::new().fg(Color::Red))
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(Line::from(vec![Span::raw(" spaces "), Span::styled(ADD_BTN, Style::new().fg(Color::Green).bold()), Span::raw(" ")]))
            .title_top(Line::from(d).right_aligned());
        let w = area.width.saturating_sub(2) as usize;
        let rows = self.space_rows();
        let indent = grouped(&self.spaces);
        let lines: Vec<Line> = if self.spaces.is_empty() {
            vec![Line::from("no projects: press i or click [+]").dim()]
        } else {
            rows.iter()
                .map(|r| match *r {
                    SpaceRow::Project(i) => {
                        let s = &self.spaces[i];
                        project_line(s, i == self.cur, self.live.iter().any(|l| l.project == s.project.name), w, indent)
                    }
                    SpaceRow::More { hidden, .. } => more_line(hidden),
                    SpaceRow::Header { .. } => header_line(r, w),
                })
                .collect()
        };
        let h = area.height.saturating_sub(2) as usize;
        let mut off = self.spaces_off.min(lines.len().saturating_sub(h));
        // the window follows the current project only when it moved or the pane changed, so the
        // wheel can look anywhere
        let pos = rows.iter().position(|r| *r == SpaceRow::Project(self.cur)).unwrap_or(0);
        let more = matches!(rows.get(pos + 1), Some(SpaceRow::More { .. }));
        if self.spaces_snap != Some((pos, h, more)) && h > 0 {
            // the "… N more" row under the current project comes into view with it
            if more {
                off = spaces_window(pos + 1, off, lines.len(), h);
            }
            off = spaces_window(pos, off, lines.len(), h);
            if off == pos && pos > 0 && h > 1 && matches!(rows[pos - 1], SpaceRow::Header { .. }) {
                off -= 1;
            }
            self.spaces_snap = Some((pos, h, more));
        }
        self.spaces_off = off;
        let (above, below) = (off, lines.len().saturating_sub(off + h));
        if above > 0 {
            block = block.title_bottom(Line::styled(format!(" ↑ {above} more "), Style::new().fg(Color::DarkGray)));
        }
        if below > 0 {
            block = block.title_bottom(Line::styled(format!(" ↓ {below} more "), Style::new().fg(Color::DarkGray)).right_aligned());
        }
        let lines: Vec<Line> = lines.into_iter().skip(off).take(h).collect();
        f.render_widget(Paragraph::new(lines).block(block), area);
    }
}
