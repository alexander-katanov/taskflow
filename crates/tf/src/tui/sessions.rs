// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

use super::*;

impl App {
    pub(super) fn pane_inner(&self) -> (u16, u16) {
        (self.right.width.saturating_sub(2).max(20), self.right.height.saturating_sub(2).max(5))
    }

    /// Shows a session of the current project: the selected session row, else the one shown last
    /// (ctrl+], c), else main.
    pub(super) fn open_session(&mut self) {
        let Some(project) = self.spaces.get(self.cur).map(|s| s.project.name.clone()) else {
            self.no_project();
            return;
        };
        let name = self
            .sel_sess
            .clone()
            .or_else(|| self.last_sess.get(&project).cloned())
            .filter(|n| self.rows.iter().any(|r| is_sess_row(r, n)))
            .unwrap_or_else(|| session::MAIN.to_string());
        self.open_session_named(&name);
    }

    /// `created_by` for a card made with `N`: the selected / open session of the project, else `tui`.
    pub(super) fn tui_created_by(&self) -> String {
        let Some(project) = self.spaces.get(self.cur).map(|s| s.project.name.clone()) else { return String::new() };
        let name = self.sess.as_ref().filter(|a| a.project == project).map(|a| a.name.clone()).or_else(|| self.sel_sess.clone());
        let name = name.filter(|n| !n.starts_with(session::TERM_PREFIX));
        match name {
            Some(n) => {
                let id = session::claude_id(&project, &n);
                crate::origin::tui(&project, Some((&n, id)))
            }
            None => crate::origin::tui(&project, None),
        }
    }

    /// Click on the card's author line / `o`: opens the session that filed the card (switching
    /// project if needed); a conversation tf doesn't own gets its `claude --resume` command copied.
    pub(super) fn open_author(&mut self) {
        let Some(cb) = self.card().and_then(|c| c.front.get("created_by")).filter(|v| !v.trim().is_empty()) else { return };
        let mut known = vec![];
        for s in &self.spaces {
            let p = &s.project.name;
            let mut add = |name: String| {
                for id in session::claude_ids(p, &name) {
                    known.push(ops::KnownSession { project: p.clone(), name: name.clone(), id });
                }
            };
            add(session::MAIN.to_string());
            for e in session::extras(p).unwrap_or_default() {
                add(e.name);
            }
        }
        match ops::resolve_author(&cb, &known) {
            ops::Author::Session { project, name } => {
                let Some(i) = self.spaces.iter().position(|s| s.project.name == project) else { return };
                self.switch_project(i);
                self.sel_sess = Some(name.clone());
                self.build_rows();
                self.open_session_named(&name);
            }
            ops::Author::Resume(id) => {
                let cmd = format!("claude --resume {id}");
                copy_to_clipboard(&cmd);
                self.flash(format!("not a tf session; copied: {cmd}"), false);
            }
            ops::Author::Closed(what) => self.flash(format!("filed from a {what}: nothing to open"), false),
            ops::Author::NotFound => self.flash("that session no longer exists", true),
        }
    }

    pub(super) fn open_session_named(&mut self, name: &str) {
        if name == DISP_KEY {
            return self.show_dispatcher();
        }
        let Some(project) = self.spaces.get(self.cur).map(|s| s.project.name.clone()) else {
            self.no_project();
            return;
        };
        if self.sess.as_ref().is_some_and(|a| a.project != project || a.name != name) {
            self.mark_viewed();
            self.sess = None;
        }
        if self.sess.is_none() {
            let (cols, rows) = self.pane_inner();
            match Attached::open(&project, name, cols, rows) {
                Ok(a) => {
                    self.screen = vt100::Parser::new(rows, cols, session::SCROLLBACK);
                    self.sess = Some(a);
                }
                Err(e) => {
                    self.flash(format!("{name} session: {e:#}"), true);
                    return;
                }
            }
        }
        self.last_sess.insert(project, name.to_string());
        self.view = View::Session;
        self.refresh_live();
        self.mark_viewed();
    }

    /// Hides the session pane. The connection is dropped; the session keeps running in tf server.
    pub(super) fn hide_session(&mut self) {
        self.refresh_live();
        self.mark_viewed();
        self.sess = None;
        self.view = View::Card;
    }

    /// Re-reads the running sessions; the one shown counts as seen.
    pub(super) fn refresh_live(&mut self) {
        self.live = session::live();
        self.live_terms = session::live_terminals();
        for s in &self.live {
            // the first sight is the baseline: nothing is unseen at start
            self.last_seen.entry((s.project.clone(), s.name.clone())).or_insert(s.last_output);
        }
        if self.view == View::Session {
            self.mark_viewed();
        }
    }

    /// The attached session has been looked at up to its latest output.
    pub(super) fn mark_viewed(&mut self) {
        let Some(a) = &self.sess else { return };
        let key = (a.project.clone(), a.name.clone());
        if let Some(s) = self.live.iter().find(|s| s.project == key.0 && s.name == key.1) {
            self.last_seen.insert(key, s.last_output);
        }
    }

    pub(super) fn is_live(&self, project: &str, name: &str) -> bool {
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            return self.live_terms.iter().any(|s| s.project == project && s.name == t);
        }
        self.live.iter().any(|s| s.project == project && s.name == name)
    }

    /// Output since the session was last viewed.
    pub(super) fn has_unseen(&self, project: &str, name: &str) -> bool {
        self.live
            .iter()
            .find(|s| s.project == project && s.name == name)
            .is_some_and(|s| self.last_seen.get(&(project.to_string(), name.to_string())).is_some_and(|seen| s.last_output > *seen))
    }

    pub(super) fn cur_project(&self) -> Option<String> {
        self.spaces.get(self.cur).map(|s| s.project.name.clone())
    }

    /// Recent conversations of the current project's folder.
    pub(super) fn recent(&self) -> Vec<session::Conversation> {
        self.spaces.get(self.cur).and_then(|s| s.project.path.clone()).map(|p| session::recent_conversations(&p)).unwrap_or_default()
    }

    /// Opens the conversation list (new session named `new_name`, or adoption by main when None).
    pub(super) fn open_pick(&mut self, new_name: Option<String>, convs: Vec<session::Conversation>) {
        let prompt = match &new_name {
            Some(n) => format!("New session '{n}' — resume a conversation (up/down + enter, or paste an id; esc/empty = new)"),
            None => "Main session: adopt a conversation (up/down + enter, or paste an id; esc cancels)".to_string(),
        };
        self.open_input(InputKind::Pick(PickState { new_name, convs, sel: None }), prompt);
    }

    /// After the name: with conversations to offer, ask which one (or none).
    pub(super) fn second_step(&mut self, name: &str) {
        if self.spaces.is_empty() {
            return self.no_project();
        }
        self.open_pick(Some(name.to_string()), self.recent());
    }

    pub(super) fn confirm_adopt(&mut self, id: &str) {
        self.open_input(
            InputKind::Confirm(id.to_string(), Action::AdoptMain),
            format!("Main adopts conversation {id}? The current main conversation is kept as 'main (old)' (y / esc)"),
        );
    }

    pub(super) fn adopt_main(&mut self, id: &str) {
        let Some(project) = self.cur_project() else { return self.no_project() };
        match session::adopt_main(&project, id) {
            Ok(kept) => {
                self.refresh();
                let old = kept.map(|k| format!("; the old one is kept as '{k}'")).unwrap_or_default();
                if session::outside_writer(id) {
                    self.flash(
                        format!("main adopted {id}{old}. Warning: another claude seems to write to it — close that one first"),
                        true,
                    );
                } else {
                    self.flash(format!("main adopted {id}{old}"), false);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn new_session(&mut self, name: &str, resume: Option<&str>) {
        // several accounts: ask which one to open on (one account or none: no question)
        if self.ask_account(AcctTarget::NewSession(name.to_string(), resume.map(String::from))) {
            return;
        }
        self.new_session_on(name, resume, None);
    }

    pub(super) fn new_session_on(&mut self, name: &str, resume: Option<&str>, account: Option<&str>) {
        let Some(project) = self.cur_project() else { return self.no_project() };
        match session::create_extra(&project, Some(name), resume) {
            Ok(n) => {
                if let Some(a) = account {
                    let _ = session::set_account(&project, &n, Some(a));
                }
                self.sel_sess = Some(n.clone());
                self.build_rows();
                self.open_session_named(&n);
                if let Some(id) = resume.filter(|id| session::outside_writer(id)) {
                    self.flash(format!("Warning: another claude seems to write to {id} — close that one first"), true);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// X / ↻: restarts the selected session (asks first when claude printed something in the last
    /// seconds, i.e. is probably mid-turn). A session that isn't running has nothing to restart.
    pub(super) fn restart_selected_session(&mut self) {
        let Some(name) = self.sel_sess.clone() else { return };
        if name == DISP_KEY {
            return self.dispatcher_action();
        }
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            return self.restart_terminal(t);
        }
        let Some(project) = self.cur_project() else { return };
        self.refresh_live();
        let Some(s) = self.live.iter().find(|s| s.project == project && s.name == name) else {
            self.flash(format!("session '{name}' isn't running; the next open starts it"), false);
            return;
        };
        if let Some(info) = session::outdated_server() {
            // an older server ignores or rejects the restart: offer to restart the server itself
            self.show_input(Input::new(
                InputKind::Confirm(name.clone(), Action::RestartServer),
                format!("{}: R restart it? All sessions stop and resume on the next open (y / esc)", info.older_message()),
            ));
            return;
        }
        let busy = s.is_busy();
        if busy {
            self.show_input(Input::new(
                InputKind::Confirm(name.clone(), Action::RestartSession),
                format!("Restart session '{name}'? Claude is busy; the turn in progress is cut (y / esc)"),
            ));
        } else {
            self.restart_session(&name);
        }
    }

    /// Y / ⧉: copies the command that continues the selected session outside tf. A session that is
    /// running in tf too is a second writer of one transcript, so it then asks: stop it here (y) or
    /// keep it (anything else).
    pub(super) fn copy_session_command(&mut self) {
        let Some(name) = self.sel_sess.clone() else { return };
        if name.starts_with(session::TERM_PREFIX) || name == DISP_KEY {
            return;
        }
        let Some(project) = self.cur_project() else { return };
        let cmd = match session::resume_command(&project, &name) {
            Ok(c) => c,
            Err(e) => return self.flash(format!("{e:#}"), true),
        };
        copy_to_clipboard(&cmd);
        let id = cmd.rsplit(' ').next().unwrap_or("");
        let short = format!("claude --resume {}…", id.chars().take(4).collect::<String>());
        self.flash(format!("copied: {cmd}"), false);
        self.refresh_live();
        if self.live.iter().any(|s| s.project == project && s.name == name) {
            self.show_input(Input::new(
                InputKind::Confirm(name.clone(), Action::StopSession),
                format!("copied: {short} — '{name}' is also running in tf; two writers clash. Stop it in tf? (y stop / n keep; the next open resumes it)"),
            ));
        }
    }

    /// Stops a running session in tf (the next open resumes it).
    pub(super) fn stop_session(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return };
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name);
        if shown {
            self.hide_session();
            self.view = View::Empty;
        }
        match session::stop_request(&project, name) {
            Ok(()) => {
                self.refresh_live();
                self.flash(format!("session '{name}' stopped in tf; the command is on the clipboard"), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// Restarts the tf server (stops every session; they resume with --resume), then reopens the
    /// session shown in the pane.
    /// Banner click: asks before restarting the old parts; only `y` confirms.
    pub(super) fn ask_restart_tf(&mut self) {
        if self.outdated.is_empty() {
            return;
        }
        let busy = if self.outdated.contains(&"sessions") { crate::restart::busy_sessions() } else { vec![] };
        let mut q = format!("Restart tf: {}?", self.outdated.join(", "));
        if !busy.is_empty() {
            q.push_str(&format!(" Session {} is busy: its current turn will be cut.", busy.join(", ")));
        }
        q.push_str(" (y / any other key: no)");
        let force = if busy.is_empty() { "" } else { "force" };
        self.show_input(Input::new(InputKind::Confirm(force.into(), Action::RestartTf), q));
    }

    /// Restarts what is old (the dispatcher, the session server); running leads are not touched.
    /// The TUI itself is not re-executed: reopen it to run the new build.
    pub(super) fn restart_tf_with(&mut self, force: bool) {
        let shown = self.sess.as_ref().map(|a| (a.project.clone(), a.name.clone()));
        let mut out = vec![];
        let mut failed = false;
        let mut skipped = false;
        self.skipped_busy.clear();
        if self.outdated.contains(&"dispatcher") {
            match crate::restart::restart_dispatcher_now() {
                Ok(l) => out.push(l),
                Err(e) => {
                    failed = true;
                    out.push(format!("dispatcher FAILED: {e:#}"));
                }
            }
        }
        if self.outdated.contains(&"sessions") {
            self.sess = None;
            match crate::restart::restart_server_now(force) {
                Ok(l) => {
                    if crate::restart::is_skipped(&l) {
                        skipped = true;
                        self.skipped_busy = crate::restart::skipped_busy(&l);
                    }
                    out.push(l);
                }
                Err(e) => {
                    failed = true;
                    out.push(format!("session server FAILED: {e:#}"));
                }
            }
            if let (Some((p, n)), true) = (shown, self.cur_project().is_some()) {
                if self.cur_project().as_deref() == Some(p.as_str()) {
                    self.open_session_named(&n);
                }
            }
        }
        out.push("reopen this TUI to run the new build".into());
        self.repaint = true;
        self.flash(out.join(" · "), failed || skipped);
        self.refresh();
    }

    pub(super) fn restart_server(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return };
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name);
        self.sess = None;
        self.repaint = true;
        match session::restart_server() {
            Ok(()) => {
                self.flash("tf server restarted; sessions resume when opened", false);
                if shown {
                    self.open_session_named(name);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.refresh_live();
    }

    pub(super) fn restart_session(&mut self, name: &str) {
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            return self.restart_terminal(t);
        }
        let Some(project) = self.cur_project() else { return };
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name);
        if shown {
            // drop our connection first: the old process's exit must not close the pane
            self.sess = None;
        }
        match session::restart_request(&project, name) {
            Ok(_) => {
                self.flash(format!("session '{name}' restarted"), false);
                if shown {
                    self.open_session_named(name);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.refresh_live();
    }

    /// x: closes the selected extra session (asks first if it is running).
    pub(super) fn close_selected_session(&mut self) {
        let Some(name) = self.sel_sess.clone() else { return };
        if name == DISP_KEY {
            self.flash("the dispatcher can't be closed", true);
            return;
        }
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            if self.is_live(&self.cur_project().unwrap_or_default(), &name) {
                self.show_input(Input::new(
                    InputKind::Confirm(name.clone(), Action::CloseSession),
                    format!("Close terminal '{t}'? Its shell is running and ends (y / esc)"),
                ));
            } else {
                self.close_terminal(t);
            }
            return;
        }
        if name == session::MAIN {
            self.flash("main session can't be closed", true);
        } else if self.cur_project().is_some_and(|p| self.is_live(&p, &name)) {
            self.show_input(Input::new(
                InputKind::Confirm(name.clone(), Action::CloseSession),
                format!("Close session '{name}'? Its claude is running and the conversation is forgotten (y / esc)"),
            ));
        } else {
            self.close_session(&name);
        }
    }

    /// ✕ on a spaces row / ctrl+x: asks to remove project number `i` from tf.
    /// `i` / the [+] in the spaces box: the folder picker of the new-project flow.
    pub(super) fn open_project_picker(&mut self) {
        let start = std::env::current_dir().unwrap_or_else(|_| store::expand_tilde("~"));
        let known = self.spaces.iter().filter_map(|s| s.project.path.clone()).collect();
        self.show_picker(Picker::new(start, known));
    }

    pub(super) fn ask_remove_project(&mut self, i: usize) {
        let Some(s) = self.spaces.get(i) else { return };
        let name = s.project.name.clone();
        if let Some(why) = Tracker::load(s.project.clone()).ok().and_then(|t| ops::remove_blocker(&t)) {
            self.flash(why, true);
            return;
        }
        let live = self.live.iter().filter(|l| l.project == name).count() + self.live_terms.iter().filter(|l| l.project == name).count();
        let stops = if live > 0 { format!("its {live} running session(s) / terminal(s) stop, ") } else { String::new() };
        self.show_input(Input::new(
            InputKind::Confirm(name.clone(), Action::RemoveProject),
            format!(
                "Remove project '{name}' from tf? {stops}its tasks and runs move to {}/removed/ (the repo folder is not touched) (y / esc)",
                store::home().display()
            ),
        ));
    }

    pub(super) fn remove_project(&mut self, name: &str) {
        match ops::remove_project(name) {
            Ok(dest) => {
                if self.sess.as_ref().is_some_and(|a| a.project == name) {
                    self.hide_session();
                    self.view = View::Empty;
                }
                self.last_sess.remove(name);
                self.sel = None;
                self.sel_sess = None;
                self.refresh();
                self.flash(format!("project '{name}' removed; its data is in {}", dest.display()), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn close_session(&mut self, name: &str) {
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            return self.close_terminal(t);
        }
        let Some(project) = self.cur_project() else { return };
        match session::close_extra(&project, name) {
            Ok(()) => {
                if self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name) {
                    self.hide_session();
                    self.view = View::Empty;
                }
                self.last_sess.remove(&project);
                self.sel_sess = None;
                self.refresh();
                self.flash(format!("session '{name}' closed"), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// R: asks for a new name for the selected extra session.
    pub(super) fn rename_selected_session(&mut self) {
        let Some(name) = self.sel_sess.clone() else { return };
        if name == DISP_KEY {
            self.flash("the dispatcher can't be renamed", true);
            return;
        }
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            self.open_input(InputKind::RenameTerminal(t.to_string()), format!("Rename terminal '{t}' — new name"));
            if let Some(inp) = self.input_mut() {
                inp.set(t.to_string());
            }
            return;
        }
        if name == session::MAIN {
            self.flash("main session can't be renamed", true);
            return;
        }
        self.open_input(InputKind::RenameSession(name.clone()), format!("Rename session '{name}' — new name"));
        if let Some(inp) = self.input_mut() {
            inp.set(name);
        }
    }

    pub(super) fn rename_session(&mut self, from: &str, to: &str) {
        let Some(project) = self.cur_project() else { return };
        match session::rename_extra(&project, from, to) {
            Ok(()) => {
                let to = to.trim().to_string();
                if self.last_sess.get(&project).is_some_and(|n| n == from) {
                    self.last_sess.insert(project.clone(), to.clone());
                }
                if let Some(v) = self.last_seen.remove(&(project.clone(), from.to_string())) {
                    self.last_seen.insert((project, to.clone()), v);
                }
                self.sel_sess = Some(to.clone());
                self.refresh();
                self.flash(format!("session '{from}' renamed to '{to}'"), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    /// [+] on TERMINALS: asks for the name (empty = `term N`); the shell starts in the project path.
    pub(super) fn ask_new_terminal(&mut self) {
        if self.spaces.is_empty() {
            return self.no_project();
        }
        self.open_input(InputKind::NewTerminal, "New terminal — name (empty = term N)".into());
    }

    pub(super) fn new_terminal(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return self.no_project() };
        let name = name.trim();
        match session::create_terminal(&project, (!name.is_empty()).then_some(name), None) {
            Ok(n) => {
                self.sel_sess = Some(session::term_key(&n));
                self.build_rows();
                self.open_session_named(&session::term_key(&n));
            }
            Err(e) => {
                // keep what was typed so the name can be fixed instead of retyped
                self.ask_new_terminal();
                if let Some(inp) = self.input_mut() {
                    inp.set(name.to_string());
                }
                self.flash(format!("{e:#}"), true);
            }
        }
    }

    pub(super) fn rename_terminal(&mut self, from: &str, to: &str) {
        let Some(project) = self.cur_project() else { return };
        let (fk, tk) = (session::term_key(from), session::term_key(to.trim()));
        match session::rename_terminal(&project, from, to) {
            Ok(()) => {
                if self.last_sess.get(&project).is_some_and(|n| *n == fk) {
                    self.last_sess.insert(project.clone(), tk.clone());
                }
                self.sel_sess = Some(tk);
                self.refresh();
                self.flash(format!("terminal '{from}' renamed to '{}'", to.trim()), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn close_terminal(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return };
        let key = session::term_key(name);
        if self.sess.as_ref().is_some_and(|a| a.project == project && a.name == key) {
            self.sess = None;
            self.view = View::Empty;
        }
        match session::close_terminal(&project, name) {
            Ok(()) => {
                if self.last_sess.get(&project).is_some_and(|n| *n == key) {
                    self.last_sess.remove(&project);
                }
                self.sel_sess = None;
                self.refresh();
                self.flash(format!("terminal '{name}' closed"), false);
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn restart_terminal(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return };
        let key = session::term_key(name);
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == key);
        if shown {
            self.sess = None;
        }
        match session::restart_terminal(&project, name) {
            Ok(_) => {
                self.flash(format!("terminal '{name}' restarted"), false);
                if shown {
                    self.open_session_named(&key);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.refresh_live();
    }

    pub(super) fn pump_session(&mut self) {
        let Some(a) = &self.sess else { return };
        let name = a.name.clone();
        let mut end: Option<(String, bool)> = None;
        while let Ok(ev) = a.rx.try_recv() {
            match ev {
                session::Event::Output(b) => self.screen.process(&b),
                session::Event::Snapshot(b) => {
                    let (r, c) = self.screen.screen().size();
                    self.screen = vt100::Parser::new(r, c, session::SCROLLBACK);
                    self.screen.process(&b);
                }
                session::Event::Exited(code) => {
                    end = Some((
                        format!(
                            "{name} session ended (exit {}); c starts it again and resumes the conversation",
                            code.map_or("?".into(), |c| c.to_string())
                        ),
                        false,
                    ));
                    break;
                }
                session::Event::Error(e) => {
                    end = Some((format!("{name} session: {e}"), true));
                    break;
                }
                session::Event::Closed => {
                    end = Some((format!("{name} session: tf server went away; c reconnects"), true));
                    break;
                }
            }
        }
        if let Some((m, err)) = end {
            self.hide_session();
            // a shell that exited by itself deleted its record: the row goes
            self.build_rows();
            self.flash(m, err);
        }
    }

    pub(super) fn session_key(&mut self, k: KeyEvent) {
        if is_toggle_key(&k) {
            self.hide_session();
            return;
        }
        // history: shift+PageUp/PageDown scroll it; while scrolled, PageUp/PageDown/End too.
        // Any other key returns to the live bottom and goes to claude.
        let scrolled = self.screen.screen().scrollback() > 0;
        let page = self.screen.screen().size().0.saturating_sub(1).max(1) as i32;
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::PageUp if shift || scrolled => return self.scroll_session(page),
            KeyCode::PageDown if shift || scrolled => return self.scroll_session(-page),
            KeyCode::End if scrolled => return self.scroll_session(i32::MIN),
            _ => {}
        }
        // Cmd+C (where the terminal passes it on) copies the selection; without one it goes to claude
        if k.modifiers.contains(KeyModifiers::SUPER) && k.code == KeyCode::Char('c') && !self.sess_sel_text.is_empty() {
            copy_to_clipboard(&self.sess_sel_text);
            return;
        }
        self.clear_sess_sel();
        self.screen.set_scrollback(0);
        let app_cursor = self.screen.screen().application_cursor();
        let b = key_bytes(&k, app_cursor);
        if let (Some(a), false) = (self.sess.as_mut(), b.is_empty()) {
            a.input(&b);
        }
    }
}

pub(super) const SESSIONS_HEADER: &str = "SESSIONS";
pub(super) const TERMINALS_HEADER: &str = "TERMINALS";
/// width of the " ↻  ✎  ✕ " buttons of a terminal row
pub(super) const TERM_BTNS: usize = 9;
/// the add button at the right end of the SESSIONS header
pub(super) const ADD_BTN: &str = "[+]";
/// width of a session row's mark column (unseen dot, live dot)
/// width of the dispatcher row's button end (" restart ")
pub(super) const DISP_BTN: usize = 9;
pub(super) const SESS_MARK: usize = 3;
/// width of the " ⧉  ↻  ✎  ✕ " buttons at the right edge of an extra session row
pub(super) const SESS_BTNS: usize = 12;

#[derive(Debug, PartialEq, Clone, Copy)]
pub(super) enum SessBtn {
    Add,
    AddTerm,
    Copy,
    Restart,
    Rename,
    Close,
    /// the button end of the dispatcher row (start / restart, when it has one)
    Dispatcher,
}

/// Cuts a name to `room` cells, ending with … when it doesn't fit.
pub(super) fn truncate_name(name: &str, room: usize) -> String {
    if name.chars().count() <= room {
        return name.to_string();
    }
    let keep = room.saturating_sub(1);
    name.chars().take(keep).chain(room.checked_sub(1).map(|_| '…')).collect()
}

/// The SESSIONS header with the [+] button at its right end.
pub(super) fn sessions_header_line(w: usize) -> Line<'static> {
    let pad = w.saturating_sub(SESSIONS_HEADER.chars().count() + ADD_BTN.chars().count());
    Line::from(vec![
        Span::styled(SESSIONS_HEADER, Style::new().fg(Color::DarkGray).bold()),
        Span::raw(" ".repeat(pad)),
        Span::styled(ADD_BTN, Style::new().fg(Color::Green).bold()),
    ])
}

/// The TERMINALS header with the [+] button at its right end.
pub(super) fn terminals_header_line(w: usize) -> Line<'static> {
    let pad = w.saturating_sub(TERMINALS_HEADER.chars().count() + ADD_BTN.chars().count());
    Line::from(vec![
        Span::styled(TERMINALS_HEADER, Style::new().fg(Color::DarkGray).bold()),
        Span::raw(" ".repeat(pad)),
        Span::styled(ADD_BTN, Style::new().fg(Color::Green).bold()),
    ])
}

/// A terminal row `w` cells wide: live dot (or "ended"), the name, then ↻ ✎ ✕.
pub(super) fn terminal_line(name: &str, w: usize, live: bool) -> Line<'static> {
    let ended = if live { "" } else { " (ended)" };
    let room = w.saturating_sub(SESS_MARK + TERM_BTNS);
    let shown = truncate_name(&format!("{name}{ended}"), room);
    let pad = room.saturating_sub(shown.chars().count());
    let st = if live { Style::new() } else { Style::new().fg(Color::DarkGray) };
    Line::from(vec![
        Span::raw(" "),
        Span::styled(if live { "◉ " } else { "  " }, Style::new().fg(Color::Green)),
        Span::styled(shown, st),
        Span::raw(" ".repeat(pad)),
        Span::styled(" ↻ ", Style::new().fg(Color::Yellow)),
        Span::styled(" ✎  ", Style::new().fg(Color::Cyan)),
        Span::styled("✕ ", Style::new().fg(Color::Red)),
    ])
}

/// TERMINALS group of the left pane: always shown (for the [+]), terminals in record order.
pub(super) fn terminal_rows(terms: &[String]) -> Vec<Row> {
    let mut rows = vec![Row::Header(TERMINALS_HEADER.into())];
    rows.extend(terms.iter().map(|n| Row::Terminal(n.clone())));
    rows
}

/// A session row `w` cells wide: unseen dot, live dot, the name; an extra session ends with ⧉ ↻ ✎ ✕ (main: ⧉ ↻ only),
/// and its name is cut (…) to keep them on a narrow pane.
#[cfg(test)] // the tests' shorthand for `session_line_on` without an account
pub(super) fn session_line(name: &str, w: usize, unseen: bool, live: bool) -> Line<'static> {
    session_line_on(name, w, unseen, live, None)
}

/// `session_line` with the Claude account after the name (only with several accounts).
pub(super) fn session_line_on(name: &str, w: usize, unseen: bool, live: bool, account: Option<&str>) -> Line<'static> {
    let extra = name != session::MAIN;
    let room = w.saturating_sub(SESS_MARK + SESS_BTNS);
    let full = match account {
        Some(a) => format!("{name} · {a}"),
        None => name.to_string(),
    };
    let shown = truncate_name(&full, room);
    let mut spans = vec![
        Span::styled(if unseen { "●" } else { " " }, Style::new().fg(Color::Yellow)),
        Span::styled(if live { "◉ " } else { "  " }, Style::new().fg(Color::Green)),
    ];
    let pad = room.saturating_sub(shown.chars().count());
    spans.push(Span::raw(shown));
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(" ⧉ ", Style::new().fg(Color::Green)));
    spans.push(Span::styled(" ↻ ", Style::new().fg(Color::Yellow)));
    if extra {
        spans.push(Span::styled(" ✎  ", Style::new().fg(Color::Cyan)));
        spans.push(Span::styled("✕ ", Style::new().fg(Color::Red)));
    } else {
        spans.push(Span::raw(" ".repeat(SESS_BTNS - 6)));
    }
    Line::from(spans)
}

/// Which button sits at column `col` (inside the list's border) of a row `w` cells wide: [+] ends
/// the SESSIONS header, ⧉ ↻ ✎ ✕ end each extra session row (main has ⧉ ↻ only).
pub(super) fn session_button(row: &Row, w: usize, col: usize) -> Option<SessBtn> {
    let from_end = w.checked_sub(col + 1)?;
    match row {
        Row::Header(h) if h == SESSIONS_HEADER && from_end < ADD_BTN.chars().count() + 1 => Some(SessBtn::Add),
        Row::Header(h) if h == TERMINALS_HEADER && from_end < ADD_BTN.chars().count() + 1 => Some(SessBtn::AddTerm),
        Row::Terminal(_) => match from_end {
            0..=1 => Some(SessBtn::Close),
            2..=4 => Some(SessBtn::Rename),
            6..=8 => Some(SessBtn::Restart),
            _ => None,
        },
        Row::Dispatcher if from_end < DISP_BTN => Some(SessBtn::Dispatcher),
        Row::Session(n) => match from_end {
            0..=1 if n != session::MAIN => Some(SessBtn::Close),
            2..=4 if n != session::MAIN => Some(SessBtn::Rename),
            6..=8 => Some(SessBtn::Restart),
            9..=11 => Some(SessBtn::Copy),
            _ => None,
        },
        _ => None,
    }
}

/// The pinned dispatcher row: status dot, name, and the button when it has one (start / restart).
pub(super) fn dispatcher_line(w: usize, dot: Dot) -> Line<'static> {
    let (mark, color) = match dot {
        Dot::Running => ("◉ ", Color::Green),
        Dot::Stopped => ("○ ", Color::Red),
        Dot::OldBuild => ("◉ ", Color::Yellow),
    };
    let label = match dot {
        Dot::OldBuild => " (old build)",
        Dot::Stopped => " (stopped)",
        Dot::Running => "",
    };
    let room = w.saturating_sub(4 + DISP_BTN);
    let name = truncate_name(&format!("dispatcher{label}"), room);
    let pad = room.saturating_sub(name.chars().count());
    let btn = match dispatch_events::action(dot) {
        Some(DispAction::Start) => " start   ",
        Some(DispAction::Restart) => " restart ",
        None => "         ",
    };
    let btn_style = match dispatch_events::action(dot) {
        None => Style::new(),
        Some(_) => Style::new().fg(Color::Black).bg(if dot == Dot::Stopped { Color::Green } else { Color::Yellow }),
    };
    Line::from(vec![
        Span::raw(" "),
        Span::styled(mark, Style::new().fg(color)),
        Span::raw(name),
        Span::raw(" ".repeat(pad + 1)),
        Span::styled(btn, btn_style),
    ])
}

impl App {
    pub(super) fn disp_dot(&self) -> Dot {
        dispatch_events::dot(self.daemon_on, self.outdated.contains(&"dispatcher"))
    }

    /// Shows the dispatcher's live log in the right pane (read-only; no process behind it).
    pub(super) fn show_dispatcher(&mut self) {
        if self.view == View::Session {
            self.hide_session();
        }
        self.sel_sess = Some(DISP_KEY.to_string());
        self.view = View::Dispatcher;
        self.follow = true;
    }

    /// The row's button: start when stopped, restart on an old build, nothing otherwise.
    pub(super) fn dispatcher_action(&mut self) {
        match dispatch_events::action(self.disp_dot()) {
            Some(DispAction::Start) => self.dispatcher_on(),
            Some(DispAction::Restart) => match crate::restart::restart_dispatcher_now() {
                Ok(l) => {
                    self.flash(l, false);
                    self.refresh();
                }
                Err(e) => self.flash(format!("dispatcher: {e:#}"), true),
            },
            None => {}
        }
    }

    /// `f` in the dispatcher view: the list of filters, the active one under the cursor.
    pub(super) fn open_disp_pick(&mut self) {
        let cur = self.spaces.get(self.cur).map(|s| s.project.name.clone()).unwrap_or_default();
        let choices = dispatch_events::filter_choices(&dispatch_events::tail(300), &cur); // a key handler, not a draw
        let at = choices.iter().position(|c| *c == self.disp_filter).unwrap_or(0);
        self.show_disp_pick((choices, at));
    }

    /// Keys of the filter list: ↑↓ move, enter picks (and saves), esc closes.
    pub(super) fn disp_pick_key(&mut self, k: KeyEvent) {
        let Some((choices, at)) = self.disp_pick_mut() else { return };
        let last = choices.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_overlay(OverlayKind::DispPick),
            KeyCode::Up | KeyCode::Char('k') => *at = at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *at = (*at + 1).min(last),
            KeyCode::Home => *at = 0,
            KeyCode::End => *at = last,
            KeyCode::Enter => {
                if let Some(f) = choices.get(*at).cloned() {
                    let _ = store::write_atomic(&filter_path(), &f.name());
                    self.disp_filter = f;
                    self.scroll = 0;
                    self.follow = true;
                }
                self.close_overlay(OverlayKind::DispPick);
            }
            _ => {}
        }
    }

    /// Keys of the search input: text edits the query (the log follows), enter closes the input
    /// and keeps the search, esc clears it and closes.
    pub(super) fn disp_search_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Enter => self.close_overlay(OverlayKind::DispSearch),
            KeyCode::Esc => {
                self.disp_search.clear();
                self.close_overlay(OverlayKind::DispSearch);
            }
            KeyCode::Backspace => {
                self.disp_search.pop();
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => self.disp_search.push(c),
            _ => return,
        }
        self.scroll = 0;
        self.follow = true;
    }

    pub(super) fn draw_disp_pick(&self, f: &mut Frame, area: Rect) {
        let Some((choices, at)) = self.disp_pick() else { return };
        let w = area.width.saturating_sub(8).min(50);
        let h = (choices.len() as u16 + 2).min(area.height.saturating_sub(2));
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 2);
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(Color::Yellow))
            .title(" Dispatcher log — filter ")
            .title_bottom(Line::from(" ↑↓ move · enter pick · esc cancel ").dim());
        let items: Vec<ListItem> = choices
            .iter()
            .map(|c| {
                let mark = if *c == self.disp_filter { "✓ " } else { "  " };
                ListItem::new(format!("{mark}{}", c.label(self.sel.as_deref())))
            })
            .collect();
        let list = List::new(items).block(block).highlight_style(Style::new().reversed()).highlight_symbol("› ");
        let mut st = ListState::default();
        st.select(Some(*at));
        f.render_stateful_widget(list, r, &mut st);
    }

    /// The right pane for the dispatcher: header, then the events, newest at the bottom.
    pub(super) fn draw_dispatcher(&mut self, f: &mut Frame, area: Rect) {
        let now = crate::phase::now();
        let dot = self.disp_dot();
        let mut lines: Vec<Line> = dispatch_events::header(self.io.disp.status.as_ref(), dot != Dot::Stopped, &self.io.disp.gh, now)
            .into_iter()
            .map(|l| Line::styled(l, Style::new().fg(Color::Cyan)))
            .collect();
        if dot == Dot::OldBuild {
            lines.push(Line::styled("runs an older build than the installed tf: use the restart button", Style::new().fg(Color::Yellow)));
        }
        lines.push(Line::raw(""));
        let ev = dispatch_events::filter_events(self.io.disp.events.clone(), &self.disp_filter, self.sel.as_deref());
        let q = self.disp_search.clone();
        let ev: Vec<_> = if q.is_empty() { ev } else { ev.into_iter().filter(|e| dispatch_events::matches(e, &q)).collect() };
        if ev.is_empty() {
            let t = if q.is_empty() { "no events yet" } else { "no matches" };
            lines.push(Line::styled(t, Style::new().fg(Color::DarkGray)));
        }
        let w = area.width.saturating_sub(2).max(10) as usize;
        let pw = dispatch_events::project_col_width(&ev);
        let mut cont: Vec<Option<(u16, &'static str)>> = vec![None; lines.len()];
        let indent = " ".repeat(dispatch_events::CLOCK_COLS + if pw > 0 { pw + 2 } else { 0 });
        for e in &ev {
            let color = match e.kind.as_str() {
                "error" => Color::Red,
                "limit" => Color::Yellow,
                "gh" => Color::Cyan,
                _ => Color::Reset,
            };
            let text = dispatch_events::event_line(e, pw);
            let chars: Vec<char> = text.chars().collect();
            let (c0, c1) = (dispatch_events::CLOCK_COLS, dispatch_events::CLOCK_COLS + if pw > 0 { pw + 2 } else { 0 });
            // the first row is `w` wide; wrapped rows carry the indent, so they hold less
            let rest_w = w.saturating_sub(indent.len()).max(1);
            let mut pieces: Vec<&[char]> = vec![&chars[..chars.len().min(w)]];
            pieces.extend(chars[chars.len().min(w)..].chunks(rest_w));
            let hits = dispatch_events::match_ranges(&chars, &q);
            let base = Style::new().fg(color);
            let mut start = 0;
            for (i, ch) in pieces.into_iter().enumerate() {
                cont.push((i > 0).then_some((indent.len() as u16, "")));
                let end = start + ch.len();
                // the project name (first line only) gets its own (dim) colour
                let dim = |g: usize| i == 0 && pw > 0 && g >= c0 && g < c1;
                let mut spans: Vec<Span> = vec![];
                if i > 0 {
                    // the wrapped part is indented under the text
                    spans.push(Span::styled(indent.clone(), base));
                }
                let mut run = String::new();
                let mut run_st = base;
                for (g, c) in (start..end).zip(ch.iter()) {
                    let mut st = if dim(g) { Style::new().fg(Color::DarkGray) } else { base };
                    if hits.iter().any(|(a, b)| g >= *a && g < *b) {
                        st = st.bg(Color::Yellow).fg(Color::Black);
                    }
                    if st != run_st && !run.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut run), run_st));
                    }
                    run_st = st;
                    run.push(*c);
                }
                if !run.is_empty() {
                    spans.push(Span::styled(run, run_st));
                }
                lines.push(Line::from(spans));
                start = end;
            }
        }
        let h = area.height.saturating_sub(2);
        self.pane_lines = lines.len();
        self.pane_height = h;
        // a selection pins the scroll: new events must not move it
        if self.follow && self.card_sel.is_none() {
            self.scroll = max_scroll(lines.len(), h, true) as u16;
        }
        self.wrap_cont = cont;
        let mut title =
            format!(" dispatcher · {} · filter: {} ", dispatch_events::dot_label(dot), self.disp_filter.label(self.sel.as_deref()));
        if !q.is_empty() {
            title = format!("{}· search: {q} ", title);
        }
        let mut block = Block::bordered().border_type(BorderType::Rounded).title(title);
        if self.has_overlay(OverlayKind::DispSearch) {
            block = block.title_bottom(
                Line::from(vec![Span::raw(format!(" /{q}")), Span::styled("▏", Style::new().fg(Color::Yellow)), Span::raw(" ")]).bold(),
            );
        }
        self.card_area = block.inner(area);
        let p = Paragraph::new(lines).block(block).scroll((self.scroll, 0));
        f.render_widget(p, area);
        self.apply_card_selection(f);
    }
}

/// SESSIONS group of the left pane: `main` always, then the extra sessions in file order.
pub(super) fn session_rows(extras: &[String]) -> Vec<Row> {
    let mut rows = vec![Row::Header(SESSIONS_HEADER.into()), Row::Dispatcher, Row::Session(session::MAIN.into())];
    rows.extend(extras.iter().map(|n| Row::Session(n.clone())));
    rows
}

pub(super) fn vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Moves a session screen back in its history by `d` lines (negative: towards the live bottom,
/// i32::MIN: all the way). The alternate screen has no history.
pub(super) fn scroll_history(p: &mut vt100::Parser, d: i32) {
    if p.screen().alternate_screen() {
        return;
    }
    let cur = p.screen().scrollback() as i64;
    p.set_scrollback(if d == i32::MIN { 0 } else { (cur + d as i64).max(0) as usize });
}

/// A wheel tick as the mouse report claude asked for (1-based cell inside its screen).
pub(super) fn wheel_bytes(up: bool, col: u16, row: u16, enc: vt100::MouseProtocolEncoding) -> Vec<u8> {
    let btn: u8 = if up { 64 } else { 65 };
    if enc == vt100::MouseProtocolEncoding::Sgr {
        format!("\x1b[<{btn};{col};{row}M").into_bytes()
    } else {
        vec![0x1b, b'[', b'M', 32 + btn, 32 + col.min(223) as u8, 32 + row.min(223) as u8]
    }
}

/// A left press and release as the mouse reports claude asked for (1-based cell inside its
/// screen). Empty when it didn't ask, or when the old encoding can't express the cell.
pub(super) fn click_bytes(col: u16, row: u16, mode: vt100::MouseProtocolMode, enc: vt100::MouseProtocolEncoding) -> Vec<u8> {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
    if mode == Mode::None {
        return vec![];
    }
    let release = mode != Mode::Press;
    if enc == Enc::Sgr {
        let up = if release { format!("\x1b[<0;{col};{row}m") } else { String::new() };
        return format!("\x1b[<0;{col};{row}M{up}").into_bytes();
    }
    // one byte per coordinate; from 96 on the UTF-8 variant differs
    let max = if enc == Enc::Utf8 { 95 } else { 223 };
    if col > max || row > max {
        return vec![];
    }
    let report = |btn: u8| [0x1b, b'[', b'M', 32 + btn, 32 + col as u8, 32 + row as u8];
    let mut b = report(0).to_vec();
    if release {
        b.extend(report(3));
    }
    b
}

/// Copies the emulated screen into the frame buffer.
pub(super) fn render_screen(screen: &vt100::Screen, area: Rect, buf: &mut ratatui::buffer::Buffer) {
    use ratatui::style::Modifier;
    for row in 0..area.height {
        for col in 0..area.width {
            let Some(cell) = screen.cell(row, col) else { continue };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut st = Style::new().fg(vt_color(cell.fgcolor())).bg(vt_color(cell.bgcolor()));
            if cell.bold() {
                st = st.add_modifier(Modifier::BOLD);
            }
            if cell.italic() {
                st = st.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                st = st.add_modifier(Modifier::UNDERLINED);
            }
            if cell.inverse() {
                st = st.add_modifier(Modifier::REVERSED);
            }
            let sym = if cell.has_contents() { cell.contents() } else { " ".to_string() };
            let c = &mut buf[(area.x + col, area.y + row)];
            c.set_symbol(&sym);
            c.set_style(st);
        }
    }
}

/// The text of the cells from `a` to `b` ((col,row), either order) of the screen as it is shown
/// (scrolled back or live): rows joined by newlines, soft-wrapped rows joined without one,
/// trailing spaces trimmed, wide characters once.
pub(super) fn screen_text(screen: &vt100::Screen, a: (u16, u16), b: (u16, u16)) -> String {
    let ((sx, sy), (ex, ey)) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
    let (rows, cols) = screen.size();
    let mut out = String::new();
    for y in sy..=ey.min(rows.saturating_sub(1)) {
        let x0 = if y == sy { sx } else { 0 };
        let x1 = if y == ey { ex } else { cols.saturating_sub(1) };
        let mut row = String::new();
        for x in x0..=x1.min(cols.saturating_sub(1)) {
            let Some(c) = screen.cell(y, x) else { continue };
            if c.is_wide_continuation() {
                continue;
            }
            if c.has_contents() {
                row.push_str(&c.contents());
            } else {
                row.push(' ');
            }
        }
        let joined = y < ey && screen.row_wrapped(y);
        out.push_str(if joined { &row } else { row.trim_end() });
        if y < ey && !joined {
            out.push('\n');
        }
    }
    out
}

/// ctrl+]: shows and hides the main session. Arrives as ']' with kitty keys, as '5' (0x1d) from
/// legacy terminals.
pub(super) fn is_toggle_key(k: &KeyEvent) -> bool {
    k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code, KeyCode::Char(']') | KeyCode::Char('5'))
}

/// A key as the bytes a terminal would send for it.
pub(super) fn key_bytes(k: &KeyEvent, app_cursor: bool) -> Vec<u8> {
    let m = k.modifiers;
    let (ctrl, alt, shift) = (m.contains(KeyModifiers::CONTROL), m.contains(KeyModifiers::ALT), m.contains(KeyModifiers::SHIFT));
    // xterm modifier parameter: 1 + shift + 2·alt + 4·ctrl
    let modp = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let csi = |fin: char| -> Vec<u8> {
        if modp > 1 {
            format!("\x1b[1;{modp}{fin}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{fin}").into_bytes()
        } else {
            format!("\x1b[{fin}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if modp > 1 {
            format!("\x1b[{n};{modp}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let mut out = match k.code {
        KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
            c @ 'a'..='z' => vec![c as u8 - b'a' + 1],
            ' ' | '@' | '2' => vec![0],
            '[' | '3' => vec![27],
            '\\' | '4' => vec![28],
            '^' | '6' => vec![30],
            '_' | '-' | '7' => vec![31],
            '8' => vec![127],
            c => c.to_string().into_bytes(),
        },
        KeyCode::Char(c) => c.to_string().into_bytes(),
        // shift+enter / alt+enter: a newline inside claude's prompt
        KeyCode::Enter if shift || alt => return b"\x1b\r".to_vec(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace if ctrl => vec![0x17],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => csi('A'),
        KeyCode::Down => csi('B'),
        KeyCode::Right => csi('C'),
        KeyCode::Left => csi('D'),
        KeyCode::Home => csi('H'),
        KeyCode::End => csi('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => format!("\x1bO{}", (b'P' + n - 1) as char).into_bytes(),
        KeyCode::F(n) => match n {
            5 => tilde(15),
            6 => tilde(17),
            7 => tilde(18),
            8 => tilde(19),
            9 => tilde(20),
            10 => tilde(21),
            11 => tilde(23),
            12 => tilde(24),
            _ => vec![],
        },
        _ => vec![],
    };
    if alt && matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace) {
        out.insert(0, 0x1b);
    }
    out
}

/// Builds the account question. `limited` holds limited accounts with their reset time. A new
/// session preselects the strategy's pick; moving main preselects the first free account after the first.
pub(super) fn account_pick(
    target: AcctTarget,
    accs: &[crate::accounts::Account],
    strat: crate::accounts::Strategy,
    limited: &HashMap<usize, u64>,
    rr: usize,
) -> AcctPick {
    let set: HashSet<usize> = limited.keys().copied().collect();
    let labels = accs
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let name = if a.is_token() { format!("{} (token)", a.name) } else { a.name.clone() };
            match limited.get(&i) {
                Some(u) => format!("{name} (limited until {})", crate::limit::clock(*u)),
                None => name,
            }
        })
        .collect();
    let sel = match target {
        AcctTarget::MoveMain => (1..accs.len()).find(|i| !set.contains(i)).unwrap_or(1.min(accs.len().saturating_sub(1))),
        AcctTarget::NewSession(..) => match crate::accounts::pick(strat, accs, &set, false, rr) {
            crate::accounts::Pick::Use(i) => i,
            crate::accounts::Pick::Wait => 0,
        },
    };
    AcctPick { target, names: accs.iter().map(|a| a.name.clone()).collect(), labels, sel }
}

impl App {
    /// Reset times of the limited accounts (index -> until).
    fn limited_accounts(&self) -> HashMap<usize, u64> {
        self.accounts.0.iter().enumerate().filter_map(|(i, a)| crate::limit::active_for(&a.name).map(|l| (i, l.until))).collect()
    }

    /// Opens the account question; false with one account or none (no question then).
    pub(super) fn ask_account(&mut self, target: AcctTarget) -> bool {
        if self.accounts.0.len() <= 1 {
            return false;
        }
        let rr = if matches!(target, AcctTarget::NewSession(..)) && self.accounts.1 == crate::accounts::Strategy::Even {
            crate::accounts::next_rr()
        } else {
            0
        };
        let pick = account_pick(target.clone(), &self.accounts.0, self.accounts.1, &self.limited_accounts(), rr);
        let prompt = match target {
            AcctTarget::NewSession(ref n, _) => format!("New session '{n}': which account? (up/down, enter; esc cancels)"),
            AcctTarget::MoveMain => "Continue the main session on which account? (up/down, enter; esc cancels)".into(),
        };
        self.open_input(InputKind::Account(pick), prompt);
        true
    }

    /// The account question was answered.
    pub(super) fn account_chosen(&mut self, p: AcctPick) {
        let acct = p.names.get(p.sel).cloned().unwrap_or_default();
        match p.target {
            AcctTarget::NewSession(name, resume) => self.new_session_on(&name, resume.as_deref(), Some(&acct)),
            AcctTarget::MoveMain => self.move_main(&acct),
        }
    }

    /// M on the main row: when the first account is limited, continue main on another one.
    pub(super) fn ask_move_main(&mut self) {
        if self.accounts.0.len() <= 1 {
            return self.flash("only one account: nothing to move main to (tf help accounts)", false);
        }
        let first = &self.accounts.0[0];
        if !self.limited_accounts().contains_key(&0) {
            return self.flash(format!("main stays on {}: that account has limit left", first.name), false);
        }
        self.ask_account(AcctTarget::MoveMain);
    }

    fn move_main(&mut self, acct: &str) {
        let Some(project) = self.cur_project() else { return self.no_project() };
        let Some(a) = self.accounts.0.iter().find(|a| a.name == acct).cloned() else { return };
        let id = session::claude_id(&project, session::MAIN).unwrap_or_default();
        if !id.is_empty() && !crate::accounts::session_visible(&a, &id) {
            return self.flash(
                format!("main's conversation is not visible to {acct}: share <config_dir>/projects between accounts (tf help accounts)"),
                true,
            );
        }
        let first = self.accounts.0.first().is_some_and(|f| f.name == acct);
        if let Err(e) = session::set_account(&project, session::MAIN, (!first).then_some(acct)) {
            return self.flash(format!("{e:#}"), true);
        }
        // a running main restarts on the next open with the new account's env
        let _ = session::stop_request(&project, session::MAIN);
        if self.sess.as_ref().is_some_and(|a| a.name == session::MAIN) {
            self.hide_session();
        }
        self.refresh_live();
        self.flash(format!("main continues on {acct} (open it with c)"), false);
    }
}
