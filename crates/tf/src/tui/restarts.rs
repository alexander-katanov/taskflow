// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

use super::*;
use crate::restart::{active_sessions, losses_text, stopped_text, Active, Consent};
use crate::session::Activity;

impl App {
    /// X / ↻: restarts the selected session; asks first when that would cut a turn or stop a
    /// background command. A session that isn't running has nothing to restart.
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
        let activity = s.activity();
        if let Some(info) = session::outdated_server() {
            // an older server ignores or rejects the restart: offer to restart the server itself
            self.ask_restart_server(&name, &info.older_message(), active_sessions());
            return;
        }
        self.restart_or_ask(&name, activity);
    }

    pub(super) fn restart_or_ask(&mut self, name: &str, activity: Activity) {
        let (action, question) = match activity {
            Activity::Free => {
                self.restart_session(name);
                return;
            }
            Activity::Background => (
                Action::RestartBackground,
                format!("Restart session '{name}'? Its background command will stop; claude does not start it again (y / esc)"),
            ),
            Activity::Busy => {
                (Action::RestartSession, format!("Restart session '{name}'? Claude is busy; the turn in progress is cut (y / esc)"))
            }
        };
        self.show_input(Input::new(InputKind::Confirm(name.into(), action), question));
    }

    /// `y` on a session's restart question; `accepted` is what the question named. The state is read
    /// again: a session that became busy is not cut by a `y` for its background command.
    pub(super) fn confirmed_restart(&mut self, name: &str, accepted: Activity) {
        if name.starts_with(session::TERM_PREFIX) {
            self.restart_session(name);
            return;
        }
        let Some(project) = self.cur_project() else { return };
        self.refresh_live();
        let now = self.live.iter().find(|s| s.project == project && s.name == name).map(|s| s.activity());
        if accepted == Activity::Background && now == Some(Activity::Busy) {
            self.restart_or_ask(name, Activity::Busy);
            return;
        }
        if self.restart_session(name) && now == Some(Activity::Background) {
            self.flash(format!("background command stopped: session '{name}' restarted (ask claude there to start it again)"), false);
        }
    }

    fn ask_restart_server(&mut self, name: &str, why: &str, active: Active) {
        let q = format!("{why}: restart the tf server? All sessions stop and resume on the next open.{} (y / esc)", losses_text(&active));
        self.restart_asked = active;
        self.show_input(Input::new(InputKind::Confirm(name.into(), Action::RestartServer), q));
    }

    /// Banner click: asks before restarting the old parts; only `y` confirms.
    pub(super) fn ask_restart_tf(&mut self) {
        if self.outdated.is_empty() {
            return;
        }
        let active = if self.outdated.contains(&"sessions") { active_sessions() } else { Active::default() };
        self.ask_restart_tf_about(active);
    }

    pub(super) fn ask_restart_tf_about(&mut self, active: Active) {
        let q = format!("Restart tf: {}?{} (y / any other key: no)", self.outdated.join(", "), losses_text(&active));
        self.restart_asked = active;
        self.show_input(Input::new(InputKind::Confirm(String::new(), Action::RestartTf), q));
    }

    /// Restarts what is old (the dispatcher, the session server); running leads are not touched.
    /// The TUI itself is not re-executed: reopen it to run the new build.
    pub(super) fn restart_tf_with(&mut self) {
        let consent = Consent { accepted: std::mem::take(&mut self.restart_asked), ..Default::default() };
        let shown = self.sess.as_ref().map(|a| (a.project.clone(), a.name.clone()));
        let mut out = vec![];
        let mut failed = false;
        let mut skipped = false;
        self.skipped = Active::default();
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
            match crate::restart::restart_server_now(&consent) {
                Ok(r) => {
                    skipped = !r.skipped.is_empty();
                    // the line names CLI options; here a new question is the way (a session changed)
                    out.push(if skipped {
                        "session server skipped, sessions changed since the question: click the banner".into()
                    } else {
                        r.line
                    });
                    self.skipped = r.skipped;
                    if !r.stopped.is_empty() {
                        // first, so that a narrow screen does not cut it off
                        out.insert(0, stopped_text(&r.stopped));
                    }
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

    /// Restarts the tf server (stops every session; they resume with --resume), then reopens the
    /// session shown in the pane. Asks again if a session changed since the question.
    pub(super) fn restart_server(&mut self, name: &str) {
        let Some(project) = self.cur_project() else { return };
        let now = active_sessions();
        let consent = Consent { accepted: std::mem::take(&mut self.restart_asked), ..Default::default() };
        if !consent.refused(&now).is_empty() {
            self.ask_restart_server(name, "Sessions changed since the question", now);
            return;
        }
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name);
        self.sess = None;
        self.repaint = true;
        match session::restart_server() {
            Ok(()) => {
                let done = "tf server restarted; sessions resume when opened";
                if now.background.is_empty() {
                    self.flash(done, false);
                } else {
                    self.flash(format!("{} · {done}", stopped_text(&now.background)), false);
                }
                if shown {
                    self.open_session_named(name);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.refresh_live();
    }

    /// True when it restarted.
    pub(super) fn restart_session(&mut self, name: &str) -> bool {
        if let Some(t) = name.strip_prefix(session::TERM_PREFIX) {
            self.restart_terminal(t);
            return true;
        }
        let Some(project) = self.cur_project() else { return false };
        let shown = self.sess.as_ref().is_some_and(|a| a.project == project && a.name == name);
        if shown {
            // drop our connection first: the old process's exit must not close the pane
            self.sess = None;
        }
        let ok = match session::restart_request(&project, name) {
            Ok(_) => {
                self.flash(format!("session '{name}' restarted"), false);
                if shown {
                    self.open_session_named(name);
                }
                true
            }
            Err(e) => {
                self.flash(format!("{e:#}"), true);
                false
            }
        };
        self.refresh_live();
        ok
    }
}
