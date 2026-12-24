#![allow(unused_imports)]
use super::*;
use crate::adapters::{Git, RealGit};

/// Where the lead starts and where it works: `cwd` is always the project folder (so the project's
/// commands, skills and hooks load), `work` is the folder the lead edits.
pub(super) struct Workspace {
    pub(super) cwd: PathBuf,
    pub(super) work: PathBuf,
    /// `copy` mode: (source repo, copy) pairs to create, and files to copy in.
    pub(super) repos: Vec<(PathBuf, PathBuf)>,
    pub(super) files: Vec<String>,
    /// `workspace: copy` is configured (the lead may still work in place, see `choose_workspace`).
    pub(super) copy: bool,
    /// a many-repo project and the card has not chosen its repos yet: no copies and no fetch are
    /// made; the lead picks `repos:` and runs `tf workspace` (see LEAD.md)
    pub(super) lazy: bool,
    /// (repos the card selected, repos the project has) when the card narrows them
    pub(super) selected: Option<(usize, usize)>,
    /// the card says `repos: none`: the task needs no code; no copy, no fetch, no git calls
    pub(super) none: bool,
}

/// A project with more repos than this makes the lead choose its repos before any copy is made.
pub(super) const LAZY_REPOS: usize = 5;

/// `repos: none` on a card: the task needs no code (no copy, no fetch, no git).
pub const REPOS_NONE: &str = "none";

/// Canonical form of one `repos:` name: the exact repo name, else the one repo whose last path
/// component equals it (`billing-api` → `repo/billing-api`). Unknown or ambiguous: an error naming
/// only the closest candidates, never the whole list.
pub(super) fn canon_repo(all: &[String], name: &str) -> std::result::Result<String, String> {
    if all.iter().any(|r| r == name) {
        return Ok(name.to_string());
    }
    let last = |r: &str| r.rsplit('/').next().unwrap_or(r).to_string();
    let by_last: Vec<&String> = all.iter().filter(|r| last(r) == name).collect();
    match by_last.len() {
        1 => return Ok(by_last[0].clone()),
        n if n > 1 => {
            let c: Vec<&str> = by_last.iter().map(|r| r.as_str()).collect();
            return Err(format!("repo {name} is ambiguous; use one of: {}", c.join(", ")));
        }
        _ => {}
    }
    let lname = name.to_lowercase();
    let mut cand: Vec<&String> = all
        .iter()
        .filter(|r| {
            let l = r.to_lowercase();
            l.contains(&lname) || lname.contains(&last(&l))
        })
        .collect();
    if cand.is_empty() {
        // fall back to the closest by shared prefix length of the last component
        let common = |r: &String| last(r).chars().zip(name.chars()).take_while(|(a, b)| a == b).count();
        let best = all.iter().map(common).max().unwrap_or(0);
        if best >= 2 {
            cand = all.iter().filter(|r| common(r) == best).collect();
        }
    }
    cand.truncate(5);
    if cand.is_empty() {
        Err(format!("unknown repo {name}; the project has {} repos (see `repos:` in PROJECT.md)", all.len()))
    } else {
        Err(format!("unknown repo {name}; did you mean {}?", cand.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", ")))
    }
}

/// Canonicalizes a list of `repos:` names against the project's repos (`*` is kept as is).
pub fn canon_repos(all: &[String], names: &[String]) -> std::result::Result<Vec<String>, String> {
    // `none` = the task needs no code; it stands alone
    if names.iter().any(|n| n == REPOS_NONE) {
        return if names.len() == 1 {
            Ok(vec![REPOS_NONE.to_string()])
        } else {
            Err("repos: `none` cannot be combined with repo names".into())
        };
    }
    let mut out: Vec<String> = vec![];
    for n in names {
        let c = if n == "*" { n.clone() } else { canon_repo(all, n)? };
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// The project's repo names as `repos:` on a card expects them, if they can be worked out.
pub fn project_repo_names(p: &tf_core::store::Project) -> Option<Vec<String>> {
    resolve_repos(p.path.as_deref()?, p.card.front.get_list("repos")).ok().map(|r| r.0)
}

/// Applies a card's `repos:` to the project's repos: only those named are kept (project order).
/// `*` (what `tf set repos=all` stores) and an empty list keep all of them. An unknown name is an
/// error; a short name works when it matches one repo's last path component.
pub(super) fn narrow_repos(kept: Vec<(String, PathBuf)>, only: &[String], id: &str) -> Result<Vec<(String, PathBuf)>> {
    if only.is_empty() || only.iter().any(|o| o == "*") {
        return Ok(kept);
    }
    let names: Vec<String> = kept.iter().map(|(r, _)| r.clone()).collect();
    let only = canon_repos(&names, only)
        .map_err(|e| anyhow::anyhow!("card {id}: repos: {e}; fix `repos:` on the card (`tf set {id} repos=…`)"))?;
    Ok(kept.into_iter().filter(|(r, _)| only.contains(r)).collect())
}

/// The "project folder is in use" lock of `workspace: copy`: a file in the tracker folder (never in
/// the repo) with `T-N pid`. Held by the run that works in the project folder; released on drop.
pub(crate) struct ProjectLock(PathBuf);

impl Drop for ProjectLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn lock_path(t: &Tracker) -> PathBuf {
    t.project.dir.join("workspace.lock")
}

/// Who holds the project folder right now: `(task, pid)`, only if that process is alive.
pub(crate) fn lock_holder(path: &Path) -> Option<(String, u32)> {
    let s = fs::read_to_string(path).ok()?;
    let mut it = s.split_whitespace();
    let (task, pid) = (it.next()?.to_string(), it.next()?.parse::<u32>().ok()?);
    pid_alive(pid).then_some((task, pid))
}

/// Takes the lock if nobody else (alive) holds it. A lock of a dead process is taken over.
pub(crate) fn try_lock(path: &Path, id: &str) -> Option<ProjectLock> {
    for _ in 0..2 {
        match fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{id} {}", std::process::id());
                return Some(ProjectLock(path.to_path_buf()));
            }
            Err(_) => match lock_holder(path) {
                Some((task, pid)) if !(task == id && pid == std::process::id()) => return None,
                _ => {
                    let _ = fs::remove_file(path);
                }
            },
        }
    }
    None
}

/// `copy` mode, per run: a task that already has its copy keeps using it. Otherwise, if no other
/// lead is working in the project folder, this lead works there itself (and holds the lock): no
/// copy is made. Only when another lead holds the folder does this one get its own copy.
/// `dry` only looks, it never takes the lock. Returns the lock to hold for the whole run.
pub(super) fn choose_workspace(t: &Tracker, id: &str, w: &mut Workspace, dry: bool) -> Option<ProjectLock> {
    if !w.copy || w.repos.iter().all(|(_, d)| d.join(".git").exists()) {
        return None;
    }
    let path = lock_path(t);
    let lock = if dry { lock_holder(&path).is_none().then(|| ProjectLock(PathBuf::new())) } else { try_lock(&path, id) };
    let lock = lock?;
    w.work = w.cwd.clone();
    w.repos.clear();
    w.files.clear();
    if dry {
        None
    } else {
        Some(lock)
    }
}

/// Git repos one or two levels below `p` (a repo is not searched further), as paths relative to `p`.
pub fn detect_repos(p: &Path) -> Vec<String> {
    pub(super) fn subdirs(d: &Path) -> Vec<(String, PathBuf)> {
        let mut v: Vec<_> = fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok().map(|n| (n, e.path())))
            .filter(|(n, _)| !n.starts_with('.') && !matches!(n.as_str(), "node_modules" | "target" | "workspaces"))
            .collect();
        v.sort();
        v
    }
    let mut found = vec![];
    for (n1, d1) in subdirs(p) {
        if d1.join(".git").exists() {
            found.push(n1);
            continue;
        }
        for (n2, d2) in subdirs(&d1) {
            if d2.join(".git").exists() {
                found.push(format!("{n1}/{n2}"));
            }
        }
    }
    found
}

/// The repos `workspace: copy` works on, and whether they were found automatically: `repos:` as
/// configured, else `.` when the project folder is a git repo, else the repos found below it.
pub fn resolve_repos(p: &Path, configured: Vec<String>) -> Result<(Vec<String>, bool)> {
    if !configured.is_empty() {
        return Ok((configured, false));
    }
    if p.join(".git").exists() {
        return Ok((vec![".".into()], false));
    }
    let found = detect_repos(p);
    if found.is_empty() {
        bail!(
            "workspace: copy needs git repos, but {} is not a git repo and none was found one or two levels inside it. \
             Write `repos: [path/to/repo]` in PROJECT.md (paths inside the project folder), or set workspace: in_place",
            p.display()
        );
    }
    Ok((found, true))
}

/// File-level check of one `repos:` entry: a path inside the project that exists and has `.git`.
pub(super) fn check_repo(r: &str, src: &Path) -> Result<()> {
    if !src.is_dir() {
        bail!("repos: {r}: {} does not exist; fix the path in `repos:` in PROJECT.md or remove it", src.display());
    }
    if !src.join(".git").exists() {
        bail!("repos: {r}: {} is not a git repository (no .git); run `git init` there or remove it from `repos:`", src.display());
    }
    Ok(())
}

/// A checkout whose `.git` file points to a missing git dir (a removed / pruned worktree):
/// a description of the problem, else None.
pub(super) fn broken_git_dir(src: &Path) -> Option<String> {
    let dot = src.join(".git");
    if dot.is_file() {
        let g = fs::read_to_string(&dot).ok()?.trim().strip_prefix("gitdir:")?.trim().to_string();
        let g = PathBuf::from(g);
        let g = if g.is_absolute() { g } else { src.join(g) };
        if !g.exists() {
            return Some(format!("git dir {} missing (broken worktree?)", g.display()));
        }
    }
    None
}

/// Identity of the git repository behind `src` without running git: the real (common) git dir.
/// Two folders with the same key share branches, so a branch can be checked out in only one of them.
pub(super) fn git_dir_key(src: &Path) -> PathBuf {
    let dot = src.join(".git");
    let mut dir = dot.clone();
    if dot.is_file() {
        if let Some(g) = fs::read_to_string(&dot).ok().and_then(|s| s.trim().strip_prefix("gitdir:").map(|g| PathBuf::from(g.trim()))) {
            dir = if g.is_absolute() { g } else { src.join(g) };
        }
    }
    if let Ok(c) = fs::read_to_string(dir.join("commondir")) {
        dir = dir.join(c.trim());
    }
    dir.canonicalize().unwrap_or(dir)
}

/// Whether `src` has a git dir with a HEAD, checked on the files (no git process).
pub(super) fn git_dir_usable(src: &Path) -> bool {
    let dot = src.join(".git");
    let mut dir = dot.clone();
    if dot.is_file() {
        match fs::read_to_string(&dot).ok().and_then(|s| s.trim().strip_prefix("gitdir:").map(|g| PathBuf::from(g.trim()))) {
            Some(g) => dir = if g.is_absolute() { g } else { src.join(g) },
            None => return false,
        }
    }
    dir.join("HEAD").is_file()
}

/// Each distinct git repository once. Auto-detected duplicates are skipped (the first stays); the
/// same repo listed twice in `repos:` is an error, since one branch can't be checked out twice.
pub(super) fn dedupe_repos(items: Vec<(String, PathBuf)>, auto: bool) -> Result<Vec<(String, PathBuf)>> {
    let mut out: Vec<(String, PathBuf, PathBuf)> = vec![];
    for (r, src) in items {
        let key = git_dir_key(&src);
        if let Some((first, _, _)) = out.iter().find(|(_, _, k)| *k == key) {
            if auto {
                continue;
            }
            bail!(
                "repos: {r} and {first} are the same git repository ({}); a branch can be checked out in only one folder. \
                 Keep one of them in `repos:` in PROJECT.md",
                key.display()
            );
        }
        out.push((r, src, key));
    }
    Ok(out.into_iter().map(|(r, s, _)| (r, s)).collect())
}

/// For the settings screen: what `workspace: copy` would use for this project, or what is wrong.
/// Looks at files only (cheap enough to call on every redraw).
pub fn copy_check(p: &Project) -> Result<String> {
    let Some(dir) = p.path.clone().filter(|d| d.is_dir()) else {
        bail!("project path does not exist");
    };
    let (repos, auto) = resolve_repos(&dir, p.card.front.get_list("repos"))?;
    let mut items = vec![];
    for r in &repos {
        if Path::new(r).is_absolute() || r.split('/').any(|c| c == "..") {
            bail!("repos: {r}: must be a path inside the project folder");
        }
        let src = if r == "." { dir.clone() } else { dir.join(r) };
        check_repo(r, &src)?;
        items.push((r.clone(), src));
    }
    let repos: Vec<String> = dedupe_repos(items, auto)?.into_iter().map(|(r, _)| r).collect();
    Ok(format!("copy of {}{}", repos.join(", "), if auto { " (found automatically)" } else { "" }))
}

/// Plans the workspace without changing anything on disk. `in_place`: the project folder.
/// `copy`: a folder per task outside the project, with a git worktree of every repo in `repos`
/// (default `.` when the project folder is itself a git repo) on branch `tf/T-N`.
pub(super) fn plan_workspace(t: &Tracker, id: &str) -> Result<Workspace> {
    let ws = t.project.card.front.get("workspace").unwrap_or_else(|| tf_core::settings::DEFAULT_WORKSPACE.into());
    let p = t.project.path.clone().context("PROJECT.md has no path")?;
    if !p.is_dir() {
        bail!("project path does not exist: {}", p.display());
    }
    let only = t.get(id).map(|c| c.front.get_list("repos")).unwrap_or_default();
    if only.len() == 1 && only[0] == REPOS_NONE && (ws == "in_place" || ws == "copy") {
        let work = if ws == "copy" { t.project.dir.join("workspaces").join(id) } else { p.clone() };
        return Ok(Workspace { cwd: p, work, repos: vec![], files: vec![], copy: ws == "copy", lazy: false, selected: None, none: true });
    }
    if ws == "in_place" {
        return Ok(Workspace {
            cwd: p.clone(),
            work: p,
            repos: vec![],
            files: vec![],
            copy: false,
            lazy: false,
            selected: None,
            none: false,
        });
    }
    if ws != "copy" {
        bail!("workspace: {ws} is not supported (use in_place or copy)");
    }
    let method = t.project.card.front.get("copy_method").unwrap_or_else(|| tf_core::settings::DEFAULT_COPY_METHOD.into());
    if method != "worktree" {
        bail!("copy_method: {method} is not supported yet (only worktree)");
    }
    let (repos, auto) = resolve_repos(&p, t.project.card.front.get_list("repos"))?;
    let root = t.project.dir.join("workspaces").join(id);
    // files only until the card's repos are known: no git call, no .git check for repos the task
    // does not use (a project can have 100+ folders; a broken unused one must not matter)
    let mut items = vec![];
    for r in &repos {
        if Path::new(r).is_absolute() || r.split('/').any(|c| c == "..") {
            bail!("repos: {r}: must be a path inside the project folder");
        }
        items.push((r.clone(), if r == "." { p.clone() } else { p.join(r) }));
    }
    let kept = dedupe_repos(items, auto)?;
    // a card may narrow the copy (and the fetch) to some of the project's repos: `repos: [a, b]`
    let total = kept.len();
    let lazy = only.is_empty() && total > LAZY_REPOS;
    let kept = if lazy { vec![] } else { narrow_repos(kept, &only, id)? };
    for (r, src) in &kept {
        check_repo(r, src)?;
        if !git_dir_usable(src) {
            bail!("repos: {r}: {} is not a usable git repository (its git dir or HEAD is missing; `git -C {} status` fails); fix it or remove it from `repos:`", src.display(), src.display());
        }
    }
    let selected = (!only.is_empty() && !only.iter().any(|o| o == "*")).then_some((kept.len(), total));
    let pairs = kept.into_iter().map(|(r, src)| (src, if r == "." { root.clone() } else { root.join(&r) })).collect();
    let files = t.project.card.front.get_list("copy_files");
    Ok(Workspace { cwd: p, work: root, repos: pairs, files, copy: true, lazy, selected, none: false })
}

/// `tf workspace T-N`: creates the copies (fetch + worktree) of the repos the card selected, for a
/// task that started without any (many-repo project). Returns the work path.
pub fn make_workspace(t: &Tracker, id: &str) -> Result<PathBuf> {
    let id = normalize_id(id);
    let ws = plan_workspace(t, &id)?;
    if !ws.copy {
        bail!("{id}: workspace is not `copy` in this project; the work path is {}", ws.work.display());
    }
    if ws.none {
        bail!("{id}: the card says `repos: none`: run `tf set {id} repos=a,b` (or `repos=all`) first");
    }
    if ws.lazy {
        bail!("{id}: no repos chosen yet: run `tf set {id} repos=a,b` (or `repos=all`) first");
    }
    let base = t.get(&id)?.front.get("base");
    ensure_copy(&RealGit, &ws, &id, base.as_deref())?;
    Ok(ws.work)
}

/// The folder where `branch` is checked out in a worktree of `src`'s repository, if any.
pub(super) fn branch_worktree(g: &dyn Git, src: &Path, branch: &str) -> Option<PathBuf> {
    let out = git(g, src, &["worktree", "list", "--porcelain"]).ok()?;
    let want = format!("branch refs/heads/{branch}");
    let mut path = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if line == want {
            return path;
        }
    }
    None
}

/// Creates the task's copy (worktree per repo on `tf/<id>`, then `copy_files`). Existing copies
/// are reused as they are, never overwritten.
pub(super) fn ensure_copy(g: &dyn Git, w: &Workspace, id: &str, base: Option<&str>) -> Result<()> {
    let branch = format!("tf/{id}");
    for (src, dest) in &w.repos {
        if dest.join(".git").exists() {
            continue;
        }
        if dest.exists() && fs::read_dir(dest).map(|mut d| d.next().is_some()).unwrap_or(true) && dest != &w.work {
            bail!("{} exists but is not a git worktree; move it away or fix it", dest.display());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let d = dest.to_string_lossy().to_string();
        let have_branch = git(g, src, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
        let _ = fetch_repo(g, src, FETCH_FRESH, FETCH_TIMEOUT);
        let res = if have_branch {
            git(g, src, &["worktree", "add", &d, &branch])
        } else if let Some(def) = base_ref(g, src, base) {
            git(g, src, &["worktree", "add", "-b", &branch, &d, &def])
        } else if let Some(b) = base.filter(|b| !b.is_empty()) {
            bail!("the card says `base: {b}` but origin/{b} does not exist in {}", src.display())
        } else {
            git(g, src, &["worktree", "add", "-b", &branch, &d])
        };
        res.with_context(|| {
            let busy = branch_worktree(g, src, &branch).filter(|p| p != dest);
            let hint = match busy {
                Some(p) => format!(
                    "branch {branch} is checked out in {}. If that is this task's copy, remove the duplicate entry from `repos:`; \
                     otherwise run `tf cleanup {id}` (keeps copies with uncommitted work) or `git -C {} worktree remove <folder>` / `git -C {} worktree prune`, then resume the task",
                    p.display(), src.display(), src.display()
                ),
                None => format!("check `git -C {} worktree list`; `git -C {} worktree prune` clears copies removed by hand, then resume the task", src.display(), src.display()),
            };
            format!("could not create the copy of {} on branch {branch}: {hint}", src.display())
        })?;
    }
    let project = &w.cwd;
    for f in &w.files {
        let (from, to) = (project.join(f), w.work.join(f));
        if from.is_file() && !to.exists() {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&from, &to).with_context(|| format!("copy_files: {f}"))?;
        }
    }
    Ok(())
}

/// The worktrees below a task's copy folder (a folder with `.git`; not searched further down), at most 4 levels deep.
/// Every folder looked at goes to `dirs`, so the empty ones can be removed afterwards.
pub(super) fn copies_in(dir: &Path, depth: usize, found: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) {
    if dir.join(".git").exists() {
        found.push(dir.to_path_buf());
        return;
    }
    if depth >= 4 {
        return;
    }
    let mut subs: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subs.sort();
    for s in subs {
        dirs.push(s.clone());
        copies_in(&s, depth + 1, found, dirs);
    }
}

/// The tasks of a project that have their own copy made from a repo `from` accepts (by the git dir
/// the copy points to, which works when that repo is gone): (task, copy).
pub fn copies_made_from(project_dir: &Path, from: &dyn Fn(&Path) -> bool) -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    for e in fs::read_dir(project_dir.join("workspaces")).into_iter().flatten().flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        let (mut found, mut dirs) = (vec![], vec![]);
        copies_in(&e.path(), 0, &mut found, &mut dirs);
        let hit = found.into_iter().find(|copy| {
            let text = fs::read_to_string(copy.join(".git")).unwrap_or_default();
            text.trim().strip_prefix("gitdir:").is_some_and(|g| from(&copy.join(g.trim())))
        });
        out.extend(hit.map(|copy| (id, copy)));
    }
    out.sort_by_key(|(id, _)| tf_core::store::id_key(id));
    out
}

/// The checkout the worktree `copy` was made from (to run `git worktree remove` in): the parent of
/// the common git dir, or the common git dir itself for a bare repo. `copy` itself if unknown.
pub(super) fn copy_source(copy: &Path) -> PathBuf {
    let key = git_dir_key(copy);
    if key.file_name().is_some_and(|n| n == ".git") {
        if let Some(p) = key.parent() {
            return p.to_path_buf();
        }
    }
    if key.is_dir() {
        key
    } else {
        copy.to_path_buf()
    }
}

/// Removes the task's copy after the task is closed: `git worktree remove` per repo, then the
/// task folder if it is empty. The branch `tf/T-N` is always kept (it holds the work, and the PR
/// needs it). A copy with uncommitted changes is kept unless `force`. Returns what was done.
pub fn cleanup_copy(t: &Tracker, id: &str, force: bool) -> Result<Vec<String>> {
    let id = normalize_id(id);
    let mut out = vec![];
    let g: &dyn Git = &RealGit;
    if t.project.card.front.get("workspace").as_deref() != Some("copy") {
        return Ok(out);
    }
    // works from what is in the task's folder, not from a plan of the whole project
    let root = t.project.dir.join("workspaces").join(&id);
    let mut found = vec![];
    let mut dirs = vec![root.clone()];
    copies_in(&root, 0, &mut found, &mut dirs);
    let repos: Vec<(PathBuf, PathBuf)> = found.into_iter().map(|d| (copy_source(&d), d)).collect();
    let ws = Workspace { cwd: root.clone(), work: root, repos, files: vec![], copy: true, lazy: false, selected: None, none: false };
    // each repo is independent, so remove the worktrees in parallel (a project can have 100+);
    // results are joined in repo order so the History lines stay stable
    let todo: Vec<&(PathBuf, PathBuf)> = ws.repos.iter().filter(|(_, dest)| dest.join(".git").exists()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<String>>> = todo.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|sc| {
        for _ in 0..todo.len().min(8) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some((src, dest)) = todo.get(i) else { break };
                let d = dest.to_string_lossy().to_string();
                let mut args = vec!["worktree", "remove"];
                if force {
                    args.push("--force");
                }
                args.push(&d);
                let m = match git(g, src, &args) {
                    Ok(_) => format!("removed copy {} (branch tf/{id} kept)", dest.display()),
                    Err(e) => format!("kept copy {}: {e:#} (commit/discard there, or `tf cleanup {id} --force`)", dest.display()),
                };
                *results[i].lock().unwrap() = Some(m);
            });
        }
    });
    out.extend(results.into_iter().filter_map(|m| m.into_inner().unwrap()));
    // only removes empty folders; a kept copy keeps its parents
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = fs::remove_dir(&d);
    }
    Ok(out)
}

/// Cleanup of a closed task, recorded in History. Best effort: never fails the caller.
/// A task with `delivery.after_accept` steps is cleaned only once delivered, since delivery
/// may need the copy.
pub fn cleanup_closed(t: &mut Tracker, id: &str) {
    let _s = tf_core::trace::span("cleanup").task(id);
    if in_place(&t.project) {
        return;
    }
    let delivered = t.get(id).ok().and_then(|c| c.front.get("delivered")).as_deref() == Some("yes");
    if !after_accept_steps(t, id).is_empty() && !delivered {
        return;
    }
    if BACKGROUND_CLEANUP.load(std::sync::atomic::Ordering::Relaxed) {
        // the TUI: the card is already Done; git runs on its own thread and the result lands in History
        let (project, id) = (t.project.clone(), id.to_string());
        std::thread::spawn(move || {
            let _s = tf_core::trace::span("cleanup.bg").task(&id);
            if let Ok(mut t) = Tracker::load(project) {
                cleanup_and_note(&mut t, &id);
            }
        });
    } else {
        cleanup_and_note(t, id);
    }
}

/// Set by the TUI: closing a task must not wait for git, so its cleanup runs on a thread.
pub static BACKGROUND_CLEANUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn cleanup_and_note(t: &mut Tracker, id: &str) {
    if let Ok(msgs) = cleanup_copy(t, id, false) {
        if !msgs.is_empty() {
            if let Ok(c) = t.get_mut(id) {
                for m in msgs {
                    c.append("History", &format!("- {} tf: {m}", now_short()));
                }
                let _ = t.save(id);
            }
        }
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    pub(super) fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-copy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    pub(super) fn card_repos_narrow_the_projects_repos() {
        let all: Vec<(String, PathBuf)> = ["a", "b", "c"].iter().map(|r| (r.to_string(), PathBuf::from(r))).collect();
        let names = |v: Vec<(String, PathBuf)>| v.into_iter().map(|(r, _)| r).collect::<Vec<_>>();
        // narrowing keeps the project's order
        assert_eq!(names(narrow_repos(all.clone(), &["c".into(), "a".into()], "T-1").unwrap()), vec!["a", "c"]);
        // empty = all; `*` (tf set repos=all) = all
        assert_eq!(names(narrow_repos(all.clone(), &[], "T-1").unwrap()), vec!["a", "b", "c"]);
        assert_eq!(names(narrow_repos(all.clone(), &["*".into()], "T-1").unwrap()), vec!["a", "b", "c"]);
        // an unknown name is an error that names the valid ones
        let e = format!("{:#}", narrow_repos(all, &["a".into(), "zzz".into()], "T-1").unwrap_err());
        assert!(e.contains("unknown repo zzz"), "{e}");
    }

    #[test]
    pub(super) fn short_repo_names_resolve_by_last_path_component() {
        let all: Vec<String> = ["repo/billing-api", "repo/billing-web", "tools/x", "other/x"].iter().map(|s| s.to_string()).collect();
        // exact and short names; stored canonical, deduplicated, `*` kept
        assert_eq!(
            canon_repos(&all, &["billing-api".into(), "repo/billing-api".into(), "tools/x".into()]).unwrap(),
            vec!["repo/billing-api", "tools/x"]
        );
        assert_eq!(canon_repos(&all, &["*".into()]).unwrap(), vec!["*"]);
        // ambiguous: only the candidates
        let e = canon_repos(&all, &["x".into()]).unwrap_err();
        assert!(e.contains("ambiguous") && e.contains("tools/x, other/x") && !e.contains("billing"), "{e}");
        // unknown: a suggestion, not the whole list
        let e = canon_repos(&all, &["billing-ap".into()]).unwrap_err();
        assert!(e.contains("did you mean repo/billing-api"), "{e}");
        // narrowing accepts a short name
        let kept: Vec<(String, PathBuf)> = all.iter().map(|r| (r.clone(), PathBuf::from(r))).collect();
        let n = narrow_repos(kept, &["billing-api".into()], "T-1").unwrap();
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].0, "repo/billing-api");
    }

    #[test]
    pub(super) fn finds_repos_one_and_two_levels_down() {
        let d = tmp("detect");
        fs::create_dir_all(d.join("repo/app/.git")).unwrap();
        fs::create_dir_all(d.join("repo/lib/.git")).unwrap();
        fs::create_dir_all(d.join("tool/.git")).unwrap();
        fs::create_dir_all(d.join("tool/inner/.git")).unwrap(); // inside a repo: not searched
        fs::create_dir_all(d.join("docs/notes")).unwrap();
        fs::create_dir_all(d.join("node_modules/x/.git")).unwrap();
        assert_eq!(detect_repos(&d), vec!["repo/app", "repo/lib", "tool"]);
        let (r, auto) = resolve_repos(&d, vec![]).unwrap();
        assert!(auto && r.len() == 3);
        let (r, auto) = resolve_repos(&d, vec!["tool".into()]).unwrap();
        assert!(!auto && r == vec!["tool"]);
        fs::create_dir_all(d.join(".git")).unwrap();
        assert_eq!(resolve_repos(&d, vec![]).unwrap(), (vec![".".to_string()], false));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn bounded_command_is_killed_on_timeout_and_has_no_stdin() {
        let mut c = Command::new("sleep");
        c.arg("5");
        let e = run_bounded(c, std::time::Duration::from_millis(200)).unwrap_err().to_string();
        assert!(e.contains("timed out"), "{e}");
        let c = Command::new("cat"); // would block forever on an open stdin
        let (ok, out, _) = run_bounded(c, std::time::Duration::from_secs(5)).unwrap();
        assert!(ok && out.is_empty());
    }

    #[test]
    pub(super) fn says_what_to_do_when_nothing_found_or_broken() {
        let d = tmp("errors");
        let e = resolve_repos(&d, vec![]).unwrap_err().to_string();
        assert!(e.contains("repos: [") && e.contains("in_place"), "{e}");
        let e = check_repo("a", &d.join("a")).unwrap_err().to_string();
        assert!(e.contains("does not exist") && e.contains("fix the path"), "{e}");
        fs::create_dir_all(d.join("b")).unwrap();
        let e = check_repo("b", &d.join("b")).unwrap_err().to_string();
        assert!(e.contains("git init"), "{e}");
        fs::create_dir_all(d.join("c/.git")).unwrap();
        assert!(check_repo("c", &d.join("c")).is_ok());
        let _ = fs::remove_dir_all(&d);
    }

    pub(super) fn sh(dir: &Path, args: &[&str]) {
        let o = Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    pub(super) fn repo(d: &Path) {
        fs::create_dir_all(d).unwrap();
        sh(d, &["init", "-q", "-b", "main"]);
        sh(d, &["commit", "-q", "--allow-empty", "-m", "i"]);
    }

    /// A project of `n` real repos plus one broken worktree (`zbroken`), a card T-1 with `repos:`.
    pub(super) fn many(name: &str, n: usize, card_repos: &str) -> (Tracker, PathBuf) {
        let d = tmp(name);
        let proj = d.join("proj");
        for i in 0..n {
            repo(&proj.join(format!("r{i}")));
        }
        fs::create_dir_all(proj.join("zbroken")).unwrap();
        fs::write(proj.join("zbroken/.git"), "gitdir: /nonexistent/x/.git/worktrees/zbroken\n").unwrap();
        let tdir = d.join("tracker");
        fs::create_dir_all(tdir.join("tasks")).unwrap();
        let md = "---\nname: p\nworkspace: copy\n---\n".to_string();
        let card = tf_core::Card::parse(tdir.join("PROJECT.md"), &md).unwrap();
        let project = Project { name: "p".into(), dir: tdir.clone(), path: Some(proj), card };
        fs::write(tdir.join("tasks/T-1.md"), format!("---\nid: T-1\ntitle: x\nstatus: in_progress\n{card_repos}---\n\n## History\n"))
            .unwrap();
        (Tracker::load(project).unwrap(), d)
    }

    #[test]
    pub(super) fn plan_narrows_before_validating_and_ignores_broken_unused_repos() {
        let (t, d) = many("plan-narrow", 6, "repos: [r1]\n");
        let ws = plan_workspace(&t, "T-1").unwrap();
        assert_eq!(ws.repos.len(), 1);
        assert!(ws.repos[0].0.ends_with("r1"));
        // the same project with the broken one selected is a clear error
        let (t, d2) = many("plan-broken", 6, "repos: [zbroken]\n");
        let e = format!("{:#}", plan_workspace(&t, "T-1").err().unwrap());
        assert!(e.contains("zbroken"), "{e}");
        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&d2);
    }

    #[test]
    pub(super) fn repos_none_needs_no_code_and_gives_way_to_names() {
        // `zbroken` would fail any validation or git call: none must not touch the repos at all
        let (t, d) = many("plan-none", 6, "repos: [none]\n");
        let ws = plan_workspace(&t, "T-1").unwrap();
        assert!(ws.none && !ws.lazy && ws.repos.is_empty());
        assert!(!ws.work.exists(), "no copy is made");
        assert!(make_workspace(&t, "T-1").unwrap_err().to_string().contains("repos: none"));
        // names later replace it: tf workspace creates the worktrees
        let p = t.project.dir.join("tasks/T-1.md");
        let c = fs::read_to_string(&p).unwrap().replace("repos: [none]", "repos: [r1]");
        fs::write(&p, c).unwrap();
        let t = Tracker::load(t.project.clone()).unwrap();
        let w = make_workspace(&t, "T-1").unwrap();
        assert!(w.join("r1/.git").exists());
        let _ = fs::remove_dir_all(&d);
        // none is rejected when mixed with names, accepted alone
        let all: Vec<String> = vec!["a".into(), "b".into()];
        assert_eq!(canon_repos(&all, &["none".into()]).unwrap(), vec!["none"]);
        assert!(canon_repos(&all, &["none".into(), "a".into()]).unwrap_err().contains("cannot be combined"));
    }

    #[test]
    pub(super) fn lazy_plan_makes_no_git_calls() {
        let (t, d) = many("plan-lazy", 6, "");
        // plan_workspace only reads files here (the broken `zbroken` repo would fail any validation)
        let ws = plan_workspace(&t, "T-1").unwrap();
        assert!(ws.lazy && ws.repos.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn cleanup_works_from_the_task_folder_and_keeps_dirty_copies() {
        let (t, d) = many("cleanup-folder", 3, "repos: [r0, r1]\n");
        let ws = plan_workspace(&t, "T-1").unwrap();
        ensure_copy(&RealGit, &ws, "T-1", None).unwrap();
        let root = t.project.dir.join("workspaces/T-1");
        fs::write(root.join("r1/dirty.txt"), "x").unwrap();
        let msgs = cleanup_copy(&t, "T-1", false).unwrap();
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(msgs.iter().any(|m| m.starts_with("removed copy") && m.contains("r0")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.starts_with("kept copy") && m.contains("r1")), "{msgs:?}");
        assert!(!root.join("r0").exists() && root.join("r1/dirty.txt").exists());
        // the branch stays in the source repo
        let proj = t.project.path.clone().unwrap();
        sh(&proj.join("r0"), &["rev-parse", "--verify", "refs/heads/tf/T-1"]);
        let msgs = cleanup_copy(&t, "T-1", true).unwrap();
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(!root.exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn repos_sharing_one_git_dir_are_used_once() {
        let d = tmp("shared");
        repo(&d.join("argocd"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(d.join("argocd"), d.join("argocd-idp")).unwrap();
        let items = || vec![("argocd".to_string(), d.join("argocd")), ("argocd-idp".to_string(), d.join("argocd-idp"))];
        let got = dedupe_repos(items(), true).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "argocd");
        let e = dedupe_repos(items(), false).unwrap_err().to_string();
        assert!(e.contains("argocd-idp") && e.contains("same git repository"), "{e}");
        // a linked worktree of the same repo also counts as the same repo
        sh(&d.join("argocd"), &["worktree", "add", "-q", "-b", "other", d.join("wt").to_str().unwrap()]);
        let items = vec![("argocd".to_string(), d.join("argocd")), ("wt".to_string(), d.join("wt"))];
        assert_eq!(dedupe_repos(items, true).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn git_state_and_copy_from_fresh_origin() {
        let d = tmp("gitstate");
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        repo(&origin);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        // origin moves on after the clone; the clone sits on another branch with a dirty file
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "new"]);
        sh(&clone, &["checkout", "-q", "-b", "t-9-other"]);
        fs::write(clone.join("mine.txt"), "x").unwrap();
        let notes = fetch_all(&RealGit, std::slice::from_ref(&clone), &mut |_, _| {});
        let st = git_state(&RealGit, &clone, "T-46", "Leads start: from the latest code!", None, notes[0].as_deref());
        assert!(st.contains("current branch: t-9-other"), "{st}");
        assert!(st.contains("origin/main; HEAD is 0 ahead, 1 behind"), "{st}");
        assert!(st.contains("mine.txt"), "{st}");
        assert!(st.contains("t-46-leads-start-from-the") && st.contains("local no; remote no"), "{st}");
        // the copy starts from the fetched origin/main, not from the clone's HEAD
        let dest = d.join("ws/T-46/clone");
        let w = Workspace {
            cwd: d.clone(),
            work: d.join("ws/T-46"),
            repos: vec![(clone.clone(), dest.clone())],
            files: vec![],
            copy: true,
            lazy: false,
            selected: None,
            none: false,
        };
        ensure_copy(&RealGit, &w, "T-46", None).unwrap();
        let want = git(&RealGit, &origin, &["rev-parse", "main"]).unwrap();
        assert_eq!(git(&RealGit, &dest, &["rev-parse", "HEAD"]).unwrap(), want);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn fetch_once_per_object_store_skip_fresh_and_survive_offline() {
        let d = tmp("fetchonce");
        let (origin, clone, wt) = (d.join("origin"), d.join("clone"), d.join("wt"));
        repo(&origin);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        sh(&clone, &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()]);
        // clone and its worktree share one object store: one fetch, both get the result
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "new"]);
        let mut calls = vec![];
        let notes = fetch_all(&RealGit, &[clone.clone(), wt.clone()], &mut |d, t| calls.push((d, t)));
        assert_eq!(notes, vec![None, None]);
        assert_eq!(calls.last(), Some(&(1, 1)), "{calls:?}");
        assert!(git(&RealGit, &clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap() == "1");
        // fresh FETCH_HEAD: no second fetch (a new origin commit stays unseen)
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "newer"]);
        assert_eq!(fetch_repo(&RealGit, &clone, FETCH_FRESH, FETCH_TIMEOUT), None);
        assert_eq!(git(&RealGit, &clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap(), "1");
        // stale threshold zero: fetches again
        assert_eq!(fetch_repo(&RealGit, &clone, std::time::Duration::ZERO, FETCH_TIMEOUT), None);
        assert_eq!(git(&RealGit, &clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap(), "2");
        // unreachable remote: a note, no panic, lock released
        fs::rename(&origin, d.join("gone")).unwrap();
        let note = fetch_repo(&RealGit, &clone, std::time::Duration::ZERO, FETCH_TIMEOUT).unwrap();
        assert!(note.contains("fetch failed"), "{note}");
        assert!(!git_dir_key(&clone).join("tf-fetch.lock").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn fetch_lock_cases_never_spin() {
        let d = tmp("fetchlock");
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        repo(&origin);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        let lock = git_dir_key(&clone).join("tf-fetch.lock");
        let z = std::time::Duration::ZERO;
        // broken worktree: quick note, no loop
        let bad = d.join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join(".git"), format!("gitdir: {}/nope/worktrees/bad\n", d.display())).unwrap();
        let t = std::time::Instant::now();
        let note = fetch_repo(&RealGit, &bad, z, FETCH_TIMEOUT).unwrap();
        assert!(note.contains("missing") && t.elapsed().as_secs() < 2, "{note}");
        assert!(git_state(&RealGit, &bad, "T-1", "x", None, None).contains("BROKEN"));
        // stale lock: taken over, fetch runs, lock released
        fs::write(&lock, "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let note = fetch_repo(&RealGit, &clone, z, std::time::Duration::from_millis(10));
        assert!(note.as_deref().is_none_or(|n| !n.contains("still running")), "{note:?}");
        assert!(!lock.exists());
        // lock held by another (kept fresh): waits, then returns 'still running' within the limit
        let stop = std::sync::atomic::AtomicBool::new(false);
        let note = std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = fs::write(&lock, "");
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            let t = std::time::Instant::now();
            let n = fetch_repo(&RealGit, &clone, z, std::time::Duration::from_secs(1));
            assert!(t.elapsed().as_secs() < 10);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            n
        });
        assert!(note.unwrap().contains("still running"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn base_branch_from_card_is_used() {
        let d = tmp("base");
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        repo(&origin);
        sh(&origin, &["checkout", "-q", "-b", "release/1.2"]);
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "rel"]);
        sh(&origin, &["checkout", "-q", "main"]);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        fetch_all(&RealGit, std::slice::from_ref(&clone), &mut |_, _| {});
        let st = git_state(&RealGit, &clone, "T-5", "Hotfix", Some("release/1.2"), None);
        assert!(st.contains("base branch (card `base:`): origin/release/1.2; HEAD is 0 ahead, 1 behind"), "{st}");
        let st = git_state(&RealGit, &clone, "T-5", "Hotfix", Some("nope"), None);
        assert!(st.contains("origin/nope does not exist") && st.contains("Needs input"), "{st}");
        let dest = d.join("ws/T-5/clone");
        let w = Workspace {
            cwd: d.clone(),
            work: d.join("ws/T-5"),
            repos: vec![(clone.clone(), dest.clone())],
            files: vec![],
            copy: true,
            lazy: false,
            selected: None,
            none: false,
        };
        ensure_copy(&RealGit, &w, "T-5", Some("release/1.2")).unwrap();
        assert_eq!(git(&RealGit, &dest, &["rev-parse", "HEAD"]).unwrap(), git(&RealGit, &origin, &["rev-parse", "release/1.2"]).unwrap());
        let w2 = Workspace { repos: vec![(clone.clone(), d.join("ws/T-6/clone"))], work: d.join("ws/T-6"), ..w };
        assert!(ensure_copy(&RealGit, &w2, "T-6", Some("nope")).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    pub(super) fn rerun_reuses_copy_and_busy_branch_is_explained() {
        let d = tmp("rerun");
        repo(&d.join("src"));
        let (src, dest) = (d.join("src"), d.join("ws/T-2/repo/src"));
        let w = Workspace {
            cwd: d.clone(),
            work: d.join("ws/T-2"),
            repos: vec![(src.clone(), dest.clone())],
            files: vec![],
            copy: true,
            lazy: false,
            selected: None,
            none: false,
        };
        ensure_copy(&RealGit, &w, "T-2", None).unwrap();
        fs::write(dest.join("work.txt"), "uncommitted").unwrap();
        ensure_copy(&RealGit, &w, "T-2", None).unwrap(); // existing copy: reused, untouched
        assert_eq!(fs::read_to_string(dest.join("work.txt")).unwrap(), "uncommitted");
        // a second folder for the same repo and branch: clear message, existing copy named
        let other = d.join("ws/T-2/repo/src-two");
        let w2 = Workspace { repos: vec![(src.clone(), other)], ..w };
        let e = format!("{:#}", ensure_copy(&RealGit, &w2, "T-2", None).unwrap_err());
        assert!(e.contains("is checked out in") && e.contains("tf cleanup T-2") && e.contains("worktree prune"), "{e}");
        let _ = fs::remove_dir_all(&d);
    }
}
