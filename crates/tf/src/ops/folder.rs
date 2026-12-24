//! Changing a project's folder: the plan (checks, warnings, what is running) and applying it.
//! Shared by the CLI and the TUI. tf only points elsewhere: no user file is moved or changed.

use super::{hist, plan_memory, remove_blocker, MemoryPlan};
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use tf_core::folder;
use tf_core::store::{self, real_path as real, Project};
use tf_core::{Card, Tracker};

#[derive(Debug, Clone)]
pub struct FolderPlan {
    pub project: Project,
    pub old: Option<PathBuf>,
    pub new: PathBuf,
    pub warnings: Vec<String>,
    /// running sessions and terminals of the project: they stop
    pub sessions: usize,
    pub terminals: usize,
    /// what happens to claude's own memory of the old folder
    pub memory: MemoryPlan,
}

impl FolderPlan {
    pub fn running(&self) -> usize {
        self.sessions + self.terminals
    }

    fn old_shown(&self) -> String {
        self.old.as_ref().map_or("(none)".into(), |p| p.display().to_string())
    }

    /// What to show before the change is made.
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!("Project {}: folder {} → {}", self.project.name, self.old_shown(), self.new.display())];
        out.extend(self.warnings.iter().map(|w| format!("warning: {w}")));
        if self.running() > 0 {
            out.push(format!("{} running session(s) and {} terminal(s) will stop.", self.sessions, self.terminals));
        }
        out.push("Sessions open next in the new folder, with the same conversation.".into());
        out.extend(self.memory.lines());
        out.push("claude may ask once to trust the new folder.".into());
        out
    }
}

/// What a change of folder did besides saving it.
#[derive(Debug)]
pub struct Applied {
    pub done: Vec<String>,
    /// what could not be done after the save
    pub problems: Vec<String>,
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || real(a) == real(b)
}

/// `input` (`~` and relative to `cwd` allowed) as an absolute path of a folder that exists.
fn new_folder(input: &str, cwd: &Path) -> Result<PathBuf> {
    let input = input.trim();
    if input.is_empty() {
        bail!("the folder is empty");
    }
    if input.chars().any(char::is_control) {
        bail!("the folder has control characters");
    }
    // `components` drops `.` and trailing slashes
    let p: PathBuf = cwd.join(store::expand_tilde(input)).components().collect();
    if !p.exists() {
        bail!("no such folder: {}", p.display());
    }
    if !p.is_dir() {
        bail!("not a folder: {}", p.display());
    }
    // `..` after a symlink is not what it looks like: take the real path
    if p.components().any(|c| c == Component::ParentDir) {
        return p.canonicalize().with_context(|| format!("read {}", p.display()));
    }
    Ok(p)
}

/// Refusals that can change between the plan and the change.
fn check_free(p: &Project, old: Option<&Path>) -> Result<()> {
    if let Some(why) = remove_blocker(&Tracker::load(p.clone())?) {
        bail!("{why}");
    }
    let Some(old) = old.map(real) else { return Ok(()) };
    let copies = crate::run::copies_made_from(&p.dir, &|git_dir| real(git_dir).starts_with(&old));
    if let Some((_, first)) = copies.first() {
        let ids: Vec<&str> = copies.iter().map(|(id, _)| id.as_str()).collect();
        let clean: Vec<String> = ids.iter().map(|id| format!("`tf cleanup {id}`")).collect();
        bail!(
            "tasks still have their own copies made from the old folder ({}): run {} first{}",
            ids.join(", "),
            clean.join(", "),
            if old.is_dir() {
                String::new()
            } else {
                format!(" (the old folder is gone: `git -C <moved repo> worktree repair {}` reconnects a copy)", first.display())
            }
        );
    }
    Ok(())
}

/// Checks a change of `p`'s folder to `input`. None: it is the folder the project already has.
/// `all`: every project, `running`: its (sessions, terminals), `claude`: claude's config dirs.
pub fn plan_folder(
    p: &Project,
    input: &str,
    cwd: &Path,
    all: &[Project],
    running: (usize, usize),
    claude: &[PathBuf],
) -> Result<Option<FolderPlan>> {
    let new = new_folder(input, cwd)?;
    let old = p.path.clone();
    if old.as_deref().is_some_and(|o| same(o, &new)) {
        return Ok(None);
    }
    check_free(p, old.as_deref())?;
    let mut warnings = vec![];
    let missing: Vec<String> = p.card.front.get_list("repos").into_iter().filter(|r| !new.join(r).is_dir()).collect();
    if !missing.is_empty() {
        warnings.push(format!("`repos:` names folders that are not in the new folder: {}", missing.join(", ")));
    }
    let shared: Vec<&str> =
        all.iter().filter(|o| o.dir != p.dir && o.path.as_deref().is_some_and(|x| same(x, &new))).map(|o| o.name.as_str()).collect();
    if !shared.is_empty() {
        warnings.push(format!("the new folder is also the folder of project {}", shared.join(", ")));
    }
    let memory = old.as_deref().map(|o| plan_memory(o, &new, claude)).unwrap_or_default();
    Ok(Some(FolderPlan { project: p.clone(), old, new, warnings, sessions: running.0, terminals: running.1, memory }))
}

/// Makes a planned change: saves the new folder first (a failure there stops nothing), records it
/// on tasks and terminals, copies claude's memory, then calls `stop` for the project's sessions
/// and terminals.
pub fn apply_folder(plan: &FolderPlan, who: &str, stop: &dyn Fn(&str)) -> Result<Applied> {
    let p = &plan.project;
    check_free(p, plan.old.as_deref())?;
    let pm = p.dir.join("PROJECT.md");
    // re-read, so an edit made since the plan survives
    let text = fs::read_to_string(&pm).with_context(|| format!("read {}", pm.display()))?;
    let mut card = Card::parse(pm.clone(), &text)?;
    // by its real path, as claude records it: a symlink may stop resolving later
    let old = plan.old.as_deref().map(real);
    let former = folder::former_after(&folder::former_paths(&card.front), old.as_deref(), &plan.new, &same);
    card.front.set("path", &plan.new.to_string_lossy());
    folder::set_former_paths(&mut card.front, &former);
    store::write_atomic(&pm, &card.render()).with_context(|| format!("the folder of {} was not changed (nothing was stopped)", p.name))?;

    let mut problems = vec![];
    if let Err(e) = note_tasks(p, who, &format!("project folder changed: {} → {}", plan.old_shown(), plan.new.display())) {
        problems.push(format!("History of the tasks was not written: {e:#}"));
    }
    if let Some(old) = &plan.old {
        let to = |dir: &Path| {
            let is_dir = |d: &Path| d.is_dir();
            folder::follow(dir, old, &plan.new, &is_dir).or_else(|| folder::follow(&real(dir), &real(old), &plan.new, &is_dir))
        };
        if let Err(e) = crate::session::move_terminals(&p.dir.join("terminals.json"), &to) {
            problems.push(format!("saved terminals keep their folders: {e:#}"));
        }
    }
    // before the stop: typed in the project's own terminal, the stop may end this process too
    let (done, failed) = plan.memory.apply();
    problems.extend(failed);
    stop(&p.name);
    Ok(Applied { done, problems })
}

/// A History line on every open task whose lead may resume.
fn note_tasks(p: &Project, who: &str, text: &str) -> Result<()> {
    let mut t = Tracker::load(p.clone())?;
    let ids: Vec<String> = t
        .tasks()
        .filter(|c| !matches!(c.status().as_str(), "done" | "failed" | "cancelled"))
        .filter(|c| c.front.get("lead_session").is_some())
        .map(|c| c.id())
        .collect();
    for id in ids {
        t.update_locked(&id, |c| hist(c, who, text))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "folder_tests.rs"]
mod tests;
