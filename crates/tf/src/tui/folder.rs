//! The `folder` row of the project settings: the folder picker, then a confirmation of what the
//! change will do. The checks and the change itself are `ops::plan_folder` / `ops::apply_folder`.

use super::*;
use std::path::{Path, PathBuf};

impl App {
    pub(super) fn open_folder_picker(&mut self) {
        let Some(sp) = self.spaces.get(self.cur) else { return };
        // the old folder may be gone: start at what is left of it
        let start = sp.project.path.as_deref().and_then(|p| p.ancestors().find(|a| a.is_dir())).map(PathBuf::from);
        let known = self.spaces.iter().filter(|s| !is_archived(&s.project)).filter_map(|s| s.project.path.clone()).collect();
        let mut p = Picker::new(start.unwrap_or_else(|| store::expand_tilde("~")), known);
        p.change = Some(sp.project.name.clone());
        self.show_picker(p);
    }

    /// The picked folder of project `name`: a refusal is shown, else the confirmation opens.
    pub(super) fn confirm_folder(&mut self, name: &str, dir: &Path) {
        if tf_core::find_any_project(name).is_ok_and(|p| is_archived(&p)) {
            return self.flash_archived(name);
        }
        let plan = tf_core::find_any_project(name).and_then(|p| {
            let running = session::running_in(name);
            ops::plan_folder(&p, &dir.to_string_lossy(), dir, &tf_core::list_all_projects()?, running, &session::config_bases())
        });
        match plan {
            Ok(Some(plan)) => self.push_overlay(Overlay::Folder(Box::new(plan))),
            Ok(None) => self.flash(format!("folder of {name} is already that: nothing changed"), false),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    pub(super) fn folder_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Char('y') => self.change_folder(),
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => self.close_overlay(OverlayKind::Folder),
            _ => {}
        }
    }

    fn change_folder(&mut self) {
        let Some(plan) = self.overlays.iter().find_map(|o| if let Overlay::Folder(p) = o { Some(p.clone()) } else { None }) else {
            return;
        };
        self.close_overlay(OverlayKind::Folder);
        let name = plan.project.name.clone();
        if tf_core::find_any_project(&name).is_ok_and(|p| is_archived(&p)) {
            return self.flash_archived(&name);
        }
        match ops::apply_folder(&plan, "you", &session::stop_project) {
            Ok(applied) => {
                if self.sess.as_ref().is_some_and(|a| a.project == name) {
                    self.hide_session();
                    self.view = View::Empty;
                }
                self.refresh();
                if applied.problems.is_empty() {
                    let done: String = applied.done.iter().map(|l| format!("; {l}")).collect();
                    self.flash(format!("{name} now uses {}{done}", plan.new.display()), false);
                } else {
                    self.flash(format!("{name}: folder changed, but {}", applied.problems.join("; ")), true);
                }
            }
            Err(e) => self.flash(format!("{e:#}"), true),
        }
    }

    #[deny(clippy::disallowed_methods)] // draw code: no file or process access (clippy.toml)
    pub(super) fn draw_folder(&self, f: &mut Frame, area: Rect) {
        let Some(plan) = self.overlays.iter().find_map(|o| if let Overlay::Folder(p) = o { Some(p) } else { None }) else {
            return;
        };
        let w = area.width.saturating_sub(4).min(90);
        let inner = usize::from(w.saturating_sub(2)).max(1);
        let lines = plan.lines();
        // one spare row per wrapped line: words are not cut
        let rows: usize = lines.iter().map(|l| l.chars().count().div_ceil(inner)).map(|n| n + usize::from(n > 1)).sum();
        let h = (rows as u16 + 2).min(area.height);
        let r = popup_rect(area, w, h, area.y + area.height.saturating_sub(h) / 2);
        let block = popup_block("Change the project folder?".into(), " y change · esc cancel ");
        f.render_widget(Clear, r);
        let text: Vec<Line> = lines.into_iter().map(Line::from).collect();
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(block), r);
    }
}
