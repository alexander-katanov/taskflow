use super::*;
use std::cell::RefCell;

struct Rig {
    base: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

const FRONT: &str = "---\nname: x\n# keep\npath: OLD\nmax_leads: 2\nrepos: [a, b]\n---\n\n## Conventions\nmine\n";

impl Rig {
    /// `<base>/old` and `<base>/new` (with repo `a` and `sub`), and project x on `old`.
    fn new(tag: &str) -> Rig {
        let base = std::env::temp_dir().join(format!("tf-folder-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["old/a", "old/sub", "old/only_old", "new/a", "new/sub", "elsewhere", "projects/x/tasks"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        // the temp dir is behind a symlink on macOS
        let base = base.canonicalize().unwrap();
        let r = Rig { base };
        fs::write(r.pm(), FRONT.replace("OLD", &r.at("old").to_string_lossy())).unwrap();
        r
    }
    fn at(&self, d: &str) -> PathBuf {
        self.base.join(d)
    }
    fn pm(&self) -> PathBuf {
        self.base.join("projects/x/PROJECT.md")
    }
    fn project(&self) -> Project {
        let card = Card::parse(self.pm(), &fs::read_to_string(self.pm()).unwrap()).unwrap();
        let path = card.front.get("path").map(PathBuf::from);
        Project { name: "x".into(), dir: self.at("projects/x"), path, card }
    }
    fn task(&self, id: &str, status: &str, extra: &str) {
        let text = format!("---\nid: {id}\ntitle: \"t\"\nstatus: {status}\n{extra}---\n\n## History\n");
        fs::write(self.at(&format!("projects/x/tasks/{id}.md")), text).unwrap();
    }
    fn read(&self, f: &str) -> String {
        fs::read_to_string(self.at(f)).unwrap()
    }
    fn plan(&self, input: &str) -> Result<Option<FolderPlan>> {
        plan_folder(&self.project(), input, &self.base, &[self.project()], (0, 0), &[])
    }
    fn change(&self, to: &str) {
        let plan = self.plan(to).unwrap().unwrap();
        assert!(apply_folder(&plan, "you", &|_| {}).unwrap().problems.is_empty());
    }
    fn err(&self, input: &str) -> String {
        self.plan(input).unwrap_err().to_string()
    }
}

#[test]
fn changes_only_the_path_and_keeps_everything_else() {
    let r = Rig::new("keep");
    r.task("T-1", "review", "lead_session: s1\n");
    r.task("T-2", "done", "lead_session: s2\n");
    r.task("T-3", "todo", "");
    let (t2, t3) = (r.read("projects/x/tasks/T-2.md"), r.read("projects/x/tasks/T-3.md"));
    let before = r.read("projects/x/PROJECT.md");
    // relative to the current folder, with a trailing slash
    r.change("new/");
    let after = r.read("projects/x/PROJECT.md");
    let (old, new) = (r.at("old").display().to_string(), r.at("new").display().to_string());
    let want = before.replace(&old, &new).replace("repos: [a, b]\n", &format!("repos: [a, b]\nformer_paths: [\"{old}\"]\n"));
    assert_eq!(after, want);
    let t1 = r.read("projects/x/tasks/T-1.md");
    assert!(t1.contains(&format!("you: project folder changed: {old} → {new}")), "{t1}");
    assert_eq!((r.read("projects/x/tasks/T-2.md"), r.read("projects/x/tasks/T-3.md")), (t2, t3));
    assert!(r.at("old/sub").is_dir() && r.at("new/sub").is_dir());
}

#[test]
fn former_paths_never_hold_the_current_folder() {
    let r = Rig::new("former");
    let former = || folder::former_paths(&r.project().card.front);
    r.change("new");
    r.change("old");
    assert_eq!(former(), [r.at("new")], "A -> B -> A");
    r.change("new");
    r.change("elsewhere");
    assert_eq!(former(), [r.at("old"), r.at("new")], "A -> B -> C");
}

#[test]
fn same_folder_is_no_change_and_old_may_be_gone() {
    let r = Rig::new("same");
    assert!(r.plan("old").unwrap().is_none());
    assert!(r.plan("./new/../old/").unwrap().is_none());
    std::os::unix::fs::symlink(r.at("old"), r.at("link")).unwrap();
    assert!(r.plan("link").unwrap().is_none());
    fs::remove_dir_all(r.at("old")).unwrap();
    r.change("new");
    assert_eq!(r.project().path, Some(r.at("new")));
}

#[test]
fn tilde_is_stored_absolute() {
    let r = Rig::new("tilde");
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let plan = r.plan("~").unwrap().unwrap();
    assert_eq!(plan.new, home);
    apply_folder(&plan, "you", &|_| {}).unwrap();
    assert!(r.read("projects/x/PROJECT.md").contains(&format!("path: {}", home.display())));
}

#[test]
fn refusals() {
    let r = Rig::new("refuse");
    let before = r.read("projects/x/PROJECT.md");
    fs::write(r.at("file"), "").unwrap();
    assert!(r.err("nope").contains("no such folder"));
    assert!(r.err("file").contains("not a folder"));
    r.task("T-1", "in_progress", "");
    assert!(r.err("new").contains("work in progress (T-1)"));
    r.task("T-1", "review", "");

    // a worktree made from a repo of the old folder; one of another repo does not count
    let copy = |task: &str, repo: &str| {
        let d = r.at(&format!("projects/x/workspaces/{task}/a"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(".git"), format!("gitdir: {}/.git/worktrees/a\n", r.at(repo).display())).unwrap();
    };
    copy("T-7", "elsewhere");
    assert!(r.plan("new").is_ok());
    copy("T-1", "old/a");
    let e = r.err("new");
    assert!(e.contains("(T-1)") && e.contains("`tf cleanup T-1`") && !e.contains("T-7"), "{e}");
    fs::remove_dir_all(r.at("old")).unwrap();
    assert!(r.err("new").contains("worktree repair"));
    assert_eq!(r.read("projects/x/PROJECT.md"), before);
}

#[test]
fn warnings_and_memory() {
    let r = Rig::new("warn");
    let mut other = r.project();
    (other.name, other.dir, other.path) = ("y".into(), r.at("projects/y"), Some(r.at("new")));
    let claude = r.at("claude");
    let memory = claude.join("projects").join(folder::claude_dir_name(&r.at("old"))).join("memory");
    fs::create_dir_all(&memory).unwrap();
    fs::write(memory.join("MEMORY.md"), "x").unwrap();
    let plan = plan_folder(&r.project(), "new", &r.base, &[r.project(), other], (2, 1), &[claude]).unwrap().unwrap();
    assert_eq!(plan.warnings.len(), 2);
    assert!(plan.warnings[0].ends_with("not in the new folder: b"), "{:?}", plan.warnings);
    assert!(plan.warnings[1].contains("project y"), "{:?}", plan.warnings);
    let text = plan.lines().join("\n");
    assert!(text.contains("2 running session(s) and 1 terminal(s)") && text.contains("trust"), "{text}");
    assert!(text.contains(&memory.display().to_string()), "{text}");
    apply_folder(&plan, "you", &|_| {}).unwrap();
    assert_eq!(r.project().card.front.get_list("repos"), ["a", "b"]);
}

#[test]
fn saved_terminals_follow_and_are_saved_before_the_stop() {
    let r = Rig::new("terms");
    let term = |n: &str, d: &str| format!("{{\"name\":\"{n}\",\"dir\":\"{}\"}}", r.at(d).display());
    let list = [term("root", "old"), term("sub", "old/sub"), term("lost", "old/only_old"), term("out", "elsewhere")];
    fs::write(r.at("projects/x/terminals.json"), format!("[{}]", list.join(","))).unwrap();
    let plan = r.plan("new").unwrap().unwrap();
    let seen = RefCell::new(None);
    apply_folder(&plan, "you", &|name| {
        assert_eq!(name, "x");
        *seen.borrow_mut() = Some((r.read("projects/x/PROJECT.md"), r.read("projects/x/terminals.json")));
    })
    .unwrap();
    let (pm, terms) = seen.into_inner().unwrap();
    assert!(pm.contains(&format!("path: {}", r.at("new").display())), "{pm}");
    let v: Vec<serde_json::Value> = serde_json::from_str(&terms).unwrap();
    let dirs: Vec<PathBuf> = v.iter().map(|t| PathBuf::from(t["dir"].as_str().unwrap())).collect();
    assert_eq!(dirs, [r.at("new"), r.at("new/sub"), r.at("new"), r.at("elsewhere")]);
}

#[test]
fn failed_save_stops_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::new("fail");
    let plan = r.plan("new").unwrap().unwrap();
    let dir = r.at("projects/x");
    let mode = |m| fs::set_permissions(&dir, fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let res = apply_folder(&plan, "you", &|_| panic!("stopped"));
    mode(0o700);
    assert!(format!("{:#}", res.unwrap_err()).contains("nothing was stopped"));
}

#[test]
fn the_change_copies_the_memory_and_a_failed_copy_keeps_the_change() {
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::new("memcopy");
    let claude = r.at("claude");
    let memory = |d: &str| claude.join("projects").join(folder::claude_dir_name(&r.at(d))).join("memory");
    fs::create_dir_all(memory("old")).unwrap();
    fs::write(memory("old").join("MEMORY.md"), "mine").unwrap();
    let change = |to: &str| {
        let plan = plan_folder(&r.project(), to, &r.base, &[], (0, 0), std::slice::from_ref(&claude)).unwrap().unwrap();
        apply_folder(&plan, "you", &|_| {}).unwrap()
    };
    let a = change("new");
    assert!(a.problems.is_empty() && a.done[0].contains("(1 file(s))"), "{a:?}");
    assert_eq!(fs::read_to_string(memory("new").join("MEMORY.md")).unwrap(), "mine");

    // the place for the next copy cannot be written
    let to = memory("elsewhere").parent().unwrap().to_path_buf();
    fs::create_dir_all(&to).unwrap();
    let mode = |m| fs::set_permissions(&to, fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let a = change("elsewhere");
    mode(0o700);
    assert!(a.done.is_empty() && a.problems[0].contains("memory was not copied"), "{a:?}");
    assert_eq!(r.project().path, Some(r.at("elsewhere")));
    assert!(fs::read_dir(&to).unwrap().next().is_none());
}
