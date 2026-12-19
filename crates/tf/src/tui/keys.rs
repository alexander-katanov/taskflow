use super::*;

impl App {
    pub(super) fn on_key(&mut self, k: KeyEvent) {
        if self.help.is_some() {
            self.help_key(k);
            return;
        }
        if self.update_info {
            match k.code {
                KeyCode::Char('x') => {
                    if let Some(r) = crate::update::available() {
                        crate::update::dismiss(&r.version);
                        self.flash(format!("won't show {} again", r.version), false);
                    }
                    self.update = crate::update::to_show();
                    self.update_info = false;
                }
                KeyCode::Esc | KeyCode::Char('U') | KeyCode::Char('q') => self.update_info = false,
                _ => {}
            }
            return;
        }
        // an overlay opened over the session (a click on [+], ✎, ✕, a form, settings, tools) takes
        // the keys, not claude; after it closes the session has them again
        let overlay = self.input.is_some() || self.picker.is_some() || self.form.is_some() || self.settings.is_some() || self.tools.is_some() || self.disp_pick.is_some();
        if self.view == View::Session && !overlay {
            self.session_key(k);
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        // Cmd+C (only reaches us in terminals that report it) copies the selected card text
        if k.modifiers.contains(KeyModifiers::SUPER) && k.code == KeyCode::Char('c') {
            self.copy_pending = self.card_sel.is_some();
            return;
        }
        if self.disp_search_open && self.view == View::Dispatcher {
            self.disp_search_key(k);
            return;
        }
        // the same key shows and hides the main session
        if is_toggle_key(&k) && self.picker.is_none() && self.input.is_none() && self.form.is_none() {
            self.open_session();
            return;
        }
        if self.disp_pick.is_some() {
            self.disp_pick_key(k);
            return;
        }
        if self.form.is_some() {
            self.form_key(k);
            return;
        }
        if self.tools.is_some() {
            // the tools screen is on top of settings; its confirm (u) is on top of it
            if self.input.is_some() {
                self.on_input_key(k);
            } else {
                self.tools_key(k);
            }
            return;
        }
        if self.settings.is_some() {
            if self.input.is_some() {
                // an account text asked from the Accounts tab
                self.on_input_key(k);
                return;
            }
            self.settings_key(k);
            return;
        }
        if self.picker.is_some() {
            self.picker_key(k);
            return;
        }
        if self.input.is_some() {
            self.on_input_key(k);
            return;
        }
        // with a session row selected the task keys have nothing to act on
        let sel = if self.sel_sess.is_some() { None } else { self.sel.clone() };
        let status = self.card().map(|c| c.status()).unwrap_or_default();
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.help = Some(0),
            KeyCode::Char('U') if self.update.is_some() => self.update_info = true,
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::Home => self.move_sel(-10_000),
            KeyCode::End => self.move_sel(10_000),
            KeyCode::Tab => self.switch_project((self.cur + 1) % self.spaces.len().max(1)),
            KeyCode::BackTab => self.switch_project((self.cur + self.spaces.len().max(1) - 1) % self.spaces.len().max(1)),
            KeyCode::Char(c @ '1'..='9') => self.switch_project(c as usize - '1' as usize),
            KeyCode::Enter if self.sel_sess.is_some() => self.open_session(),
            KeyCode::Enter => {
                self.view = View::Card;
                self.scroll = 0;
                self.mark_seen();
            }
            KeyCode::Char('l') => {
                self.view = if self.view == View::Log { View::Card } else { View::Log };
                self.scroll = 0;
                self.follow = true;
                self.mark_seen();
            }
            KeyCode::PageDown | KeyCode::Char('J') | KeyCode::Char(' ') => self.scroll_by(self.pane_height as i32 / 2),
            KeyCode::PageUp | KeyCode::Char('K') => self.scroll_by(-(self.pane_height as i32 / 2)),
            KeyCode::Char('/') if self.view == View::Dispatcher => self.disp_search_open = true,
            KeyCode::Esc if self.view == View::Dispatcher && !self.disp_search.is_empty() => {
                self.disp_search.clear();
                self.scroll = 0;
                self.follow = true;
            }
            KeyCode::Char('f') if self.view == View::Dispatcher => {
                self.open_disp_pick();
            }
            KeyCode::Char('b') => {
                self.show_backlog = !self.show_backlog;
                self.build_rows();
            }
            KeyCode::Char('d') => {
                self.show_closed = !self.show_closed;
                self.build_rows();
            }
            KeyCode::Char('n') if self.spaces.is_empty() => self.no_project(),
            KeyCode::Char('n') => self.open_new_task(),
            KeyCode::Char('N') if self.spaces.is_empty() => self.no_project(),
            KeyCode::Char('N') => self.open_input(InputKind::NewSession, "New session — name (empty = auto)".into()),
            KeyCode::Char('A') if self.sel_sess.as_deref() == Some(session::MAIN) => self.open_pick(None, self.recent()),
            KeyCode::Char('M') if self.sel_sess.as_deref() == Some(session::MAIN) => self.ask_move_main(),
            KeyCode::Char('T') => self.ask_new_terminal(),
            KeyCode::Char('x') if k.modifiers.contains(KeyModifiers::CONTROL) => self.ask_remove_project(self.cur),
            KeyCode::Char('x') => self.close_selected_session(),
            KeyCode::Char('R') => self.rename_selected_session(),
            KeyCode::Char('Y') => self.copy_session_command(),
            KeyCode::Char('X') => self.restart_selected_session(),
            KeyCode::Char('i') => self.open_project_picker(),
            KeyCode::Char('c') => self.open_session(),
            KeyCode::Char('D') => self.toggle_dispatcher(),
            KeyCode::Char('e') if self.spaces.is_empty() => self.no_project(),
            KeyCode::Char('e') => { self.settings = Some(0); self.settings_tab = 0; }
            _ => {}
        }
        let Some(id) = sel else { return };
        match k.code {
            KeyCode::Char('t') => {
                let to_backlog = status == "todo";
                self.act(|t| {
                    if to_backlog {
                        ops::change_status(t, &id, "backlog", WHO, None, false).map(|i| format!("{i} → Backlog"))
                    } else {
                        guard_lead(t, &id)?;
                        ops::todo(t, &id, WHO)
                    }
                })
            }
            // Pause works while the lead runs (no guard_lead): ops::pause asks it to stop at a safe point.
            KeyCode::Char('z') => self.act(|t| ops::pause(t, &id, WHO)),
            KeyCode::Char('p') if self.delivery_failed() => self.act(|t| {
                let c = t.get_mut(&id)?;
                c.front.set_raw("delivered", "");
                ops::hist(c, WHO, "delivery: retry");
                t.save(&id)?;
                Ok(format!("{id}: delivery will be retried by the dispatcher"))
            }),
            KeyCode::Char('p') if status == "impediment" => self.act(|t| {
                ops::change_status(t, &id, "in_progress", WHO, Some("resumed"), false).map(|i| format!("{i} → In Progress"))
            }),
            KeyCode::Char('o') if self.author_rect.is_some() => self.open_author(),
            KeyCode::Char('a') => {
                let q = self.card().map(last_question).unwrap_or_default();
                let prompt = if q.is_empty() { format!("{id}: answer / clarification") } else { format!("{id}: {q}") };
                self.open_input(InputKind::Answer(id), prompt)
            }
            KeyCode::Char('y') if status == "review" => {
                let outcome = self.card().and_then(|c| c.front.get("outcome")).unwrap_or_default();
                if outcome != "success" && outcome != "failed" {
                    self.open_input(
                        InputKind::Confirm(id.clone(), Action::AcceptDone),
                        format!("{id}: the lead set no outcome. Accept as Done? (y = Done / f = Failed / esc)"),
                    )
                } else {
                    let to = if outcome == "failed" { "Failed" } else { "Done" };
                    self.open_input(InputKind::Confirm(id.clone(), Action::Accept), format!("Accept {id} → {to}? (y / esc)"))
                }
            }
            KeyCode::Char('r') if status == "review" => {
                self.open_input(InputKind::Reject(id.clone()), format!("{id}: send back to ToDo — what to fix"))
            }
            KeyCode::Char('C') if status == "in_progress" => {
                self.flash(&format!("{id}: a lead is running: pause it first (z), then close with C"), true)
            }
            KeyCode::Char('C') if matches!(status.as_str(), "backlog" | "todo" | "needs_input" | "impediment" | "review") => {
                let c = self.tracker.as_ref().and_then(|t| {
                    let subs = t.subtree(&id).iter().filter(|s| !matches!(s.status().as_str(), "done" | "failed" | "cancelled")).count();
                    Some((subs, ops::dependents_of(t, &id)))
                });
                let (subs, deps) = c.unwrap_or_default();
                let mut p = format!("Close {id} as Cancelled — reason (optional, enter = close, esc = no)");
                if subs > 0 {
                    p.push_str(&format!("; also closes {subs} open subtask(s)"));
                }
                if !deps.is_empty() {
                    p.push_str(&format!("; still blocked by it: {}", deps.join(", ")));
                }
                self.open_input(InputKind::Close(id.clone()), p)
            }
            KeyCode::Char('u') if matches!(status.as_str(), "done" | "failed") => self.open_input(
                InputKind::Confirm(id.clone(), Action::Reopen),
                format!("Reopen {id}: r = Review / t = ToDo / b = Backlog / esc"),
            ),
            KeyCode::Char('u') if status == "cancelled" => self.open_input(
                InputKind::Confirm(id.clone(), Action::Reopen),
                format!("Reopen {id}: t = ToDo / b = Backlog / esc"),
            ),
            // the editor belongs to the open card: not from the log or a session view
            KeyCode::Char('E') if self.view == View::Card => self.open_editor(&id),
            KeyCode::Char('s') => {
                self.open_input(InputKind::Confirm(id.clone(), Action::Start), format!("Start a lead for {id} now? (y / esc)"))
            }
            _ => {}
        }
    }

    /// Keys of the `?` page: scroll, esc / ? / q close.
    pub(super) fn help_key(&mut self, k: KeyEvent) {
        let Some(top) = self.help else { return };
        let max = self.help_max.get();
        let page = (self.pane_height.max(4) / 2).max(1);
        self.help = match k.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => None,
            KeyCode::Down | KeyCode::Char('j') => Some((top + 1).min(max)),
            KeyCode::Up | KeyCode::Char('k') => Some(top.saturating_sub(1)),
            KeyCode::PageDown | KeyCode::Char(' ') => Some((top + page).min(max)),
            KeyCode::PageUp => Some(top.saturating_sub(page)),
            KeyCode::Home => Some(0),
            KeyCode::End => Some(max),
            _ => Some(top),
        };
    }

    pub(super) fn scroll_by(&mut self, d: i32) {
        let follows = self.view == View::Log || self.view == View::Dispatcher;
        let (scroll, follow) = scroll_step(self.scroll, d, self.pane_lines, self.pane_height, follows);
        self.scroll = scroll;
        if follows {
            self.follow = follow;
        }
    }

    pub(super) fn picker_key(&mut self, k: KeyEvent) {
        let Some(p) = self.picker.as_mut() else { return };
        match p.key(k) {
            PickerResult::Stay => {}
            PickerResult::Cancel => self.picker = None,
            PickerResult::Chosen(dir) => {
                self.picker = None;
                let name: String = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
                    .chars()
                    .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                    .collect();
                self.open_input(InputKind::ProjectName(dir.clone()), format!("Project in {} — name", dir.display()));
                if let Some(inp) = self.input.as_mut() {
                    inp.set(name);
                }
            }
        }
    }
}
