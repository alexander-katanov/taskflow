use super::*;

// ---------- folder picker ----------

pub(super) enum PickerResult {
    Stay,
    Cancel,
    Chosen(std::path::PathBuf),
}

/// Choose a folder: walk into subfolders and back up, filter by typing.
pub(super) struct Picker {
    pub(super) dir: std::path::PathBuf,
    /// subfolder names of `dir`
    pub(super) entries: Vec<String>,
    pub(super) filter: String,
    /// 0 = "use this folder", then the filtered entries
    pub(super) sel: usize,
    pub(super) list: ListState,
    /// folders that already are projects
    pub(super) known: Vec<std::path::PathBuf>,
    /// `dir` and its entries that hold a .git (probed by load(), not while drawing)
    pub(super) here_git: bool,
    pub(super) git: std::collections::HashSet<String>,
    /// the project whose folder is being changed; None: the new-project flow
    pub(super) change: Option<String>,
}

impl Picker {
    pub(super) fn new(dir: std::path::PathBuf, known: Vec<std::path::PathBuf>) -> Picker {
        let mut p = Picker {
            dir,
            entries: vec![],
            filter: String::new(),
            sel: 0,
            list: ListState::default(),
            known,
            here_git: false,
            git: Default::default(),
            change: None,
        };
        p.load();
        p
    }

    pub(super) fn load(&mut self) {
        let show_hidden = self.filter.starts_with('.');
        let mut v: Vec<String> = fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| show_hidden || !n.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by_key(|n| n.to_lowercase());
        self.here_git = self.dir.join(".git").exists();
        self.git = v.iter().filter(|n| self.dir.join(n.as_str()).join(".git").exists()).cloned().collect();
        self.entries = v;
    }

    pub(super) fn visible(&self) -> Vec<&String> {
        let f = self.filter.to_lowercase();
        self.entries.iter().filter(|n| n.to_lowercase().contains(&f)).collect()
    }

    pub(super) fn go(&mut self, dir: std::path::PathBuf, select: Option<String>) {
        self.dir = dir;
        self.filter.clear();
        self.load();
        // coming back up: keep the folder we came from selected
        self.sel = select.and_then(|s| self.visible().iter().position(|n| **n == s)).map(|i| i + 1).unwrap_or(0);
    }

    pub(super) fn up(&mut self) {
        if let Some(parent) = self.dir.parent().map(|p| p.to_path_buf()) {
            let from = self.dir.file_name().map(|n| n.to_string_lossy().to_string());
            self.go(parent, from);
        }
    }

    pub(super) fn open_selected(&mut self) {
        let vis = self.visible();
        if self.sel >= 1 {
            if let Some(n) = vis.get(self.sel - 1) {
                let d = self.dir.join(n.as_str());
                self.go(d, None);
            }
        }
    }

    pub(super) fn key(&mut self, k: KeyEvent) -> PickerResult {
        let n = self.visible().len();
        match k.code {
            KeyCode::Esc => return PickerResult::Cancel,
            KeyCode::Up => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down => self.sel = (self.sel + 1).min(n),
            KeyCode::Home => self.sel = 0,
            KeyCode::End => self.sel = n,
            KeyCode::PageUp => self.sel = self.sel.saturating_sub(10),
            KeyCode::PageDown => self.sel = (self.sel + 10).min(n),
            KeyCode::Right => self.open_selected(),
            KeyCode::Enter if self.sel == 0 => return PickerResult::Chosen(self.dir.clone()),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Left => self.up(),
            KeyCode::Backspace if self.filter.is_empty() => self.up(),
            KeyCode::Backspace => {
                self.filter.pop();
                self.load();
                self.sel = if self.filter.is_empty() { 0 } else { 1 };
            }
            KeyCode::Char('~') if self.filter.is_empty() => self.go(store::expand_tilde("~"), None),
            KeyCode::Char('/') if self.filter.is_empty() => self.go("/".into(), None),
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.push(c);
                self.load();
                // jump to the first match, so enter opens it
                self.sel = if self.visible().is_empty() { 0 } else { 1 };
            }
            _ => {}
        }
        PickerResult::Stay
    }

    #[deny(clippy::disallowed_methods)] // draw code: no file or process access (clippy.toml)
    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect) {
        let w = area.width.saturating_sub(8).min(90);
        let h = area.height.saturating_sub(4).min(30);
        let r = popup_rect(area, w, h, area.y + (area.height - h) / 2);
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(match &self.change {
                Some(name) => format!(" {name} — choose its new folder "),
                None => " New project — choose its folder ".to_string(),
            })
            .title_bottom(Line::from(" ↑↓ move · → / enter open · ← up · type to filter · ~ home · esc cancel ").dim());
        let inner = block.inner(r);
        f.render_widget(block, r);
        let [head, body] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
        let filter = if self.filter.is_empty() { String::new() } else { format!("   filter: {}▏", self.filter) };
        f.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(self.dir.display().to_string(), Style::new().bold()),
                    Span::styled(filter, Style::new().fg(Color::Yellow)),
                ]),
                Line::raw(""),
            ]),
            head,
        );
        let here_known = self.known.contains(&self.dir);
        let mut items = vec![ListItem::new(Line::from(vec![
            Span::styled("✓ use this folder", Style::new().fg(Color::Green).bold()),
            Span::styled(if here_known { "   (already a project)" } else { "" }, Style::new().fg(Color::DarkGray)),
            Span::styled(if self.here_git { "   git" } else { "" }, Style::new().fg(Color::DarkGray)),
        ]))];
        for n in self.visible() {
            let p = self.dir.join(n.as_str());
            let mut spans = vec![Span::raw(format!("{n}/"))];
            if self.git.contains(n.as_str()) {
                spans.push(Span::styled("  git", Style::new().fg(Color::DarkGray)));
            }
            if self.known.contains(&p) {
                spans.push(Span::styled("  project", Style::new().fg(Color::Cyan)));
            }
            items.push(ListItem::new(Line::from(spans)));
        }
        if items.len() == 1 {
            let msg = if self.filter.is_empty() { "(no subfolders)" } else { "(nothing matches)" };
            items.push(ListItem::new(Line::from(msg).dim()));
        }
        self.list.select(Some(self.sel));
        let list = List::new(items)
            .highlight_style(Style::new().reversed())
            .highlight_symbol("› ")
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always);
        f.render_stateful_widget(list, body, &mut self.list);
    }
}
