use super::*;
use std::os::unix::fs::PermissionsExt;

struct Rig {
    base: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        discard(&self.base);
    }
}

impl Rig {
    fn new(tag: &str) -> Rig {
        let base = std::env::temp_dir().join(format!("tf-memory-{tag}-{}", std::process::id()));
        discard(&base);
        fs::create_dir_all(&base).unwrap();
        Rig { base: base.canonicalize().unwrap() }
    }
    fn dir(&self, d: &str) -> PathBuf {
        let p = self.base.join(d);
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn dirs(&self, list: &[&str]) {
        for d in list {
            self.dir(d);
        }
    }
    fn file(&self, f: &str, text: &str) {
        let p = self.base.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn memory_in(&self, config: &str, folder: &str) -> PathBuf {
        self.base.join(config).join("projects").join(claude_dir_name(&self.base.join(folder))).join("memory")
    }
    /// The memory claude of config dir `c` has for `folder`.
    fn memory(&self, folder: &str) -> PathBuf {
        self.memory_in("c", folder)
    }
    fn remember(&self, folder: &str, text: &str) {
        let m = self.memory(folder);
        fs::create_dir_all(&m).unwrap();
        fs::write(m.join("MEMORY.md"), text).unwrap();
    }
    fn plan(&self, old: &str, new: &str) -> MemoryPlan {
        plan_memory(&self.base.join(old), &self.base.join(new), &[self.base.join("c")])
    }
}

fn read(dir: PathBuf) -> String {
    fs::read_to_string(dir.join("MEMORY.md")).unwrap()
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn chmod(p: &Path, m: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}

#[test]
fn copies_the_memory_and_leaves_the_old_one() {
    let r = Rig::new("copy");
    r.dirs(&["old", "new", "outside"]);
    r.remember("old", "mine");
    let old = r.memory("old");
    r.file("outside/secret", "s");
    fs::create_dir(old.join("sub")).unwrap();
    fs::write(old.join("sub/fact.md"), "f").unwrap();
    chmod(&old.join("sub/fact.md"), 0o600);
    chmod(&old.join("sub"), 0o500);
    symlink("sub/fact.md", old.join("inside")).unwrap();
    symlink("../MEMORY.md", old.join("sub2")).unwrap();
    symlink(r.base.join("outside/secret"), old.join("absolute")).unwrap();
    symlink("../../../../outside", old.join("relative")).unwrap();
    // claude makes an empty memory folder on its first start in a folder
    fs::create_dir_all(r.memory("new")).unwrap();

    let plan = r.plan("old", "new");
    let text = plan.lines().join("\n");
    let want = format!("will be copied: {} → {} (3 file(s), 3 link(s)", old.display(), r.memory("new").display());
    assert!(text.contains(&want), "{text}");
    assert!(fs::read_dir(r.memory("new")).unwrap().next().is_none(), "the plan copies nothing");

    let (done, problems) = plan.apply();
    assert!(problems.is_empty(), "{problems:?}");
    assert!(done[0].starts_with("claude's memory copied: "), "{done:?}");
    let new = r.memory("new");
    assert_eq!((read(new.clone()), read(old.clone())), ("mine".into(), "mine".into()));
    assert_eq!(fs::read_link(new.join("inside")).unwrap(), Path::new("sub/fact.md"));
    assert_eq!((mode(&new.join("sub/fact.md")), mode(&new.join("sub"))), (0o600, 0o500));
    for gone in ["sub2", "absolute", "relative"] {
        assert!(fs::symlink_metadata(new.join(gone)).is_err(), "{gone}");
    }
    assert!(old.join("absolute").exists());
}

#[test]
fn memory_of_the_new_folder_is_not_touched() {
    let r = Rig::new("kept");
    r.dirs(&["old", "new"]);
    r.remember("old", "mine");
    r.remember("new", "theirs");
    let plan = r.plan("old", "new");
    assert!(plan.copy.is_empty());
    let text = plan.lines().join("\n");
    assert!(text.contains("already has some") && text.contains(&r.memory("old").display().to_string()), "{text}");
    let (done, problems) = plan.apply();
    assert!(problems.is_empty() && done[0].contains("not copied"), "{done:?}");
    assert_eq!(read(r.memory("new")), "theirs");

    // memory that appears between the plan and the change
    fs::remove_dir_all(r.memory("new")).unwrap();
    let plan = r.plan("old", "new");
    r.remember("new", "late");
    assert!(plan.apply().0[0].contains("already has some"));
    assert_eq!(read(r.memory("new")), "late");
}

#[test]
fn no_memory_is_said_and_same_repo_is_silent() {
    let r = Rig::new("none");
    r.dirs(&["old", "new", "repo/.git", "repo/a", "repo/b"]);
    let text = r.plan("old", "new").lines().join("\n");
    assert!(text.contains(&format!("no memory of {}: nothing to copy", r.base.join("old").display())), "{text}");

    r.remember("repo", "repo");
    for (old, new) in [("repo/a", "repo/b"), ("repo", "repo/a"), ("repo/a", "repo"), ("repo/gone", "repo/b")] {
        assert!(r.plan(old, new).lines().is_empty(), "{old} → {new}");
    }
    // out of the repo: the repo's memory goes along
    assert_eq!(r.plan("repo/a", "new").copy[0].from, r.memory("repo"));
}

#[test]
fn a_git_worktree_shares_the_memory_of_its_repo() {
    let r = Rig::new("worktree");
    r.dirs(&["repo/.git/worktrees/wt", "wt/sub", "new"]);
    r.file("repo/.git/worktrees/wt/commondir", "../..\n");
    r.file("wt/.git", &format!("gitdir: {}\n", r.base.join("repo/.git/worktrees/wt").display()));
    r.remember("repo", "repo");
    assert_eq!(r.plan("wt/sub", "new").copy[0].from, r.memory("repo"));
    assert!(r.plan("repo", "wt").lines().is_empty());

    // a submodule has a `.git` file too, and its own memory
    r.dirs(&["super/.git/modules/m", "super/m"]);
    r.file("super/m/.git", "gitdir: ../.git/modules/m\n");
    r.remember("super/m", "module");
    assert_eq!(r.plan("super/m", "new").copy[0].from, r.memory("super/m"));
}

#[test]
fn an_old_folder_that_is_gone() {
    let r = Rig::new("gone");
    r.dirs(&["moved/.git", "moved/sub/deep", "new"]);
    // a moved plain folder or repo root
    r.remember("was/repo", "root");
    assert_eq!(r.plan("was/repo", "moved").copy[0].from, r.memory("was/repo"));
    // a subfolder of a moved repo: the root is found by the new folder's place in its repo
    assert_eq!(r.plan("was/repo/sub/deep", "moved/sub/deep").copy[0].from, r.memory("was/repo"));
    // nothing to tell that `was/repo` was a repo: not guessed
    let plan = r.plan("was/repo/sub", "new");
    assert!(plan.copy.is_empty() && plan.lines()[0].contains("no memory of"), "{plan:?}");
    // a removed subfolder of a repo that is still there
    r.remember("moved", "still");
    assert_eq!(r.plan("moved/removed", "new").copy[0].from, r.memory("moved"));
}

#[test]
fn each_config_dir_on_its_own_and_a_linked_one_once() {
    let r = Rig::new("configs");
    r.dirs(&["old", "new", "empty"]);
    r.remember("old", "c");
    let d = r.memory_in("d", "old");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("MEMORY.md"), "d").unwrap();
    symlink(r.base.join("c"), r.base.join("linked")).unwrap();
    let configs = ["c", "d", "linked", "empty"].map(|c| r.base.join(c));
    let plan = plan_memory(&r.base.join("old"), &r.base.join("new"), &configs);
    assert_eq!(plan.copy.len(), 2, "{plan:?}");
    assert!(plan.apply().1.is_empty());
    assert_eq!((read(r.memory("new")), read(r.memory_in("d", "new"))), ("c".into(), "d".into()));
}

#[test]
fn a_failed_copy_leaves_nothing() {
    let r = Rig::new("fail");
    r.dirs(&["old", "new"]);
    r.remember("old", "mine");
    let secret = r.memory("old").join("unreadable.md");
    fs::write(&secret, "x").unwrap();
    chmod(&secret, 0o000);
    fs::create_dir_all(r.memory("new")).unwrap();
    let (done, problems) = r.plan("old", "new").apply();
    chmod(&secret, 0o600);
    assert!(done.is_empty() && problems[0].contains("unreadable.md"), "{problems:?}");
    let left: Vec<_> = fs::read_dir(r.memory("new").parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["memory"]);
    assert!(fs::read_dir(r.memory("new")).unwrap().next().is_none());
}
