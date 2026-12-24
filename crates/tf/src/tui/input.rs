use super::*;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Accept,
    AcceptDone,
    Start,
    Dispatcher,
    /// close the extra session named in the Confirm's string
    CloseSession,
    /// restart the session named in the Confirm's string (it is busy)
    RestartSession,
    /// restart the session named in the Confirm's string (it runs a background command)
    RestartBackground,
    /// stop the session named in the Confirm's string in tf (its command was just copied)
    StopSession,
    /// restart the tf server (it is older than tf); the string is the session the user wanted restarted
    RestartServer,
    /// restart tf's dispatcher and session server (only `y` confirms); what it may cut is in `App::restart_asked`
    RestartTf,
    /// the main session adopts the conversation whose id is in the Confirm's string
    AdoptMain,
    /// Done / Failed → Review (y / enter / r), ToDo (t) or Backlog (b)
    Reopen,
    /// remove the project named in the Confirm's string from tf (its data moves to removed/)
    RemoveProject,
    /// archive the project named in the Confirm's string
    ArchiveProject,
    /// tools screen: turn off everything unused in the last 30 days
    ToolsUnused,
}

pub(super) struct Input {
    pub(super) kind: InputKind,
    pub(super) prompt: String,
    pub(super) buf: String,
    /// cursor position in characters (not bytes) from the start of buf
    pub(super) cur: usize,
}

impl Input {
    pub(super) fn new(kind: InputKind, prompt: String) -> Self {
        Input { kind, prompt, buf: String::new(), cur: 0 }
    }
    pub(super) fn set(&mut self, text: String) {
        self.cur = text.chars().count();
        self.buf = text;
    }
    pub(super) fn chars(&self) -> Vec<char> {
        self.buf.chars().collect()
    }
    pub(super) fn put(&mut self, c: Vec<char>, cur: usize) {
        self.buf = c.into_iter().collect();
        self.cur = cur;
    }
    pub(super) fn insert(&mut self, s: &str) {
        let mut c = self.chars();
        let n = s.chars().count();
        let at = self.cur.min(c.len());
        c.splice(at..at, s.chars());
        self.put(c, at + n);
    }
    pub(super) fn remove(&mut self, from: usize, to: usize) {
        let mut c = self.chars();
        let to = to.min(c.len());
        if from < to {
            c.drain(from..to);
            self.put(c, from);
        }
    }
    pub(super) fn backspace(&mut self) {
        self.remove(self.cur.saturating_sub(1), self.cur);
    }
    pub(super) fn delete(&mut self) {
        self.remove(self.cur, self.cur + 1);
    }
    pub(super) fn left(&mut self) {
        self.cur = self.cur.saturating_sub(1);
    }
    pub(super) fn right(&mut self) {
        self.cur = (self.cur + 1).min(self.buf.chars().count());
    }
    /// start of the line the cursor is on
    pub(super) fn line_start(&self) -> usize {
        let c = self.chars();
        c[..self.cur.min(c.len())].iter().rposition(|&x| x == '\n').map_or(0, |i| i + 1)
    }
    pub(super) fn line_end(&self) -> usize {
        let c = self.chars();
        let at = self.cur.min(c.len());
        c[at..].iter().position(|&x| x == '\n').map_or(c.len(), |i| at + i)
    }
    pub(super) fn home(&mut self) {
        self.cur = self.line_start();
    }
    pub(super) fn end(&mut self) {
        self.cur = self.line_end();
    }
    pub(super) fn up(&mut self) {
        let start = self.line_start();
        if start == 0 {
            self.cur = 0;
            return;
        }
        let col = self.cur - start;
        let c = self.chars();
        let prev_end = start - 1;
        let prev_start = c[..prev_end].iter().rposition(|&x| x == '\n').map_or(0, |i| i + 1);
        self.cur = prev_start + col.min(prev_end - prev_start);
    }
    pub(super) fn down(&mut self) {
        let end = self.line_end();
        let c = self.chars();
        if end >= c.len() {
            self.cur = c.len();
            return;
        }
        let col = self.cur - self.line_start();
        let next_start = end + 1;
        let next_end = c[next_start..].iter().position(|&x| x == '\n').map_or(c.len(), |i| next_start + i);
        self.cur = next_start + col.min(next_end - next_start);
    }
    pub(super) fn word_left_pos(&self) -> usize {
        let c = self.chars();
        let mut i = self.cur.min(c.len());
        while i > 0 && c[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !c[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }
    pub(super) fn word_right_pos(&self) -> usize {
        let c = self.chars();
        let mut i = self.cur.min(c.len());
        while i < c.len() && c[i].is_whitespace() {
            i += 1;
        }
        while i < c.len() && !c[i].is_whitespace() {
            i += 1;
        }
        i
    }
    pub(super) fn word_left(&mut self) {
        self.cur = self.word_left_pos();
    }
    pub(super) fn word_right(&mut self) {
        self.cur = self.word_right_pos();
    }
    pub(super) fn delete_word_back(&mut self) {
        self.remove(self.word_left_pos(), self.cur);
    }
    /// ctrl+K: to the end of the line (or the newline itself when already there)
    pub(super) fn kill_to_end(&mut self) {
        let end = self.line_end();
        let to = if end == self.cur { end + 1 } else { end };
        self.remove(self.cur, to);
    }
    /// ctrl+U: to the start of the line
    pub(super) fn kill_to_start(&mut self) {
        self.remove(self.line_start(), self.cur);
    }

    /// The text cut into screen rows of `w` chars, and the cursor's (row, col) among them.
    pub(super) fn layout(&self, w: usize) -> (Vec<String>, (usize, usize)) {
        let w = w.max(1);
        let c = self.chars();
        let cur = self.cur.min(c.len());
        let (mut rows, mut row, mut col) = (vec![], 0usize, 0usize);
        let mut line = String::new();
        let mut pos = (0, 0);
        for i in 0..=c.len() {
            if col == w {
                rows.push(std::mem::take(&mut line));
                row += 1;
                col = 0;
            }
            if i == cur {
                pos = (row, col);
            }
            match c.get(i) {
                Some('\n') => {
                    rows.push(std::mem::take(&mut line));
                    row += 1;
                    col = 0;
                }
                Some(&ch) => {
                    line.push(ch);
                    col += 1;
                }
                None => {}
            }
        }
        rows.push(line);
        (rows, pos)
    }
}

/// How a key edits the text. Returns false when the key is not an editing key.
pub(super) fn edit_key(inp: &mut Input, k: &KeyEvent) -> bool {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    match k.code {
        KeyCode::Enter if alt || shift => inp.insert("\n"),
        KeyCode::Backspace if alt || ctrl => inp.delete_word_back(),
        KeyCode::Backspace => inp.backspace(),
        KeyCode::Delete => inp.delete(),
        KeyCode::Left if alt || ctrl => inp.word_left(),
        KeyCode::Right if alt || ctrl => inp.word_right(),
        KeyCode::Left => inp.left(),
        KeyCode::Right => inp.right(),
        KeyCode::Up => inp.up(),
        KeyCode::Down => inp.down(),
        KeyCode::Home => inp.home(),
        KeyCode::End => inp.end(),
        // option+left/right on macOS terminals often arrive as ESC b / ESC f
        KeyCode::Char('b' | 'B') if alt => inp.word_left(),
        KeyCode::Char('f' | 'F') if alt => inp.word_right(),
        KeyCode::Char('d' | 'D') if alt => inp.remove(inp.cur, inp.word_right_pos()),
        KeyCode::Char('u' | 'U') if ctrl => inp.kill_to_start(),
        KeyCode::Char('w' | 'W') if ctrl => inp.delete_word_back(),
        KeyCode::Char('a' | 'A') if ctrl => inp.home(),
        KeyCode::Char('e' | 'E') if ctrl => inp.end(),
        KeyCode::Char('k' | 'K') if ctrl => inp.kill_to_end(),
        KeyCode::Char('h' | 'H') if ctrl => inp.backspace(),
        // some terminals pass ctrl+W through as the raw control byte
        KeyCode::Char('\u{17}') => inp.delete_word_back(),
        KeyCode::Char('\u{15}') => inp.kill_to_start(),
        KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => inp.insert(c.encode_utf8(&mut [0; 4])),
        _ => return false,
    }
    true
}

impl App {
    pub(super) fn no_project(&mut self) {
        self.flash("no project yet: the main session and tasks belong to a project — press i to create one", true);
    }

    pub(super) fn open_input(&mut self, kind: InputKind, prompt: String) {
        self.show_input(Input::new(kind, prompt));
    }

    pub(super) fn on_input_key(&mut self, k: KeyEvent) {
        let Some(inp) = self.input_mut() else { return };
        if let InputKind::Confirm(id, action) = &inp.kind {
            let (id, action) = (id.clone(), *action);
            self.close_overlay(OverlayKind::Input);
            if matches!(action, Action::AcceptDone) && k.code == KeyCode::Char('f') {
                self.act(|t| ops::accept_as(t, &id, WHO, Some("failed")));
                return;
            }
            if matches!(action, Action::Reopen) {
                let to = match k.code {
                    KeyCode::Char('r' | 'y') | KeyCode::Enter => "review",
                    KeyCode::Char('t') => "todo",
                    KeyCode::Char('b') => "backlog",
                    _ => return,
                };
                self.act(|t| ops::reopen(t, &id, to, WHO, None));
                return;
            }
            if matches!(action, Action::RestartTf) {
                if k.code == KeyCode::Char('y') {
                    self.restart_tf_with();
                }
                return;
            }
            if matches!(k.code, KeyCode::Char('y') | KeyCode::Enter) {
                match action {
                    Action::Accept => self.act(|t| ops::accept(t, &id, WHO)),
                    Action::AcceptDone => self.act(|t| ops::accept_as(t, &id, WHO, Some("success"))),
                    Action::Start => self.start_lead(&id),
                    Action::Dispatcher => self.dispatcher_on(),
                    Action::CloseSession => self.close_session(&id),
                    Action::RestartSession => self.confirmed_restart(&id, crate::session::Activity::Busy),
                    Action::RestartBackground => self.confirmed_restart(&id, crate::session::Activity::Background),
                    Action::RestartServer => self.restart_server(&id),
                    Action::StopSession => self.stop_session(&id),
                    Action::AdoptMain => self.adopt_main(&id),
                    Action::ToolsUnused => self.tools_off_unused(),
                    Action::RemoveProject => self.remove_project(&id),
                    Action::ArchiveProject => self.archive_project(&id),
                    Action::Reopen | Action::RestartTf => {}
                }
            }
            return;
        }
        if let InputKind::Account(p) = &mut inp.kind {
            let n = p.names.len().max(1);
            match k.code {
                KeyCode::Up | KeyCode::Char('k') => p.sel = (p.sel + n - 1) % n,
                KeyCode::Down | KeyCode::Char('j') => p.sel = (p.sel + 1) % n,
                KeyCode::Esc => self.close_overlay(OverlayKind::Input),
                KeyCode::Enter => {
                    let p = p.clone();
                    self.close_overlay(OverlayKind::Input);
                    self.account_chosen(p);
                }
                _ => {}
            }
            return;
        }
        if let InputKind::Pick(st) = &mut inp.kind {
            let n = st.convs.len();
            match k.code {
                KeyCode::Up => {
                    st.sel = match st.sel {
                        Some(0) | None => None,
                        Some(i) => Some(i - 1),
                    };
                    return;
                }
                KeyCode::Down => {
                    st.sel = match st.sel {
                        None if n > 0 => Some(0),
                        Some(i) if i + 1 < n => Some(i + 1),
                        x => x,
                    };
                    return;
                }
                KeyCode::Esc => {
                    let st = st.clone();
                    self.close_overlay(OverlayKind::Input);
                    // esc skips the step: a new session starts a fresh conversation
                    if let Some(name) = st.new_name {
                        self.new_session(&name, None);
                    }
                    return;
                }
                KeyCode::Enter => {
                    let typed = inp.buf.trim().to_string();
                    let st = st.clone();
                    self.close_overlay(OverlayKind::Input);
                    let id = if !typed.is_empty() { Some(typed) } else { st.sel.and_then(|i| st.convs.get(i)).map(|c| c.id.clone()) };
                    match (st.new_name, id) {
                        (Some(name), id) => self.new_session(&name, id.as_deref()),
                        (None, Some(id)) => self.confirm_adopt(&id),
                        (None, None) => {}
                    }
                    return;
                }
                _ => {
                    edit_key(inp, &k);
                    return;
                }
            }
        }
        match k.code {
            KeyCode::Esc => self.close_overlay(OverlayKind::Input),
            KeyCode::Enter if !k.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) => {
                let inp = self.take_input().unwrap();
                self.submit(inp);
            }
            _ => {
                edit_key(inp, &k);
            }
        }
    }

    pub(super) fn submit(&mut self, inp: Input) {
        let text = inp.buf.trim().to_string();
        match inp.kind {
            InputKind::ProjectName(path) => {
                if text.is_empty() {
                    return;
                }
                match store::init_project(&text, &path.display().to_string()) {
                    Ok(p) => {
                        self.refresh();
                        if let Some(i) = self.spaces.iter().position(|s| s.project.name == p.name) {
                            self.switch_project(i);
                        }
                        self.flash(format!("project {text} created; c opens its main session, n files a task"), false);
                    }
                    Err(e) => self.flash(format!("{e:#}"), true),
                }
            }
            InputKind::NewSession => self.second_step(&text),
            InputKind::RenameSession(from) => self.rename_session(&from, &text),
            InputKind::NewTerminal => self.new_terminal(&text),
            InputKind::RenameTerminal(from) => self.rename_terminal(&from, &text),
            InputKind::Close(id) => self.act(|t| ops::close(t, &id, Some(&text), WHO)),
            InputKind::AcctText(idx, field) => self.acct_text(idx, field, &text),
            InputKind::Setting(general, key) => self.setting_text(general, key, &text),
            _ if text.is_empty() => self.flash("empty — nothing sent", true),
            InputKind::Answer(id) => self.act(|t| ops::answer(t, &id, &text, WHO)),
            InputKind::Reject(id) => self.act(|t| ops::reject(t, &id, &text, WHO)),
            InputKind::Confirm(..) | InputKind::Pick(..) | InputKind::Account(..) => {}
        }
    }

    pub(super) fn start_lead(&mut self, id: &str) {
        if self.refuse_archived() {
            return;
        }
        let Some(t) = &self.tracker else { return };
        let r = (|| -> Result<u32> {
            let c = t.get(id)?;
            guard_lead(t, id)?;
            let st = c.status();
            if st != "todo" && st != "in_progress" {
                anyhow::bail!("{id} is {}; a lead starts from ToDo or In Progress", model::label(&st));
            }
            let ob = blockers_str(t, c);
            if !ob.is_empty() {
                anyhow::bail!("{id} is blocked: {}", ob.trim());
            }
            if let Some(h) = crate::browser::waiting_for(t, c) {
                anyhow::bail!("{id}: waiting for browser (in use by {h}); start it when that run ends");
            }
            run::spawn_detached(t, id)
        })();
        match r {
            Ok(pid) => self.flash(format!("{id}: lead starting (pid {pid}); l: watch the log"), false),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.refresh();
    }
}
