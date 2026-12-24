//! Everything the draw code shows that lives on disk or in another process.
//!
//! Rendering only reads the model (`App`): `draw_*` never touches files or processes. This module
//! fills `App::io` instead, from `refresh()` (every REFRESH) and from `load_view()` (after each key,
//! click or paste, so nothing looks stale after an action). The `deny` on the draw modules (see
//! `clippy.toml`) enforces it for direct `std::fs` / `Command::new` calls; calls made through a helper
//! (`phase::view`, …) are not caught by that lint, so keep them out of the draw code by hand.
use super::*;
use crate::usage::Usage;
use std::collections::HashMap;
use tf_core::models::{Models, ModelsCache};

/// The dispatcher pane: its status file, GitHub counter and the last events.
#[derive(Clone, Default)]
pub(super) struct DispData {
    pub status: Option<dispatch_events::Status>,
    pub gh: dispatch_events::Gh,
    pub events: Vec<dispatch_events::Event>,
}

/// What the card of the selected task shows besides the card file.
#[derive(Clone, Default)]
pub(super) struct CardIo {
    pub spent: Usage,
    pub lead_running: bool,
    pub browser_wait: Option<String>,
    pub phase: Option<crate::phase::View>,
    /// account of the lead (and of its worker / reviewer subagents), only with 2+ accounts configured
    pub acct: Option<String>,
    /// model versions the task's runs reported (`models.json`)
    pub models: Models,
    /// the author line, naming the session that has the card's claude id
    pub author: Option<String>,
}

/// The runs dir with the `models.json` of a card: a subtask's is its task's.
pub(super) fn models_dir(t: &Tracker, id: &str) -> std::path::PathBuf {
    t.project.runs_dir().join(id.split('.').next().unwrap_or(id))
}

impl CardIo {
    pub(super) fn load(
        t: &Tracker,
        c: &Card,
        accs: &[crate::accounts::Account],
        models: &mut ModelsCache,
        known: &[crate::ops::KnownSession],
    ) -> CardIo {
        let id = c.id();
        let lead = lead_account(c, accs);
        CardIo {
            models: models.get(&models_dir(t, &id)),
            author: crate::ops::author_line(c, known),
            spent: crate::usage::dir_usage(&t.project.runs_dir().join(&id)),
            lead_running: run::running_lead(t, &id).is_some(),
            browser_wait: crate::browser::waiting_for(t, c).filter(|_| !crate::phase::run_alive(t, &id)),
            phase: phase_with_account(crate::phase::view(t, c), &lead),
            acct: lead.map(|(n, tok)| if tok { format!("{n} (token)") } else { n }),
        }
    }
}

/// The account in `lead_account` and whether it is a token account; None unless 2+ accounts are
/// configured. Workers and reviewers are subagents of the lead, so this is their account too.
pub(super) fn lead_account(c: &Card, accs: &[crate::accounts::Account]) -> Option<(String, bool)> {
    if accs.len() < 2 {
        return None;
    }
    let name = c.front.get("lead_account").filter(|n| !n.is_empty())?;
    let token = accs.iter().any(|a| a.name == name && a.is_token());
    Some((name, token))
}

/// The phase, with the running subagents' account in it (see `View::with_agent_account`).
pub(super) fn phase_with_account(v: Option<crate::phase::View>, lead: &Option<(String, bool)>) -> Option<crate::phase::View> {
    match (v, lead) {
        (Some(v), Some((n, tok))) => Some(v.with_agent_account(n, *tok)),
        (v, _) => v,
    }
}

#[derive(Default)]
pub(super) struct Loaded {
    pub disp: DispData,
    /// log pane: number of runs of the selected task (None: no runs yet), and whether a lead runs
    pub log: (Option<usize>, bool),
    pub card: Option<(String, CardIo)>,
    /// project name → usage label of the tasks panel title ("" when nothing was spent)
    pub usage: Option<(String, String)>,
    /// project name → result of the copy check shown in settings
    pub copy_check: Option<(String, Result<String, String>)>,
    pub update_lines: Option<Vec<String>>,
    /// text of config.yml, while a settings screen is open
    pub config: String,
    /// task id → phase shown in its row
    pub task_views: HashMap<String, crate::phase::View>,
    /// session name → account label shown in its row
    pub acct_labels: HashMap<String, String>,
}

impl App {
    /// Re-reads what the visible view and open overlays show. Cheap enough to run after every input.
    pub(super) fn load_view(&mut self) {
        match self.view {
            View::Dispatcher => {
                self.io.disp =
                    DispData { status: dispatch_events::read_status(), gh: dispatch_events::read_gh(), events: dispatch_events::tail(300) }
            }
            View::Log => self.load_log(),
            View::Card => {
                let mut models = std::mem::take(&mut self.models_cache);
                let mut known = std::mem::take(&mut self.known_cache);
                let dirs = self.session_dirs();
                self.io.card = match (&self.tracker, self.card()) {
                    (Some(t), Some(c)) => Some((c.id(), CardIo::load(t, c, &self.accounts.0, &mut models, known.get(&dirs)))),
                    _ => None,
                };
                self.models_cache = models;
                self.known_cache = known;
            }
            _ => {}
        }
        if self.has_overlay(OverlayKind::UpdateInfo) {
            self.io.update_lines = crate::update::available().map(|r| crate::update::info_lines(&r, crate::update::current()));
        }
        if [OverlayKind::Settings, OverlayKind::General, OverlayKind::Tools].iter().any(|k| self.has_overlay(*k)) {
            self.load_config();
        }
        if self.has_overlay(OverlayKind::Settings) {
            self.io.copy_check = self
                .spaces
                .get(self.cur)
                .filter(|s| !run::in_place(&s.project))
                .map(|s| (s.project.name.clone(), run::copy_check(&s.project).map_err(|e| format!("{e:#}"))));
        }
        // the usage scan walks every run folder: once per project, then at each refresh
        let name = self.tracker.as_ref().map(|t| t.project.name.clone());
        if name != self.io.usage.as_ref().map(|u| u.0.clone()) {
            self.load_usage();
        }
    }

    /// (project name, folder) of every project, to look up sessions in.
    pub(super) fn session_dirs(&self) -> Vec<(String, std::path::PathBuf)> {
        self.spaces.iter().map(|s| (s.project.name.clone(), s.project.dir.clone())).collect()
    }

    /// The text of config.yml ("" when there is none).
    pub(super) fn read_config(&self) -> std::io::Result<String> {
        match fs::read_to_string(crate::stats::config_path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            r => r,
        }
    }

    pub(super) fn load_config(&mut self) {
        self.io.config = self.read_config().unwrap_or_default();
    }

    /// The usage label of the tasks panel title.
    pub(super) fn load_usage(&mut self) {
        self.io.usage = self.tracker.as_ref().map(|t| {
            let (_, u) = crate::usage::project_usage(&t.project.runs_dir());
            (t.project.name.clone(), if u.is_empty() { String::new() } else { u.label() })
        });
    }

    /// Run count, live flag and parsed log of the selected task (re-parsed only when the log grew).
    fn load_log(&mut self) {
        let (Some(t), Some(id)) = (&self.tracker, self.sel.clone()) else { return };
        let last = run::last_run(t, &id);
        self.io.log = (last.as_ref().map(|l| l.1), run::running_lead(t, &id).is_some());
        if let Some((path, _)) = &last {
            let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let fresh = self.log_cache.as_ref().is_some_and(|(p, sz, _)| p == path && *sz == size);
            if !fresh {
                self.log_cache = Some((path.clone(), size, run::run_entries(path)));
            }
        } else {
            self.log_cache = None;
        }
    }

    /// Phase of each task row and account of each session row (called by `build_rows`).
    pub(super) fn load_rows_io(&mut self) {
        self.io.task_views.clear();
        self.io.acct_labels.clear();
        let Some(t) = &self.tracker else { return };
        for r in &self.rows {
            match r {
                Row::Task(id) => {
                    let c = t.get(id).ok();
                    let lead = c.and_then(|c| lead_account(c, &self.accounts.0));
                    if let Some(v) = phase_with_account(c.and_then(|c| crate::phase::view(t, c)), &lead) {
                        self.io.task_views.insert(id.clone(), v);
                    }
                }
                Row::Session(n) => {
                    if let Some(l) = session::account_label(&t.project.dir, n, &self.accounts.0) {
                        self.io.acct_labels.insert(n.clone(), l);
                    }
                }
                _ => {}
            }
        }
    }
}
