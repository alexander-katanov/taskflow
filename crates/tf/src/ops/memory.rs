//! claude's own memory of a project's folder (`<config dir>/projects/<name>/memory`): where claude
//! keeps it, and copying it when the folder changes. The old one is only read, never changed, and
//! a memory the new folder already has is never written to.

use anyhow::{Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};
use tf_core::folder::claude_dir_name;
use tf_core::store::real_path as real;

/// One claude config dir's memory: the old folder's and the new folder's place for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub from: PathBuf,
    pub to: PathBuf,
    pub files: usize,
    /// links out of the memory folder (and special files): not copied
    pub left_out: usize,
}

impl Memory {
    fn counted(&self) -> String {
        let out = match self.left_out {
            0 => String::new(),
            n => format!(", {n} link(s) or special file(s) left out"),
        };
        format!("{} → {} ({} file(s){out})", self.from.display(), self.to.display(), self.files)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MemoryPlan {
    pub copy: Vec<Memory>,
    /// the new folder has memory already: nothing is changed there
    pub kept: Vec<Memory>,
    /// no memory found for any of these folders
    pub missing: Vec<PathBuf>,
}

impl MemoryPlan {
    /// What will happen, said before the change.
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.copy.iter().map(|m| format!("claude's memory will be copied: {}.", m.counted())).collect();
        out.extend(self.kept.iter().map(kept_line));
        if !self.missing.is_empty() {
            let at: Vec<String> = self.missing.iter().map(|p| p.display().to_string()).collect();
            out.push(format!("claude has no memory of {}: nothing to copy.", at.join(" or ")));
        }
        out
    }

    /// Makes the copies: (what was done, what could not be done).
    pub fn apply(&self) -> (Vec<String>, Vec<String>) {
        let (mut done, mut problems) = (vec![], vec![]);
        for m in &self.copy {
            // the new folder may have got memory since the plan
            if !is_free(&m.to) {
                done.push(kept_line(m));
                continue;
            }
            match copy_memory(&m.from, &m.to) {
                Ok(()) => done.push(format!("claude's memory copied: {}.", m.counted())),
                Err(e) => problems.push(format!("claude's memory was not copied from {} to {}: {e:#}", m.from.display(), m.to.display())),
            }
        }
        done.extend(self.kept.iter().map(kept_line));
        (done, problems)
    }
}

fn kept_line(m: &Memory) -> String {
    format!(
        "claude's memory is not copied: the new folder already has some in {}; the old folder's stays in {}.",
        m.to.display(),
        m.from.display()
    )
}

/// The nearest folder at or above `dir` that has `.git`.
fn top_level(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|a| a.join(".git").exists())
}

/// The main repository of the checkout at `top`: a git worktree shares the memory of the repo it
/// was made from (of the repo dir itself when that one is bare). A submodule is its own repo.
fn main_repo(top: &Path) -> PathBuf {
    let linked = || -> Option<PathBuf> {
        let text = fs::read_to_string(top.join(".git")).ok()?;
        let git_dir = real(&top.join(text.strip_prefix("gitdir:")?.trim()));
        let common = fs::read_to_string(git_dir.join("commondir")).ok()?;
        let common = git_dir.join(common.trim()).canonicalize().ok()?;
        if git_dir.parent() != Some(common.join("worktrees").as_path()) {
            return None;
        }
        if common.file_name().is_some_and(|n| n == ".git") {
            common.parent().map(Path::to_path_buf)
        } else {
            Some(common)
        }
    };
    linked().unwrap_or_else(|| top.to_path_buf())
}

/// The folder claude names the memory of a session in `dir` after.
fn memory_key(dir: &Path) -> PathBuf {
    top_level(dir).map_or_else(|| dir.to_path_buf(), main_repo)
}

/// The folders the old folder's memory may be named after, the likeliest first.
fn old_keys(old: &Path, new: &Path) -> Vec<PathBuf> {
    if old.is_dir() {
        return vec![memory_key(old)];
    }
    // the folder is gone, so its repo cannot be looked up
    let mut keys = vec![old.to_path_buf()];
    // a moved repo: the new folder is as deep inside it as the old one was inside the old root
    if let Some(below) = top_level(new).and_then(|top| new.strip_prefix(top).ok()) {
        if !below.as_os_str().is_empty() && old.ends_with(below) {
            if let Some(root) = old.ancestors().nth(below.components().count()).filter(|r| !r.exists()) {
                keys.push(root.to_path_buf());
            }
        }
    }
    // a removed subfolder of a repo that is still there
    if let Some(top) = old.ancestors().find(|a| a.is_dir()).and_then(top_level) {
        keys.push(main_repo(top));
    }
    keys.dedup();
    keys
}

/// What a change of folder from `old` to `new` does with the memory, for each config dir in `claude`.
pub fn plan_memory(old: &Path, new: &Path, claude: &[PathBuf]) -> MemoryPlan {
    let (old, new) = (real(old), real(new));
    let new_key = memory_key(&new);
    let keys = old_keys(&old, &new);
    let place = |base: &Path, key: &Path| base.join("projects").join(claude_dir_name(key)).join("memory");
    let mut bases = claude.to_vec();
    bases.sort();
    let mut plan = MemoryPlan::default();
    let (mut found, mut seen) = (false, vec![]);
    for base in &bases {
        let source = keys.iter().find_map(|k| {
            let dir = place(base, k);
            let (files, left_out) = count(&dir, Path::new(""));
            (files > 0).then_some((k, Memory { from: dir, to: place(base, &new_key), files, left_out }))
        });
        let Some((key, m)) = source else { continue };
        found = true;
        let to = real(&m.to);
        // one memory folder for both (the same repo, or linked), or one seen under another config dir
        if *key == new_key || real(&m.from) == to || seen.contains(&to) {
            continue;
        }
        seen.push(to);
        if is_free(&m.to) {
            plan.copy.push(m);
        } else {
            plan.kept.push(m);
        }
    }
    if !found && !keys.contains(&new_key) {
        plan.missing = keys;
    }
    plan
}

/// Missing, or a real folder with nothing in it.
fn is_free(dir: &Path) -> bool {
    match fs::symlink_metadata(dir) {
        Err(e) => e.kind() == ErrorKind::NotFound,
        Ok(m) => m.is_dir() && fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none()),
    }
}

/// A link that is relative and never steps above the memory folder; `below` is where it lies in it.
fn stays_inside(below: &Path, target: &Path) -> bool {
    let mut depth = below.components().count();
    target.components().all(|c| match c {
        Component::Normal(_) => {
            depth += 1;
            true
        }
        Component::CurDir => true,
        Component::ParentDir => depth.checked_sub(1).map(|d| depth = d).is_some(),
        _ => false,
    })
}

/// (files that would be copied, things left out) in `root/below`. An unreadable folder counts as
/// one file, so that the copy is tried and says why it cannot be made.
fn count(root: &Path, below: &Path) -> (usize, usize) {
    let dir = root.join(below);
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => return (usize::from(e.kind() != ErrorKind::NotFound && dir.is_dir()), 0),
    };
    let (mut files, mut out) = (0, 0);
    for e in entries.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                let (f, o) = count(root, &below.join(e.file_name()));
                (files, out) = (files + f, out + o);
            }
            Ok(t) if t.is_file() => files += 1,
            Ok(t) if t.is_symlink() && fs::read_link(e.path()).is_ok_and(|to| stays_inside(below, &to)) => files += 1,
            _ => out += 1,
        }
    }
    (files, out)
}

fn copy_tree(root: &Path, below: &Path, to: &Path) -> Result<()> {
    let dir = root.join(below);
    let read = || format!("read {}", dir.display());
    fs::create_dir(to).with_context(|| format!("create {}", to.display()))?;
    for e in fs::read_dir(&dir).with_context(read)? {
        let e = e.with_context(read)?;
        let (from, into) = (e.path(), to.join(e.file_name()));
        let kind = e.file_type().with_context(read)?;
        if kind.is_dir() {
            copy_tree(root, &below.join(e.file_name()), &into)?;
        } else if kind.is_file() {
            // `copy` keeps the mode
            fs::copy(&from, &into).with_context(|| format!("copy {}", from.display()))?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&from).with_context(|| format!("read {}", from.display()))?;
            if stays_inside(below, &target) {
                symlink(target, &into).with_context(|| format!("link {}", into.display()))?;
            }
        }
    }
    // last: a read-only folder could not be filled
    let mode = fs::metadata(&dir).with_context(read)?.permissions();
    fs::set_permissions(to, mode).with_context(|| format!("set the mode of {}", to.display()))
}

/// Removes a half-made copy, also its read-only folders.
fn discard(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            discard(&e.path());
        }
        let _ = fs::remove_dir(dir);
    } else {
        let _ = fs::remove_file(dir);
    }
}

/// Copies into a folder next to `to` and renames it there, so `to` is complete or not there. The
/// rename replaces an empty folder only.
fn copy_memory(from: &Path, to: &Path) -> Result<()> {
    let parent = to.parent().context("no parent folder")?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let tmp = parent.join(format!("memory.tf-copy-{}", std::process::id()));
    discard(&tmp);
    let made = copy_tree(from, Path::new(""), &tmp).and_then(|()| fs::rename(&tmp, to).context("put the copy in place"));
    if made.is_err() {
        discard(&tmp);
    }
    made
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
