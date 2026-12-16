//! On-disk tracker: `$TASKFLOW_HOME` (default `~/.taskflow`) / projects / <name> /
//!   PROJECT.md, tasks/T-1.md, tasks/T-1/T-1.1.md, runs/

use crate::card::Card;
use crate::front::{quote_if_needed, Front};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    if let Ok(h) = std::env::var("TASKFLOW_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".taskflow")
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest)
    } else if p == "~" {
        PathBuf::from(std::env::var("HOME").unwrap_or_default())
    } else {
        PathBuf::from(p)
    }
}

pub fn now_short() -> String {
    chrono::Local::now().format("%m-%d %H:%M").to_string()
}
pub fn now_full() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

/// Atomic write: tmp + rename.
pub fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("no parent directory"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    pub path: Option<PathBuf>,
    pub card: Card,
}

impl Project {
    pub fn tasks_dir(&self) -> PathBuf {
        self.dir.join("tasks")
    }
    pub fn runs_dir(&self) -> PathBuf {
        self.dir.join("runs")
    }
}

pub fn list_projects() -> Result<Vec<Project>> {
    let root = home().join("projects");
    let mut out = vec![];
    let Ok(rd) = fs::read_dir(&root) else { return Ok(out) };
    for e in rd.flatten() {
        let pm = e.path().join("PROJECT.md");
        if !pm.exists() {
            continue;
        }
        let text = fs::read_to_string(&pm)?;
        let card = Card::parse(pm.clone(), &text)?;
        let name = card.front.get("name").unwrap_or_else(|| e.file_name().to_string_lossy().into());
        let path = card.front.get("path").map(|p| expand_tilde(&p));
        out.push(Project { name, dir: e.path(), path, card });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn init_project(name: &str, path: &str) -> Result<Project> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        bail!("bad project name: {name:?}");
    }
    let dir = home().join("projects").join(name);
    let pm = dir.join("PROJECT.md");
    if pm.exists() {
        bail!("project {name} already exists: {}", pm.display());
    }
    let text = format!(
        "---\nname: {name}\npath: {path}\nworkspace: in_place      # in_place | copy\nmax_leads: 1\nlead_model: opus\nlead_effort: default\nlead_advisor: off\npr: on               # on | off: the lead opens a PR when a task changed files in git\nworker_model: sonnet\nworker_effort: default\n# reviewer_model / reviewer_effort: unset = same as worker_*; sonnet / medium advised\nreviewer_model: worker\nreviewer_effort: worker\ndelivery:\n  before_review: []\n  after_accept: []\n---\n\n## Conventions\n(tests, linter, commit/PR rules: whatever the lead needs to know)\n"
    );
    fs::create_dir_all(dir.join("tasks"))?;
    fs::create_dir_all(dir.join("runs"))?;
    write_atomic(&pm, &text)?;
    find_project(Some(name))
}

/// Project resolution: explicit name → $TF_PROJECT → project whose path contains cwd → the only project.
pub fn find_project(name: Option<&str>) -> Result<Project> {
    let all = list_projects()?;
    if all.is_empty() {
        bail!("no projects yet. Create one: tf init <name> <path>");
    }
    let want = name.map(String::from).or_else(|| std::env::var("TF_PROJECT").ok());
    if let Some(w) = want {
        return all
            .into_iter()
            .find(|p| p.name == w)
            .ok_or_else(|| anyhow!("no project {w}"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        let mut best: Option<(usize, &Project)> = None;
        for p in &all {
            if let Some(pp) = &p.path {
                let pp = pp.canonicalize().unwrap_or(pp.clone());
                if cwd.starts_with(&pp) {
                    let n = pp.components().count();
                    if best.is_none_or(|(bn, _)| n > bn) {
                        best = Some((n, p));
                    }
                }
            }
        }
        if let Some((_, p)) = best {
            return Ok(p.clone());
        }
    }
    if all.len() == 1 {
        return Ok(all.into_iter().next().unwrap());
    }
    let names: Vec<_> = all.iter().map(|p| p.name.as_str()).collect();
    bail!("which project? pass -p <name> ({})", names.join(", "))
}

pub struct Tracker {
    pub project: Project,
    pub cards: Vec<Card>,
}

fn root_of(id: &str) -> &str {
    id.split('.').next().unwrap_or(id)
}

fn num(s: &str) -> u64 {
    s.parse().unwrap_or(0)
}

/// Ordering: T-2 < T-10, T-1.2 < T-1.10.
pub fn id_key(id: &str) -> Vec<u64> {
    id.trim_start_matches("T-").split('.').map(num).collect()
}

impl Tracker {
    pub fn load(project: Project) -> Result<Tracker> {
        let _s = crate::trace::span("card.load").min_ms(15);
        let mut cards = vec![];
        let td = project.tasks_dir();
        fs::create_dir_all(&td)?;
        let read_dir = |d: &Path, cards: &mut Vec<Card>| -> Result<()> {
            for e in fs::read_dir(d)?.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "md") {
                    let text = fs::read_to_string(&p)?;
                    cards.push(Card::parse(p, &text)?);
                }
            }
            Ok(())
        };
        read_dir(&td, &mut cards)?;
        for e in fs::read_dir(&td)?.flatten() {
            if e.path().is_dir() {
                read_dir(&e.path(), &mut cards)?;
            }
        }
        cards.sort_by_key(|c| id_key(&c.id()));
        Ok(Tracker { project, cards })
    }

    pub fn get(&self, id: &str) -> Result<&Card> {
        let id = normalize_id(id);
        self.cards.iter().find(|c| c.id() == id).ok_or_else(|| anyhow!("no task {id}"))
    }
    pub fn get_mut(&mut self, id: &str) -> Result<&mut Card> {
        let id = normalize_id(id);
        self.cards.iter_mut().find(|c| c.id() == id).ok_or_else(|| anyhow!("no task {id}"))
    }

    pub fn save(&self, id: &str) -> Result<()> {
        let c = self.get(id)?;
        write_atomic(&c.path, &c.render())
    }

    /// Read-modify-write of one card safe against a concurrent writer: takes a lock file next to
    /// the card, re-reads the card from disk (so a write made since this tracker loaded survives),
    /// applies `f`, saves, and refreshes the in-memory copy.
    pub fn update_locked(&mut self, id: &str, f: impl FnOnce(&mut Card)) -> Result<()> {
        let id = normalize_id(id);
        let path = self.get(&id)?.path.clone();
        let lock = path.with_extension("md.lock");
        let mut tries = 0;
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => break,
                Err(_) => {
                    tries += 1;
                    let stale = fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).is_some_and(|e| e.as_secs() > 10);
                    if stale || tries > 100 {
                        let _ = fs::remove_file(&lock);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
            }
        }
        let res = (|| -> Result<Card> {
            let mut c = Card::parse(path.clone(), &fs::read_to_string(&path)?)?;
            f(&mut c);
            write_atomic(&path, &c.render())?;
            Ok(c)
        })();
        let _ = fs::remove_file(&lock);
        let c = res?;
        *self.get_mut(&id)? = c;
        Ok(())
    }

    pub fn tasks(&self) -> impl Iterator<Item = &Card> {
        self.cards.iter().filter(|c| c.parent().is_none() && !c.id().contains('.'))
    }

    /// Tasks shown in lists: all but the archived ones.
    pub fn listed(&self) -> impl Iterator<Item = &Card> {
        self.tasks().filter(|c| !crate::archive::is_archived(c))
    }

    pub fn archived(&self) -> impl Iterator<Item = &Card> {
        self.tasks().filter(|c| crate::archive::is_archived(c))
    }

    pub fn children(&self, id: &str) -> Vec<&Card> {
        self.cards.iter().filter(|c| c.parent().as_deref() == Some(id)).collect()
    }

    /// All subtasks in a task's tree (any depth).
    pub fn subtree(&self, id: &str) -> Vec<&Card> {
        let pfx = format!("{id}.");
        self.cards.iter().filter(|c| c.id().starts_with(&pfx)).collect()
    }

    pub fn status_of(&self, id: &str) -> Option<String> {
        self.get(id).ok().map(|c| c.status())
    }

    /// Blockers that are not Done yet (missing ones included).
    pub fn open_blockers(&self, c: &Card) -> Vec<(String, String)> {
        c.blocked_by()
            .into_iter()
            .filter_map(|b| match self.status_of(&b) {
                Some(s) if s == "done" => None,
                Some(s) => Some((b, s)),
                None => Some((b, "missing".into())),
            })
            .collect()
    }

    /// ToDo tasks whose blockers are all Done: ready to hand to a lead.
    pub fn ready(&self) -> Vec<&Card> {
        self.tasks()
            .filter(|c| c.status() == "todo" && self.open_blockers(c).is_empty())
            .collect()
    }

    fn next_id(&self, parent: Option<&str>) -> String {
        match parent {
            None => {
                let m = self.tasks().map(|c| id_key(&c.id())[0]).max().unwrap_or(0);
                format!("T-{}", m + 1)
            }
            Some(p) => {
                let depth = p.matches('.').count() + 1;
                let m = self
                    .children(p)
                    .iter()
                    .filter_map(|c| id_key(&c.id()).get(depth).copied())
                    .max()
                    .unwrap_or(0);
                format!("{p}.{}", m + 1)
            }
        }
    }

    fn path_for(&self, id: &str) -> PathBuf {
        let td = self.project.tasks_dir();
        if id.contains('.') {
            td.join(root_of(id)).join(format!("{id}.md"))
        } else {
            td.join(format!("{id}.md"))
        }
    }

    /// Creates a task or subtask and returns its id. The file is created exclusively; on a race the next id is taken.
    pub fn create(&mut self, req: NewTask) -> Result<String> {
        if let Some(p) = &req.parent {
            self.get(p).with_context(|| format!("parent {p}"))?;
        }
        let parent = req.parent.as_deref();
        let mut id = self.next_id(parent);
        for _ in 0..50 {
            let path = self.path_for(&id);
            fs::create_dir_all(path.parent().unwrap())?;
            let text = render_new(&id, &req, &self.project);
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    f.write_all(text.as_bytes())?;
                    self.cards.push(Card::parse(path, &text)?);
                    return Ok(id);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // someone took this id concurrently: try the next one
                    let mut k = id_key(&id);
                    *k.last_mut().unwrap() += 1;
                    id = format!("T-{}", k.iter().map(u64::to_string).collect::<Vec<_>>().join("."));
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("could not allocate an id")
    }
}

pub fn normalize_id(id: &str) -> String {
    let id = id.trim();
    if id.starts_with("T-") {
        id.to_string()
    } else if id.starts_with("t-") {
        format!("T-{}", &id[2..])
    } else {
        format!("T-{id}")
    }
}

#[derive(Debug, Default, Clone)]
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub parent: Option<String>,
    pub blocked_by: Vec<String>,
    pub status: Option<String>,
    pub model: Option<String>,
    pub found_in: Option<String>,
    /// Branch the task's work starts from and the PR targets; unset = the repo's default branch.
    pub base: Option<String>,
    /// Narrow the task to some of the project's repos (empty = all).
    pub repos: Vec<String>,
    pub author: String,
    /// Which session filed it (`<project>/<name> · claude <id>`); empty = a plain shell.
    pub created_by: String,
}

fn render_new(id: &str, r: &NewTask, project: &Project) -> String {
    let mut fm = Front::default();
    fm.set_raw("id", id);
    fm.set("title", &r.title);
    let is_sub = r.parent.is_some();
    let status = r.status.clone().unwrap_or_else(|| if is_sub { "todo".into() } else { "backlog".into() });
    fm.set_raw("status", &status);
    if let Some(p) = &r.parent {
        fm.set_raw("parent", p);
    }
    fm.set_list("blocked_by", &r.blocked_by.iter().map(|b| normalize_id(b)).collect::<Vec<_>>());
    if is_sub {
        let m = r
            .model
            .clone()
            .or_else(|| project.card.front.get("worker_model"))
            .unwrap_or_else(|| "sonnet".into());
        fm.set_raw("model", &m);
        fm.set_raw("attempts", "0");
    } else {
        fm.set_raw("risk", "");
        fm.set_raw("outcome", "");
        fm.set_raw("found_in", r.found_in.as_deref().unwrap_or(""));
        fm.set_raw("base", r.base.as_deref().unwrap_or(""));
        if !r.repos.is_empty() {
            fm.set_list("repos", &r.repos);
        }
        let m = r
            .model
            .clone()
            .or_else(|| project.card.front.get("lead_model"))
            .unwrap_or_else(|| "opus".into());
        fm.set_raw("lead_model", &m);
        if r.model.is_some() {
            fm.set_raw("lead_model_pinned", "yes"); // explicit: auto model selection leaves it alone
        }
        fm.set_raw("delivery", "");
    }
    fm.set_raw("created", &quote_if_needed(&now_full()));
    if !r.created_by.is_empty() {
        fm.set("created_by", &r.created_by);
    }
    let desc = crate::text::demote_headings(r.description.trim());
    let desc = desc.as_str();
    let hist = format!("- {} {}: created", now_short(), r.author);
    let body = if is_sub {
        format!(
            "\n## Task\n{desc}\n\n## Acceptance\n\n## Result\n\n## Review\n\n## History\n{hist}\n"
        )
    } else {
        format!(
            "\n## Description\n{desc}\n\n## Acceptance\n\n## Plan\n\n## Questions\n\n## Decisions\n\n## History\n{hist}\n\n## Summary\n"
        )
    };
    let mut c = Card { path: PathBuf::new(), front: fm, body };
    c.body = c.body.replace("\n\n\n", "\n\n");
    c.render()
}

/// Subtask progress: (done, total).
pub fn progress(subs: &[&Card]) -> (usize, usize) {
    let done = subs.iter().filter(|c| c.status() == "done").count();
    (done, subs.len())
}

pub fn count_by<'a>(cards: impl Iterator<Item = &'a Card>) -> HashMap<String, usize> {
    let mut m = HashMap::new();
    for c in cards {
        *m.entry(c.status()).or_insert(0) += 1;
    }
    m
}
