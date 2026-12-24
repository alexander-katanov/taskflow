//! `tf run`: start a lead (headless `claude -p`) for one task, and `tf log`: read its runs.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tf_core::model;
use tf_core::models::{self, Models, Reviewer};
use tf_core::store::{self, normalize_id, now_short};
use tf_core::{Project, Tracker};

mod delivery;
mod format;
mod git;
mod lead;
mod pause;
mod subtasks;
mod tasks;
mod workspace;
pub use delivery::*;
pub use format::*;
pub use git::*;
use lead::*;
pub use pause::*;
use subtasks::*;
pub use workspace::*;

/// Markers of an enclosing Claude Code session. A claude started from inside one (e.g. `tf` run
/// from a Claude Code terminal) would otherwise think it is a child session and, among other
/// things, not save its transcript, which breaks `--resume`.
pub fn scrub_claude_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy();
        let marker = k == "CLAUDECODE"
            || k == "CLAUDE_PID"
            || k == "CLAUDE_EFFORT"
            || k == "CLAUDE_CODE_ENTRYPOINT"
            || k == "CLAUDE_CODE_EXECPATH"
            || k.starts_with("CLAUDE_CODE_SESSION")
            || k.starts_with("CLAUDE_CODE_CHILD")
            || k.starts_with("CLAUDE_CODE_MESSAGING")
            || k.starts_with("CLAUDE_CODE_BRIDGE");
        if marker {
            cmd.env_remove(k.as_ref());
        }
    }
}

/// PATH with the directory of this very `tf` first, so agents call the same binary.
pub fn path_with_tf() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    match std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        Some(d) => format!("{}:{path}", d.display()),
        None => path,
    }
}

pub struct RunOpts {
    /// Run the delivery phase (`delivery.after_accept`) of an accepted task.
    pub deliver: bool,
    pub force: bool,
    pub model: Option<String>,
    pub dry_run: bool,
    pub quiet: bool,
    /// Start a new lead session instead of continuing the task's last one.
    pub fresh: bool,
}

/// `workspace: in_place` (the default): every lead edits the project folder itself.
pub fn in_place(p: &Project) -> bool {
    let default = tf_core::settings::DEFAULT_WORKSPACE;
    p.card.front.get("workspace").unwrap_or_else(|| default.into()) == default
}

/// How many leads of the project the dispatcher runs at once: `max_leads` (default 1), but only 1
/// for `in_place`, where everyone edits the same folder. The dispatcher and the TUI both use this.
pub fn lead_limit(p: &Project) -> usize {
    if in_place(p) {
        return 1;
    }
    p.card.front.get("max_leads").and_then(|v| v.trim().parse().ok()).unwrap_or(tf_core::settings::DEFAULT_MAX_LEADS).max(1)
}

fn list_runs(t: &Tracker, id: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(runs_dir(t, id))
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// The lead could not start because of the workspace: say why in History and, for a task a lead
/// was about to work on, move it to Impediment so the dispatcher stops retrying and the human sees it.
fn not_started(t: &mut Tracker, id: &str, opts: &RunOpts, e: anyhow::Error) -> anyhow::Error {
    if !opts.dry_run && !opts.deliver {
        crate::phase::write(t, id, crate::phase::FAILED, &format!("{e:#}"), std::process::id(), 0);
        if let Ok(c) = t.get_mut(id) {
            let from = model::label(&c.status());
            crate::ops::set_status_auto(c, "impediment");
            c.front.set_raw("prep", "");
            c.append("History", &format!("- {} tf: {from} → Impediment: lead did not start: {e:#}", now_short()));
            let _ = t.save(id);
        }
    }
    e.context(format!("{id}: lead did not start"))
}

pub fn run(t: Tracker, id: &str, opts: RunOpts) -> Result<()> {
    run_with(t, id, opts, &crate::adapters::RealClaude)
}

/// `run` with the claude process behind a seam.
pub fn run_with(mut t: Tracker, id: &str, opts: RunOpts, claude: &dyn crate::adapters::ClaudeRunner) -> Result<()> {
    let id = normalize_id(id);
    let _total = tf_core::trace::span(if opts.deliver { "delivery.after_accept" } else { "run.total" }).task(&id);
    let card = t.get(&id)?.clone();
    check_startable(&t, &id, &card, &opts)?;
    let status = card.status();
    // A pause request left by an earlier run is stale; drop it now, before preparing, so that a
    // request made while this run prepares is kept (and honoured before the lead starts).
    if !opts.dry_run && !opts.force {
        if let Some(why) = crate::accounts::wait_reason(crate::browser::needs_chrome(&card, &t.project.card)) {
            bail!("{id}: {why}; not started (--force to try anyway)");
        }
    }
    let queued_before = crate::phase::read(&t, &id).filter(|p| p.phase == crate::phase::QUEUED);
    if !opts.dry_run && !opts.deliver && settle_pause(&mut t, &id)? {
        println!("\n{id}: paused while waiting to start, Backlog");
        return Ok(());
    }
    let me = std::process::id();
    macro_rules! ph {
        ($p:expr, $d:expr) => {
            if !opts.dry_run {
                crate::phase::write(&t, &id, $p, $d, me, 0);
            }
        };
    }
    ph!(crate::phase::PREPARING, "workspace");
    let prep_t0 = crate::phase::now();
    // the user's Chrome is shared: one lead with the browser at a time (lock held until this run ends)
    let chrome = !opts.deliver && crate::browser::effective(&card, &t.project.card);
    let _browser_lock = if chrome && !opts.dry_run {
        match try_lock(&crate::browser::lock_path(), &crate::browser::owner(&t, &id)) {
            Some(l) => Some(l),
            None => bail!(
                "{id}: waiting for browser (held by {}); not started",
                crate::browser::holder().unwrap_or_else(|| "another run".into())
            ),
        }
    } else {
        None
    };
    let prep = tf_core::trace::span("run.prepare").task(&id);
    let mut ws = match plan_workspace(&t, &id) {
        Ok(w) => w,
        Err(e) => return Err(not_started(&mut t, &id, &opts, e)),
    };
    let _lock = choose_workspace(&t, &id, &mut ws, opts.dry_run);
    drop(prep);
    let work = ws.work.clone();
    if let Some((n, m)) = ws.selected {
        eprintln!("tf: {id}: repos: {n}/{m} selected");
    }
    if ws.none && !opts.dry_run && ws.copy {
        fs::create_dir_all(&work)?;
    }
    if ws.lazy {
        eprintln!("tf: {id}: many repos, none chosen yet: no copy, no fetch (the lead chooses)");
        if !opts.dry_run {
            fs::create_dir_all(&work)?;
        }
    }
    let pick = crate::auto::pick(&t.project.card.front, &card.front, opts.model.as_deref());
    let model_name = pick.model.clone();
    let n = list_runs(&t, &id).len() + 1;

    // the delivery phase is a short job of its own and doesn't need the lead's conversation
    let session = (!opts.deliver).then(|| lead_session(&card, opts.fresh));
    // several accounts: the strategy picks one for this run (a continued session stays on its own
    // account unless that is limited and the session file is visible elsewhere); 0/1: as before
    let account = choose_account(&t, &id, &card, &session, &opts)?;
    let limit_name = account.as_ref().map(|a| a.name.clone()).unwrap_or_else(crate::limit::default_account);
    let mut user_prompt = lead_prompt(&t, &id, &card, &session, n, &work);
    if opts.deliver {
        user_prompt.push_str(&delivery_prompt(&t, &id));
    }
    let worker_effort = effort(t.project.card.front.get("worker_effort"));
    let mut args = lead_args(&t, &id, &opts, chrome, &account, &session, &pick, &model_name, user_prompt, &worker_effort);
    if opts.dry_run {
        if !opts.deliver {
            args[1].push_str(&git_block(&mut t, &id, &card, &ws, &work, false));
        }
        println!("cwd: {}", ws.cwd.display());
        if let Some(a) = &account {
            println!("account: {} (CLAUDE_CONFIG_DIR {})", a.name, crate::accounts::env_dir(a).unwrap_or_else(|| "unset".into()));
        }
        println!("claude {}", args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" "));
        return Ok(());
    }

    if !opts.deliver && !opts.force && !matches!(Tracker::load(t.project.clone())?.status_of(&id).as_deref(), Some("todo" | "in_progress"))
    {
        crate::phase::write(&t, &id, crate::phase::FINISHED, "task no longer In Progress, lead not started", me, 0);
        println!("\n{id}: no longer In Progress, lead not started");
        return Ok(());
    }
    record_start(&mut t, &id, &opts, n, &status, &session, &card, &pick, chrome, &account, &queued_before)?;
    if !ws.repos.is_empty() {
        ph!(crate::phase::PREPARING, &format!("creating worktrees ({} repos)", ws.repos.len()));
        if let Err(e) = ensure_copy(&crate::adapters::RealGit, &ws, &id, card.front.get("base").as_deref()) {
            return Err(not_started(&mut t, &id, &opts, e));
        }
    }
    if !opts.deliver {
        let block = git_block(&mut t, &id, &card, &ws, &work, true);
        args[1].push_str(&block);
        let took = crate::phase::now().saturating_sub(prep_t0);
        if let Ok(c) = t.get_mut(&id) {
            if took >= crate::phase::LONG_SECS {
                let what = if ws.repos.is_empty() { String::new() } else { format!(": {} repos fetched", ws.repos.len()) };
                c.append("History", &format!("- {} tf: preparing took {}{what}", now_short(), crate::phase::dur(took)));
            }
            c.front.set_raw("prep", "");
            let _ = t.save(&id);
        }
    }

    if !opts.deliver && paused_during_prep(&mut t, &id)? {
        crate::phase::write(&t, &id, crate::phase::FINISHED, "paused before the lead started", me, 0);
        return Ok(());
    }
    // a pause pressed while no run was alive yet already moved the task to Backlog: do not start
    if !opts.deliver && !matches!(t.status_of(&id).as_deref(), Some("todo" | "in_progress")) && !opts.force {
        crate::phase::write(&t, &id, crate::phase::FINISHED, "task no longer In Progress, lead not started", me, 0);
        println!("\n{id}: no longer In Progress, lead not started");
        return Ok(());
    }
    let Ended { st, fmt, paused, started, limit_hit, err_path, pause_pending } = run_claude(Launch {
        claude,
        t: &t,
        id: &id,
        ws: &ws,
        args: &args,
        account: &account,
        session: &session,
        opts: &opts,
        n,
        model_name: &model_name,
        work: &work,
        me,
        worker_effort: &worker_effort,
    })?;

    // the account's usage limit: not a failure and not a "stopped without a hand-off"; the dispatcher
    // holds every lead until the reset and then continues this session
    if let (false, Some(text)) = (paused, &limit_hit) {
        let first = crate::limit::record_for(&limit_name, text);
        let until = crate::limit::active_for(&limit_name).map(|l| l.until).unwrap_or(0);
        crate::phase::write(&t, &id, crate::phase::LIMIT, &crate::limit::clock(until), me, 0);
        if first {
            let mut t = Tracker::load(t.project.clone())?;
            if let Ok(c) = t.get_mut(&id) {
                c.append("History", &format!("- {} tf: usage limit hit, resumes at {}", now_short(), crate::limit::clock(until)));
                let _ = t.save(&id);
            }
        }
        println!("\n{id}: usage limit hit, resumes at {}", crate::limit::clock(until));
        return Ok(());
    }
    if !paused && !opts.dry_run {
        crate::limit::ok_for(&limit_name);
    }

    if paused {
        let mut t = Tracker::load(t.project.clone())?;
        let now = t.get(&id)?.status();
        let c = t.get_mut(&id)?;
        if pause_applies(&now) {
            crate::ops::set_status_auto(c, "backlog");
            c.append(
                "History",
                &format!("- {} tf: lead run #{n} paused at a safe point ({st}); status Backlog, resume: ToDo", now_short()),
            );
            println!("\n{id}: paused, Backlog");
        } else {
            c.append(
                "History",
                &format!(
                    "- {} tf: lead run #{n} stopped; pause was not needed, the lead had already handed off (status {})",
                    now_short(),
                    model::label(&now)
                ),
            );
            println!("\n{id}: {} (pause not needed)", model::label(&now));
        }
        t.save(&id)?;
        return Ok(());
    }

    // claude could not continue the session (e.g. its transcript is unreadable): start a new one
    if matches!(session, Some(LeadSession::Continue(_))) && !started && !st.success() {
        if pause_pending && paused_during_prep_forced(&mut t, &id)? {
            return Ok(());
        }
        let mut t = Tracker::load(t.project.clone())?;
        let err = fs::read_to_string(&err_path).unwrap_or_default();
        let c = t.get_mut(&id)?;
        c.append(
            "History",
            &format!(
                "- {} tf: lead run #{n} could not continue its session ({}); starting a new one",
                now_short(),
                one_line(err.trim(), 160)
            ),
        );
        t.save(&id)?;
        return run_with(t, &id, RunOpts { fresh: true, ..opts }, claude);
    }

    // Record the run in History and report how it ended.
    let (t, after) = record_end(&t, &id, &opts, n, st, &fmt, &err_path)?;
    // the lead rated the risk and the matrix picks another model / effort: continue the same session with it
    if !opts.deliver && after == "in_progress" && t.get(&id)?.front.get("model_switch").as_deref() == Some("yes") {
        println!("{id}: continuing with the model chosen for the risk");
        return run_with(t, &id, RunOpts { fresh: false, ..opts }, claude);
    }
    if !opts.deliver && after == "in_progress" {
        println!("note: the lead stopped without a hand-off (needs_input / impediment / review). Run `tf run {id}` again to continue.");
    }
    Ok(())
}

#[cfg(test)]
mod run_with_tests {
    use super::*;
    use crate::adapters::fakes::FakeClaude;

    const OK: &str = r#"echo '{"type":"system","subtype":"init","model":"m"}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}'
echo 'not json'
"#;

    /// A scratch $TASKFLOW_HOME with project `p` (in_place, path = the project dir) and task T-1.
    fn setup(status: &str) -> (Tracker, Project) {
        let home = std::env::temp_dir().join(format!("tf-runwith-{}-{}", std::process::id(), status));
        let _ = fs::remove_dir_all(&home);
        let dir = home.join("projects/p");
        fs::create_dir_all(dir.join("tasks")).unwrap();
        std::env::set_var("TASKFLOW_HOME", &home);
        let card = tf_core::Card::parse(dir.join("PROJECT.md"), &format!("---\nname: p\npath: {}\n---\n", dir.display())).unwrap();
        let project = Project { name: "p".into(), dir: dir.clone(), path: Some(dir.clone()), card };
        fs::write(dir.join("tasks/T-1.md"), format!("---\nid: T-1\ntitle: x\nstatus: {status}\n---\n\n## History\n")).unwrap();
        (Tracker::load(project.clone()).unwrap(), project)
    }

    fn quiet() -> RunOpts {
        RunOpts { deliver: false, force: false, model: None, dry_run: false, quiet: true, fresh: false }
    }

    // One test: the runs share $TASKFLOW_HOME and the process environment.
    #[test]
    fn lead_start_end_and_failure_paths() {
        let _home = crate::test_env::home_lock();
        // success: the lead starts, the log is written, the card moves to In Progress with History lines
        let (t, pr) = setup("todo");
        let fake = FakeClaude::new(OK);
        run_with(t, "T-1", quiet(), &fake).unwrap();
        let spawned = fake.spawned.borrow();
        assert_eq!(spawned.len(), 1);
        let s = &spawned[0];
        assert_eq!(s.arg_after("--model").map(str::is_empty), Some(false));
        assert_eq!(s.arg_after("--permission-mode"), Some("bypassPermissions"));
        assert_eq!(s.arg_after("--output-format"), Some("stream-json"));
        assert!(s.arg_after("-p").unwrap().starts_with("Task: T-1\nProject: p\n"), "{:?}", s.arg_after("-p"));
        assert_eq!(s.arg_after("-n"), Some("p T-1 lead"));
        let sid = s.arg_after("--session-id").expect("a new session").to_string();
        assert_eq!(s.env("TF_PROJECT"), Some("p"));
        assert_eq!(s.env("TF_AS"), Some("lead"));
        assert_eq!(s.env("TF_TASK"), Some("T-1"));
        assert_eq!(s.env("CLAUDE_SESSION_ID"), Some(sid.as_str()));
        assert_eq!(s.env.get("ANTHROPIC_API_KEY"), Some(&None), "the API key is removed");
        assert_eq!(s.cwd.as_deref(), pr.path.as_deref());
        let t = Tracker::load(pr.clone()).unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "in_progress");
        assert_eq!(c.front.get("lead_session").as_deref(), Some(sid.as_str()));
        let hist = c.section("History").unwrap_or_default();
        assert!(hist.contains("ToDo → In Progress (lead run #1"), "{hist}");
        assert!(hist.contains("lead run #1 ended"), "{hist}");
        let logs: Vec<_> = fs::read_dir(runs_dir(&t, "T-1")).unwrap().flatten().map(|e| e.path()).collect();
        let jsonl = logs.iter().find(|p| p.extension().is_some_and(|e| e == "jsonl")).expect("a run log");
        let log = fs::read_to_string(jsonl).unwrap();
        assert!(log.contains(r#""subtype":"init""#) && log.contains("_ts"), "{log}");
        assert!(log.contains(r#""_raw":"not json""#), "non-json lines are kept raw: {log}");
        assert!(!pid_path(&t, "T-1").exists(), "pid file removed after the run");
        assert_eq!(crate::phase::read(&t, "T-1").unwrap().phase, crate::phase::FINISHED);

        // models.json: the last run's lead version replaces the old one, earlier subtasks stay, and a
        // subtask redone without a version loses its old one; lead_using keeps alias/effort
        let (t, pr) = setup("todo");
        let dir = runs_dir(&t, "T-1");
        fs::create_dir_all(&dir).unwrap();
        let old = |id: &str| (id.to_string(), "claude-haiku-4-5".to_string());
        let before = Models { lead: Some("claude-opus-4-1".into()), workers: [old("T-1.1"), old("T-1.2")].into(), reviewer: None };
        before.save(&dir).unwrap();
        let fake = FakeClaude::new(
            r#"echo '{"type":"system","subtype":"init","model":"claude-sonnet-5-6"}'
echo '{"type":"assistant","message":{"model":"claude-sonnet-5-6","content":[{"type":"tool_use","id":"w","name":"Agent","input":{"subagent_type":"tf-worker","prompt":"T-1.2"}}]}}'
"#,
        );
        run_with(t, "T-1", quiet(), &fake).unwrap();
        let ran = Models::load(&dir);
        assert_eq!(ran.lead.as_deref(), Some("claude-sonnet-5-6"));
        assert_eq!(ran.workers, [old("T-1.1")].into(), "T-1.2 runs again, its version is not known");
        let t = Tracker::load(pr).unwrap();
        let using = t.get("T-1").unwrap().front.get("lead_using").unwrap();
        assert_eq!(using, crate::auto::pick(&t.project.card.front, &t.get("T-1").unwrap().front, None).key());
        assert!(!using.contains("claude"), "{using}");
        // a run that never reports its model shows none
        let (t, _pr) = setup("todo");
        let dir = runs_dir(&t, "T-1");
        before.save(&dir).unwrap();
        run_with(t, "T-1", quiet(), &FakeClaude::new("true")).unwrap();
        assert_eq!(Models::load(&dir), Models { lead: None, ..before.clone() });

        // a run that fails before claude starts has already dropped the old lead version
        let (t, _pr) = setup("in_progress");
        let dir = runs_dir(&t, "T-1");
        before.save(&dir).unwrap();
        run_with(t, "T-1", quiet(), &FakeClaude::failing()).unwrap_err();
        assert_eq!(Models::load(&dir), Models { lead: None, ..before });

        // nonzero exit: the phase says failed, History carries the exit status
        let (t, pr) = setup("in_progress");
        let fake = FakeClaude::new("echo '{\"type\":\"system\",\"subtype\":\"init\"}'\nexit 3\n");
        run_with(t, "T-1", quiet(), &fake).unwrap();
        let t = Tracker::load(pr.clone()).unwrap();
        let ph = crate::phase::read(&t, "T-1").unwrap();
        assert_eq!((ph.phase.as_str(), ph.detail.contains("exit")), (crate::phase::FAILED, true), "{}", ph.detail);
        assert!(t.get("T-1").unwrap().section("History").unwrap_or_default().contains("lead run #1 ended (claude exited with"));

        // claude cannot be started: an error, no pid file left, nothing run
        let (t, _pr) = setup("in_progress");
        let fake = FakeClaude::failing();
        let err = run_with(t, "T-1", quiet(), &fake).unwrap_err();
        assert!(format!("{err:#}").contains("failed to start `claude`"), "{err:#}");
        assert_eq!(fake.spawned.borrow().len(), 1);

        // dry run: prints the command, starts nothing
        let (t, _pr) = setup("todo");
        let fake = FakeClaude::new(OK);
        run_with(t, "T-1", RunOpts { dry_run: true, ..quiet() }, &fake).unwrap();
        assert!(fake.spawned.borrow().is_empty());

        // a task that is Done has nothing for a lead to do
        let (t, _pr) = setup("done");
        let fake = FakeClaude::new(OK);
        assert!(run_with(t, "T-1", quiet(), &fake).is_err());
        assert!(fake.spawned.borrow().is_empty());
    }
    #[test]
    fn background_wait_limit_env_and_stop_reason_in_history() {
        const VAR: &str = "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS";
        let _home = crate::test_env::home_lock();
        let before = std::env::var_os(VAR);

        std::env::remove_var(VAR);
        // interactive sessions only scrub the environment (session/spawn.rs): the limit is not theirs
        let mut interactive = Command::new("claude");
        scrub_claude_env(&mut interactive);
        assert!(!interactive.get_envs().any(|(k, _)| k == VAR));

        let (t, _pr) = setup("in_progress");
        let fake = FakeClaude::new(OK);
        run_with(t, "T-1", quiet(), &fake).unwrap();
        assert_eq!(fake.spawned.borrow()[0].env(VAR), Some("7200000"));

        // the user's own value is inherited, not overwritten; the lead ends in Impediment
        std::env::set_var(VAR, "0");
        let (t, pr) = setup("in_progress");
        let script = r#"echo 'Background tasks still running 10m after the last turn (subagent "a", subagent "b"); stopping them. Set CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS=0 to wait indefinitely.' >&2
card="$TASKFLOW_HOME/projects/p/tasks/T-1.md"
sed 's/^status: in_progress/status: impediment/' "$card" > "$card.new" && mv "$card.new" "$card"
"#;
        let fake = FakeClaude::new(script);
        run_with(t, "T-1", quiet(), &fake).unwrap();
        assert!(!fake.spawned.borrow()[0].env.contains_key(VAR));
        match before {
            Some(v) => std::env::set_var(VAR, v),
            None => std::env::remove_var(VAR),
        }
        let t = Tracker::load(pr).unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "impediment");
        let hist = c.section("History").unwrap_or_default();
        assert!(
            hist.contains(
                r#"tf: claude stopped background tasks still running 10m after the lead's last turn: subagent "a", subagent "b""#
            ),
            "{hist}"
        );
    }

    #[test]
    fn handoff_to_chrome_runs_a_new_session_on_a_chrome_account_and_waits_when_limited() {
        let _home = crate::test_env::home_lock();
        let (_t, pr) = setup("in_progress");
        let home = tf_core::store::home();
        fs::write(
            home.join("config.yml"),
            "accounts:\n  - name: plain\n    config_dir: /plain\n  - name: chr\n    config_dir: /chr\n    chrome: true\n",
        )
        .unwrap();
        let card = pr.dir.join("tasks/T-1.md");
        fs::write(
            &card,
            "---\nid: T-1\ntitle: x\nstatus: in_progress\nlead_account: plain\nlead_session: old-session\nneeds: chrome\nhandoff: chrome\nhandoff_why: read the dashboard\n---\n\n## Hand-off\nbranch t-1, left: read the dashboard\n\n## History\n",
        )
        .unwrap();
        // the only Chrome account is limited: not started, the hand-off stays pending
        fs::write(home.join("usage_limit.chr"), r#"{"until": 4102444800, "backoff": 0, "text": "limit"}"#).unwrap();
        let fake = FakeClaude::new(OK);
        let err = run_with(Tracker::load(pr.clone()).unwrap(), "T-1", quiet(), &fake).unwrap_err();
        assert!(format!("{err:#}").contains("not started"), "{err:#}");
        assert!(fake.spawned.borrow().is_empty());
        // free again: a new session (not --resume) on the Chrome account, with the hand-off in the prompt
        fs::remove_file(home.join("usage_limit.chr")).unwrap();
        run_with(Tracker::load(pr.clone()).unwrap(), "T-1", quiet(), &fake).unwrap();
        let spawned = fake.spawned.borrow();
        let s = &spawned[0];
        assert!(s.arg_after("--resume").is_none() && s.arg_after("--session-id").is_some());
        assert_eq!(s.env("CLAUDE_CONFIG_DIR"), Some("/chr"));
        let p = s.arg_after("-p").unwrap();
        assert!(p.contains("branch t-1, left: read the dashboard") && p.contains("NEW lead session"), "{p}");
        let t = Tracker::load(pr).unwrap();
        let c = t.get("T-1").unwrap();
        assert!(!crate::handoff::pending(c));
        assert!(c.section("History").unwrap().contains("moved to account chr for Chrome: read the dashboard"));
        // TASKFLOW_HOME outlives the test: tests without the lock must not find two accounts there
        fs::remove_file(home.join("config.yml")).unwrap();
    }
}
