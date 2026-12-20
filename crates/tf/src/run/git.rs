#![allow(unused_imports)]
use super::*;
use crate::adapters::Git;

pub(super) const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) use crate::adapters::git::run_bounded;

/// git, non-interactive (no credential/editor/pager prompts, stdin closed) and bounded in time,
/// so a stuck git shows an error instead of freezing `tf` or the TUI.
#[track_caller]
pub(super) fn git(g: &dyn Git, dir: &Path, args: &[&str]) -> Result<String> {
    git_for(g, dir, args, GIT_TIMEOUT)
}

#[track_caller]
pub(super) fn git_for(g: &dyn Git, dir: &Path, args: &[&str], limit: std::time::Duration) -> Result<String> {
    g.run(dir, args, limit)
}

pub(super) const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// A fetch younger than this (5 min) is not repeated (FETCH_HEAD's age).
pub(super) const FETCH_FRESH: std::time::Duration = std::time::Duration::from_secs(300);

pub(super) fn fetch_is_fresh(gitdir: &Path, fresh: std::time::Duration) -> bool {
    fs::metadata(gitdir.join("FETCH_HEAD")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < fresh)
}

/// `git fetch origin` once per object store (worktrees share one): skipped when FETCH_HEAD is
/// fresh, serialized by a lock file in the git dir so parallel runs don't fetch the same repo
/// twice, and bounded by `limit`. Returns a note when the fetch failed or timed out.
pub(super) fn fetch_repo(g: &dyn Git, dir: &Path, fresh: std::time::Duration, limit: std::time::Duration) -> Option<String> {
    if let Some(n) = broken_git_dir(dir) {
        return Some(format!("fetch skipped: {n}"));
    }
    let key = git_dir_key(dir);
    let lock = key.join("tf-fetch.lock");
    let began = std::time::Instant::now();
    loop {
        match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale =
                    fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|a| a > limit * 2);
                if stale {
                    let _ = fs::remove_file(&lock);
                }
                if began.elapsed() > limit + std::time::Duration::from_secs(5) {
                    return Some("fetch skipped: another fetch of this repo is still running".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(if stale { 10 } else { 100 }));
            }
            Err(e) => return Some(format!("fetch skipped: cannot lock git dir {}: {e}", key.display())),
        }
    }
    let res = if fetch_is_fresh(&key, fresh) { Ok(String::new()) } else { git_for(g, dir, &["fetch", "--quiet", "origin"], limit) };
    let _ = fs::remove_file(&lock);
    res.err().map(|e| {
        let e = format!("{e}");
        if e.contains("timed out") {
            format!("fetch timed out after {}s (state may be stale)", limit.as_secs())
        } else {
            format!("fetch failed (state may be stale): {e}")
        }
    })
}

/// Fetches each distinct object store among `dirs` in parallel (at most 8 at once); `progress(done,
/// total)` is called as fetches finish. Returns, per dir, the fetch note (None = fine).
pub(super) fn fetch_all(g: &dyn Git, dirs: &[PathBuf], progress: &mut dyn FnMut(usize, usize)) -> Vec<Option<String>> {
    let mut keys: Vec<PathBuf> = vec![];
    let mut first: Vec<usize> = vec![]; // index in dirs of the first dir of each key
    let mut key_of = vec![];
    for (i, d) in dirs.iter().enumerate() {
        let k = git_dir_key(d);
        let at = keys.iter().position(|x| *x == k).unwrap_or_else(|| {
            keys.push(k);
            first.push(i);
            keys.len() - 1
        });
        key_of.push(at);
    }
    let total = keys.len();
    let parent = tf_core::trace::current_id();
    let queue = std::sync::Mutex::new(first.iter().copied().enumerate().collect::<Vec<_>>());
    let (tx, rx) = std::sync::mpsc::channel();
    let mut notes: Vec<Option<String>> = vec![None; total];
    std::thread::scope(|s| {
        for _ in 0..total.min(8) {
            let (queue, tx, parent) = (&queue, tx.clone(), parent.clone());
            s.spawn(move || {
                let _a = tf_core::trace::adopt(parent);
                loop {
                    let Some((k, i)) = queue.lock().unwrap().pop() else { break };
                    let _ = tx.send((k, fetch_repo(g, &dirs[i], FETCH_FRESH, FETCH_TIMEOUT)));
                }
            });
        }
        drop(tx);
        let mut done = 0;
        progress(0, total);
        for (k, note) in rx {
            notes[k] = note;
            done += 1;
            progress(done, total);
        }
    });
    key_of.iter().map(|k| notes[*k].clone()).collect()
}

/// `origin/<default branch>` of the repo at `dir`, if it has an `origin`.
pub(super) fn origin_default(g: &dyn Git, dir: &Path) -> Option<String> {
    if let Ok(h) = git(g, dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if !h.is_empty() {
            return Some(h);
        }
    }
    ["origin/main", "origin/master"]
        .iter()
        .find(|b| git(g, dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{b}")]).is_ok())
        .map(|b| b.to_string())
}

/// The ref a task starts from: `origin/<base>` when the card names a base (None if origin has no
/// such branch), else the repo's default branch (`origin/HEAD`, never hard-coded).
pub(super) fn base_ref(g: &dyn Git, dir: &Path, base: Option<&str>) -> Option<String> {
    match base.filter(|b| !b.is_empty()) {
        Some(b) => {
            let r = format!("origin/{b}");
            git(g, dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{r}")]).ok().map(|_| r)
        }
        None => origin_default(g, dir),
    }
}

/// Branch name the lead should use for a task: `t-N-<slug of the title>`.
pub fn task_branch(id: &str, title: &str) -> String {
    let slug: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .take(5)
        .collect::<Vec<_>>()
        .join("-");
    let base = id.to_lowercase();
    if slug.is_empty() {
        base
    } else {
        format!("{base}-{slug}")
    }
}

/// A short "Git state" block for the lead's prompt: after a `git fetch`, the current branch,
/// distance to origin's default branch, uncommitted files and whether the task's branch exists.
pub(super) fn git_state(g: &dyn Git, dir: &Path, id: &str, title: &str, base: Option<&str>, fetch_note: Option<&str>) -> String {
    let head = format!("Git state of {}:", dir.display());
    if let Some(n) = broken_git_dir(dir) {
        return format!("{head} BROKEN checkout, skipped: {n}");
    }
    if git(g, dir, &["rev-parse", "--git-dir"]).is_err() {
        return format!("{head} not a git repository.");
    }
    let mut l = vec![head];
    if let Some(n) = fetch_note {
        l.push(format!("- {n}"));
    }
    let cur = git(g, dir, &["branch", "--show-current"]).unwrap_or_default();
    l.push(format!("- current branch: {}", if cur.is_empty() { "(detached HEAD)" } else { &cur }));
    let base = base.filter(|b| !b.is_empty());
    match base_ref(g, dir, base) {
        Some(def) => {
            let ab = git(g, dir, &["rev-list", "--left-right", "--count", &format!("HEAD...{def}")]).unwrap_or_default();
            let mut it = ab.split_whitespace();
            let (a, b) = (it.next().unwrap_or("?"), it.next().unwrap_or("?"));
            let kind = if base.is_some() { "base branch (card `base:`)" } else { "base branch (the repo's default)" };
            l.push(format!("- {kind}: {def}; HEAD is {a} ahead, {b} behind it"));
        }
        None => match base {
            Some(b) => l.push(format!(
                "- base branch: the card says `base: {b}` but origin/{b} does not exist: go to Needs input and ask which branch"
            )),
            None => l.push("- base branch: no origin/HEAD, origin/main or origin/master found (no remote?)".into()),
        },
    }
    let st = git(g, dir, &["status", "--porcelain"]).unwrap_or_default();
    let files: Vec<&str> = st.lines().collect();
    if files.is_empty() {
        l.push("- uncommitted changes: none".into());
    } else {
        let shown: Vec<_> = files.iter().take(15).map(|f| f.trim()).collect();
        l.push(format!(
            "- uncommitted changes: {} file(s): {}{}",
            files.len(),
            shown.join(", "),
            if files.len() > 15 { ", …" } else { "" }
        ));
    }
    let want = task_branch(id, title);
    let prefix = id.to_lowercase();
    let local = git(g, dir, &["branch", "--list", &format!("{prefix}-*"), "--format=%(refname:short)"]).unwrap_or_default();
    let remote = git(g, dir, &["branch", "-r", "--list", &format!("origin/{prefix}-*"), "--format=%(refname:short)"]).unwrap_or_default();
    let join = |s: &str| if s.is_empty() { "no".to_string() } else { format!("yes ({})", s.lines().collect::<Vec<_>>().join(", ")) };
    l.push(format!("- task branch (suggested name {want}): local {}; remote {}", join(&local), join(&remote)));
    l.join("\n")
}

#[cfg(test)]
mod fake_tests {
    use super::*;
    use crate::adapters::fakes::FakeGit;

    const VERIFY: &str = "rev-parse --verify --quiet refs/remotes/";

    #[test]
    fn base_ref_uses_origin_head_when_no_base() {
        let g = FakeGit::with(&[("symbolic-ref --short refs/remotes/origin/HEAD", "origin/trunk")]);
        assert_eq!(base_ref(&g, Path::new("."), None).as_deref(), Some("origin/trunk"));
        assert_eq!(g.calls(), ["symbolic-ref --short refs/remotes/origin/HEAD"]);
    }

    #[test]
    fn origin_default_falls_back_to_main_then_master() {
        let g = FakeGit::with(&[(&format!("{VERIFY}origin/master"), "x")]);
        assert_eq!(origin_default(&g, Path::new(".")).as_deref(), Some("origin/master"));
        assert_eq!(origin_default(&FakeGit::default(), Path::new(".")), None);
    }

    #[test]
    fn base_ref_named_base_must_exist_on_origin() {
        let g = FakeGit::with(&[(&format!("{VERIFY}origin/release/1.2"), "x")]);
        assert_eq!(base_ref(&g, Path::new("."), Some("release/1.2")).as_deref(), Some("origin/release/1.2"));
        assert_eq!(base_ref(&g, Path::new("."), Some("nope")), None);
    }
}
