//! Sessions after the project's folder changed.
use super::*;

const MAIN_ID: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const SUB_ID: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const OUT_ID: &str = "cccccccc-3333-4333-8333-333333333333";

#[test]
fn conversations_follow_the_project_folder() {
    let _lock = crate::test_env::home_lock();
    let base = std::env::temp_dir().join(format!("tf-conv-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    for d in ["a/sub", "b/sub", "c/sub", "outside", "home/projects/x/tasks", "claude/projects"] {
        fs::create_dir_all(base.join(d)).unwrap();
    }
    let base = base.canonicalize().unwrap();
    let at = |d: &str| base.join(d);
    // `a` is also known through a symlink: claude records the real path
    std::os::unix::fs::symlink(at("a"), at("link-a")).unwrap();
    let pm = at("home/projects/x/PROJECT.md");
    fs::write(&pm, format!("---\nname: x\npath: {}\n---\n", at("link-a").display())).unwrap();
    fs::write(at("home/projects/x/main-session"), MAIN_ID).unwrap();
    let extras = format!("[{{\"name\":\"sub\",\"id\":\"{SUB_ID}\"}},{{\"name\":\"out\",\"id\":\"{OUT_ID}\"}}]");
    fs::write(at("home/projects/x/sessions.json"), extras).unwrap();
    for (id, cwd) in [(MAIN_ID, "a"), (SUB_ID, "b/sub"), (OUT_ID, "outside")] {
        let dir = at("claude/projects").join(encode_cwd(&at(cwd)));
        fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({"type": "user", "cwd": at(cwd), "message": {"content": cwd}});
        fs::write(dir.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
    }
    let old_config = std::env::var_os("CLAUDE_CONFIG_DIR");
    std::env::set_var("TASKFLOW_HOME", at("home"));
    std::env::set_var("CLAUDE_CONFIG_DIR", at("claude"));

    let project = || tf_core::find_project(Some("x")).unwrap();
    let change = |to: &str| {
        let p = project();
        let plan = crate::ops::plan_folder(&p, &at(to).to_string_lossy(), &base, &[], (0, 0), &[]).unwrap().unwrap();
        crate::ops::apply_folder(&plan, "you", &|_| {}).unwrap();
    };
    let check = |name: &str, id: &str, folder: &str| {
        let (args, cwd) = session_plan(&project(), name).unwrap();
        assert_eq!((args, cwd), (vec!["--resume".to_string(), id.to_string()], at(folder)), "{name}");
        let cmd = resume_command("x", name).unwrap();
        assert!(cmd.starts_with(&format!("cd {} &&", crate::run::shell_quote(&at(folder).to_string_lossy()))), "{cmd}");
        assert!(cmd.ends_with(&format!("--resume {id}")), "{cmd}");
    };
    let listed = || {
        let mut ids: Vec<String> = recent_conversations(&project()).into_iter().map(|c| c.id).collect();
        ids.sort();
        ids
    };

    change("b");
    check(MAIN, MAIN_ID, "b");
    check("sub", SUB_ID, "b/sub");
    change("c");
    // the former folders are still there
    check(MAIN, MAIN_ID, "c");
    check("sub", SUB_ID, "c/sub");
    check("out", OUT_ID, "outside");
    assert_eq!(listed(), [MAIN_ID], "the former folders themselves, not their subfolders");
    fs::remove_dir_all(at("a")).unwrap();
    fs::remove_dir_all(at("b")).unwrap();
    check(MAIN, MAIN_ID, "c");
    check("sub", SUB_ID, "c/sub");
    assert_eq!(listed(), [MAIN_ID]);
    // no such subfolder now: the project folder
    fs::remove_dir(at("c/sub")).unwrap();
    check("sub", SUB_ID, "c");
    // an outside folder that is gone: the project folder, as before
    fs::remove_dir(at("outside")).unwrap();
    check("out", OUT_ID, "c");

    std::env::remove_var("TASKFLOW_HOME");
    match old_config {
        Some(v) => std::env::set_var("CLAUDE_CONFIG_DIR", v),
        None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
    }
    let _ = fs::remove_dir_all(base);
}
