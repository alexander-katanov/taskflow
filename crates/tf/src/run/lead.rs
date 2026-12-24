//! The lead: its session, live state while it runs, and the stream-json watchers.

use super::tasks::TaskEvent;
use super::*;

pub(super) const LEAD: &str = include_str!("../../../../prompts/LEAD.md");

/// Above this context size a continued session costs more per step than a fresh lead reading the card.
const MAX_RESUME_TOKENS: u64 = 150_000;

/// How long `claude -p` waits for background subagents after the lead's last turn (2 h; its own
/// default is 10 min, too short for a worker continued with `SendMessage`).
const BG_WAIT_CEILING_MS: &str = "7200000";

/// Each task keeps one lead session (`lead_session` in the card): a rerun continues it with
/// `--resume`, so the lead doesn't re-read the code it already knows. A new session starts when
/// there is none yet, its transcript is gone, or it grew too big; the card is enough to go on.
pub(super) enum LeadSession {
    New(String),
    Continue(String),
}

pub(super) fn lead_session(card: &tf_core::Card, fresh: bool) -> LeadSession {
    // a hand-off to a Chrome account always starts a new session
    if !fresh && !crate::handoff::pending(card) {
        if let Some(sid) = card.front.get("lead_session").filter(|s| !s.is_empty()) {
            if let Some(p) = crate::session::find_transcript(&sid) {
                if context_tokens(&p).unwrap_or(0) <= MAX_RESUME_TOKENS {
                    return LeadSession::Continue(sid);
                }
            }
        }
    }
    LeadSession::New(crate::session::new_uuid())
}

/// Context size at the end of a session: the last assistant message's input tokens.
fn context_tokens(transcript: &Path) -> Option<u64> {
    let text = fs::read_to_string(transcript).ok()?;
    text.lines().rev().filter(|l| l.contains("\"usage\"")).find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        let u = v.get("message")?.get("usage")?;
        let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        Some(n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens"))
    })
}

/// History lines written since the last lead run ended: what the human did in between.
pub(super) fn since_last_run(card: &tf_core::Card) -> Vec<String> {
    let h = card.section("History").unwrap_or_default();
    let lines: Vec<&str> = h.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.iter().rposition(|l| l.contains(" tf: lead run #") && l.contains(" ended")).map_or(0, |i| i + 1);
    let tail = &lines[start..];
    tail[tail.len().saturating_sub(15)..].iter().map(|l| l.trim().to_string()).collect()
}

/// What the flusher thread writes to the state file while the lead runs: at most every 2 seconds,
/// so a busy lead does not write a file per event. `last_event` is the time of the last event.
pub(super) struct Live {
    pub(super) phase: &'static str,
    pub(super) detail: String,
    pub(super) step_since: u64,
    pub(super) last_event: u64,
    pub(super) dirty: bool,
    pub(super) flushed: std::time::Instant,
}

impl Live {
    pub(super) fn new(phase: &'static str, detail: &str) -> Live {
        Live {
            phase,
            detail: detail.into(),
            step_since: 0,
            last_event: crate::phase::now(),
            dirty: true,
            flushed: std::time::Instant::now() - std::time::Duration::from_secs(10),
        }
    }

    pub(super) fn touch(&mut self, phase: &'static str, detail: String, step_since: u64) {
        if self.phase == crate::phase::STOPPING && phase == crate::phase::RUNNING {
            // stays "stopping" until the run ends
        } else {
            self.phase = phase;
            self.detail = detail;
            self.step_since = step_since;
        }
        self.last_event = crate::phase::now();
        self.dirty = true;
    }
}

/// The lead's tool calls in flight, for the phase file: "Bash ls -la", "waiting for subagent worker ×2, reviewer".
#[derive(Default)]
pub(super) struct Steps {
    /// tool_use id, label, start, subagent type (worker / reviewer / …) for an Agent call
    inflight: Vec<(String, String, u64, Option<String>)>,
    /// task id, subagent type, start: backgrounded subagents until their notification
    background: Vec<(String, String, u64)>,
}

impl Steps {
    pub(super) fn event(&mut self, v: &Value) {
        match super::tasks::parse(v) {
            Some(TaskEvent::Started { task_id, tool_use_id, kind, backgrounded: true, .. }) => {
                // its call returns at once: count it here, not there
                self.inflight.retain(|(i, ..)| i != tool_use_id);
                self.background.retain(|(i, ..)| i != task_id);
                self.background.push((task_id.to_string(), kind.to_string(), crate::phase::now()));
            }
            Some(TaskEvent::Ended { task_id, .. }) => self.background.retain(|(i, ..)| i != task_id),
            _ => {}
        }
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        let content = v.pointer("/message/content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    let (Some(id), Some(name)) = (c.get("id").and_then(Value::as_str), c.get("name").and_then(Value::as_str)) else {
                        continue;
                    };
                    let input = c.get("input").cloned().unwrap_or(Value::Null);
                    let sub = matches!(name, "Agent" | "Task").then(|| {
                        input.get("subagent_type").and_then(Value::as_str).unwrap_or("agent").trim_start_matches("tf-").to_string()
                    });
                    let label = match &sub {
                        Some(ty) => format!("{}{ty}", crate::phase::SUBAGENT_PREFIX),
                        None => one_line(&format!("{name} {}", tool_summary(name, &input)), 60),
                    };
                    self.inflight.push((id.to_string(), label, crate::phase::now(), sub));
                }
            }
            Some("user") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_result")) {
                    if let Some(id) = c.get("tool_use_id").and_then(Value::as_str) {
                        self.inflight.retain(|(i, ..)| i != id);
                    }
                }
            }
            _ => {}
        }
    }

    /// The step to show: every subagent in flight (`waiting for subagent worker ×2, reviewer`, since
    /// the oldest of them started), else the oldest call still in flight, else "thinking".
    pub(super) fn current(&self) -> (String, u64) {
        let mut kinds: Vec<(&str, usize)> = vec![];
        let mut since: Option<u64> = None;
        let background = self.background.iter().map(|(_, ty, t)| (ty, *t));
        let calls = self.inflight.iter().filter_map(|(_, _, t, sub)| Some((sub.as_ref()?, *t)));
        for (ty, t) in background.chain(calls) {
            since = Some(since.map_or(t, |s| s.min(t)));
            match kinds.iter_mut().find(|(k, _)| k == ty) {
                Some((_, n)) => *n += 1,
                None => kinds.push((ty, 1)),
            }
        }
        if let Some(since) = since {
            let list: Vec<String> = kinds.iter().map(|(k, n)| if *n > 1 { format!("{k} ×{n}") } else { k.to_string() }).collect();
            return (format!("{}{}", crate::phase::SUBAGENT_PREFIX, list.join(", ")), since);
        }
        match self.inflight.first() {
            Some((_, l, t, _)) => (l.clone(), *t),
            None => ("thinking".into(), 0),
        }
    }
}

/// Tracks the lead's own tool calls that are in flight (a `tool_use` of a top-level assistant event
/// until its `tool_result`). A worker Agent call is such a call, so while a worker runs there is no
/// safe point. Events of subagents (with `parent_tool_use_id`) are ignored.
#[derive(Default)]
pub(super) struct SafePoints {
    in_flight: std::collections::HashSet<String>,
    /// Task ids of backgrounded subagents still running.
    pending: std::collections::HashSet<String>,
    /// One of them ended and the lead has not taken up its report yet. (`result` events can be
    /// held back to the very end of a run, so they cannot be counted.)
    report_due: bool,
}

impl SafePoints {
    pub(super) fn event(&mut self, v: &Value) {
        match super::tasks::parse(v) {
            Some(TaskEvent::Started { task_id, backgrounded: true, .. }) => {
                self.pending.insert(task_id.to_string());
            }
            Some(TaskEvent::Ended { task_id, .. }) => self.report_due |= self.pending.remove(task_id),
            _ => {}
        }
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        let content = v.pointer("/message/content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                self.report_due = false;
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    if let Some(id) = c.get("id").and_then(Value::as_str) {
                        self.in_flight.insert(id.to_string());
                    }
                }
            }
            Some("result") => self.report_due = false,
            Some("user") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_result")) {
                    if let Some(id) = c.get("tool_use_id").and_then(Value::as_str) {
                        self.in_flight.remove(id);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn is_safe(&self) -> bool {
        self.in_flight.is_empty() && self.pending.is_empty() && !self.report_due
    }
}

#[cfg(test)]
mod safe_point_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn use_(id: &str, parent: &str) -> Value {
        ev(&format!(
            r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Agent","input":{{}}}}]}}}}"#
        ))
    }

    fn result(id: &str, parent: &str) -> Value {
        ev(&format!(
            r#"{{"type":"user","parent_tool_use_id":{parent},"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}"}}]}}}}"#
        ))
    }

    #[test]
    fn safe_only_when_no_top_level_call_in_flight() {
        let mut s = SafePoints::default();
        assert!(s.is_safe());
        s.event(&ev(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"hi"}]}}"#));
        assert!(s.is_safe());
        s.event(&use_("a", "null"));
        s.event(&use_("b", "null"));
        assert!(!s.is_safe());
        s.event(&result("a", "null"));
        assert!(!s.is_safe());
        s.event(&result("b", "null"));
        assert!(s.is_safe());
    }

    #[test]
    fn pause_only_overrides_in_progress() {
        assert!(pause_applies("in_progress"));
        for st in ["needs_input", "impediment", "review", "backlog"] {
            assert!(!pause_applies(st), "{st}");
        }
    }

    #[test]
    fn subagent_events_are_ignored() {
        let mut s = SafePoints::default();
        s.event(&use_("w", "null")); // worker Agent call of the lead
        s.event(&use_("x", "\"w\"")); // a tool call inside the worker
        s.event(&result("x", "\"w\""));
        assert!(!s.is_safe());
        s.event(&use_("y", "\"w\""));
        s.event(&result("w", "null"));
        assert!(s.is_safe());
    }
}

#[cfg(test)]
mod steps_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    pub(super) fn current_step_is_the_oldest_call_in_flight_and_clears_on_result() {
        let mut s = Steps::default();
        assert_eq!(s.current().0, "thinking");
        s.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Agent","input":{"subagent_type":"tf-worker"}}]}}"#));
        s.event(&ev(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"Bash","input":{"command":"ls -la"}}]}}"#,
        ));
        assert_eq!(s.current().0, "waiting for subagent worker");
        // events of subagents are ignored
        s.event(&ev(r#"{"type":"assistant","parent_tool_use_id":"a","message":{"content":[{"type":"tool_use","id":"c","name":"Read","input":{"file_path":"/x"}}]}}"#));
        assert_eq!(s.inflight.len(), 2);
        s.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}"#));
        assert_eq!(s.current().0, "Bash ls -la");
        s.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b"}]}}"#));
        assert_eq!(s.current().0, "thinking");
    }

    #[test]
    fn several_subagents_in_flight_are_all_named() {
        let mut s = Steps::default();
        for (id, ty) in [("a", "tf-worker"), ("b", "tf-reviewer"), ("c", "tf-worker")] {
            s.event(&ev(&format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"subagent_type":"{ty}"}}}}]}}}}"#
            )));
        }
        assert_eq!(s.current().0, "waiting for subagent worker ×2, reviewer");
        s.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}"#));
        assert_eq!(s.current().0, "waiting for subagent reviewer, worker");
    }
}

/// The Git state block of the lead prompt: fetches, so it runs after the task has left ToDo.
pub(super) fn git_block(t: &mut Tracker, id: &str, card: &tf_core::Card, ws: &Workspace, work: &Path, report: bool) -> String {
    let title = card.front.get("title").unwrap_or_default();
    if ws.none {
        return format!("\n\n## Git state\nrepos: none — no code copy; if you need code: tf set {id} repos=… then tf workspace {id}");
    }
    // a copy does not exist yet at this point: describe the source repos it is made from
    if ws.lazy {
        return format!(
                "\n\n## Git state\nNo copy and no fetch yet: this project has more than {LAZY_REPOS} repos and the card has no `repos:`. \
                 Your work path ({}) is an empty folder. Decide which repos this task needs, then follow \"Many repos\" in your instructions.\n\
                 Valid `repos:` names: {}",
                work.display(),
                project_repo_names(&t.project).map(|n| n.join(", ")).unwrap_or_default()
            );
    }
    let dirs: Vec<PathBuf> =
        if ws.repos.is_empty() { vec![work.to_path_buf()] } else { ws.repos.iter().map(|(src, _)| src.clone()).collect() };
    let mut last = 0;
    let notes = fetch_all(&crate::adapters::RealGit, &dirs, &mut |done, total| {
        if report && total > 0 && done != last {
            last = done;
            if let Ok(c) = t.get_mut(id) {
                c.front.set_raw("prep", &format!("preparing (git fetch {done}/{total})"));
                let _ = t.save(id);
            }
            eprintln!("tf: {id}: preparing (git fetch {done}/{total})");
            crate::phase::write(t, id, crate::phase::PREPARING, &format!("git fetch {done}/{total}"), std::process::id(), 0);
        }
    });
    let base = card.front.get("base");
    let blocks: Vec<String> =
        dirs.iter().zip(&notes).map(|(d, n)| git_state(&crate::adapters::RealGit, d, id, &title, base.as_deref(), n.as_deref())).collect();
    let mut out = String::from("\n\n## Git state (collected by tf just now)\n");
    if let Some(names) = project_repo_names(&t.project) {
        out.push_str(&format!("Valid `repos:` names (as `tf set {id} repos=…` expects them): {}\n", names.join(", ")));
    }
    out.push_str(&blocks.join("\n"));
    if let Some((n, m)) = ws.selected {
        out.push_str(&format!("\n(repos: {n}/{m} of the project's repos selected by the card; only those were fetched and copied.)"));
    }
    if !ws.repos.is_empty() {
        out.push_str("\n(workspace: copy: your work path is a fresh worktree of each repo on branch tf/<ID>, created from origin's default branch; the state above is that of the source repos.)");
    }
    out
}

/// Several accounts: the strategy picks one for this run (a continued session stays on its own
/// account unless that is limited and the session file is visible elsewhere); 0/1: as before.
pub(super) fn choose_account(
    t: &Tracker,
    id: &str,
    card: &tf_core::Card,
    session: &Option<LeadSession>,
    opts: &RunOpts,
) -> Result<Option<crate::accounts::Account>> {
    let (accs, strat) = crate::accounts::load();
    let mut account: Option<crate::accounts::Account> = None;
    if accs.len() > 1 {
        use crate::accounts::{pick, pick_resume, Pick};
        let need = crate::browser::needs_chrome(card, &t.project.card);
        let lim = crate::accounts::limited_set(&accs);
        let rr = if opts.dry_run { 0 } else { crate::accounts::next_rr() };
        let chosen = match &session {
            Some(LeadSession::Continue(sid)) => {
                let prev = card.front.get("lead_account").and_then(|n| accs.iter().position(|a| a.name == n)).unwrap_or(0);
                pick_resume(strat, &accs, &lim, need, rr, prev, &|a| crate::accounts::session_visible(a, sid))
            }
            _ => pick(strat, &accs, &lim, need, rr),
        };
        match chosen {
            Pick::Use(i) => account = Some(accs[i].clone()),
            Pick::Wait if opts.force => account = accs.first().cloned(),
            Pick::Wait => {
                let why = crate::accounts::wait_reason(need)
                    .unwrap_or_else(|| "usage limit on its account, session not visible on another one".into());
                bail!("{id}: {why}; not started (--force to try anyway)");
            }
        }
    }
    Ok(account)
}

/// The first message of a lead run: a continued session gets what changed since its last run.
pub(super) fn lead_prompt(t: &Tracker, id: &str, card: &tf_core::Card, session: &Option<LeadSession>, n: usize, work: &Path) -> String {
    let first = lead_prompt_base(t, id, card, session, n, work);
    if crate::handoff::pending(card) {
        crate::handoff::prompt(card, id, n, &first)
    } else {
        first
    }
}

fn lead_prompt_base(t: &Tracker, id: &str, card: &tf_core::Card, session: &Option<LeadSession>, n: usize, work: &Path) -> String {
    let project_md = t.project.dir.join("PROJECT.md");
    match session {
        Some(LeadSession::Continue(_)) => {
            let since = since_last_run(card);
            let since = if since.is_empty() { "(nothing new in History)".to_string() } else { since.join("\n") };
            format!(
                "Run #{n} for task {id} ({now}). You are continuing your own earlier session for this task.\n\n\
                 Since your last run (from the card's History):\n{since}\n\n\
                 The card and the files may have changed since you last read them. Start with `tf show {id}`, \
                 and re-read any file before you rely on what you remember of it. Then carry on as your \
                 instructions say (Start of every run, step 2).",
                now = store::now_full(),
            )
        }
        _ => format!(
            "Task: {id}\nProject: {name}\nPROJECT.md: {pm}\nWork path: {work}\nThis is run #{n} for this task ({now}).\n\nStart with `tf show {id}`.",
            name = t.project.name,
            pm = project_md.display(),
            work = work.display(),
            now = store::now_full(),
        ),
    }
}

/// What `run_claude` needs from `run_with`.
pub(super) struct Launch<'a> {
    pub claude: &'a dyn crate::adapters::ClaudeRunner,
    pub t: &'a Tracker,
    pub id: &'a str,
    pub ws: &'a Workspace,
    pub args: &'a [String],
    pub account: &'a Option<crate::accounts::Account>,
    pub session: &'a Option<LeadSession>,
    pub opts: &'a RunOpts,
    pub n: usize,
    pub model_name: &'a str,
    pub work: &'a Path,
    pub me: u32,
    pub worker_effort: &'a Option<String>,
}

/// How a claude process ended.
pub(super) struct Ended {
    pub st: std::process::ExitStatus,
    pub fmt: Formatter,
    pub paused: bool,
    pub started: bool,
    pub limit_hit: Option<String>,
    pub err_path: PathBuf,
    pub pause_pending: bool,
}

/// Start claude for the lead, stream and log its events, pause it at a safe point when asked.
pub(super) fn run_claude(l: Launch) -> Result<Ended> {
    let Launch { claude, t, id, ws, args, account, session, opts, n, model_name, work, me, worker_effort } = l;
    let id = &id;
    let (t, ws) = (t, ws);
    let dir = runs_dir(t, id);
    fs::create_dir_all(&dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let log_path = dir.join(format!("{stamp}-run{n}.jsonl"));
    let err_path = dir.join(format!("{stamp}-run{n}.stderr"));
    let mut log = fs::File::create(&log_path)?;
    // the log pane shows each actor with the account of this run (not the card's later value)
    if let Some(a) = account.as_ref().filter(|_| crate::accounts::load().0.len() > 1) {
        writeln!(log, "{}", json!({"_ts": now_short(), super::format::ACCOUNT_KEY: a.name}))?;
    }

    let path_env = path_with_tf();
    let mut cmd = claude.command();
    cmd.args(args)
        .current_dir(&ws.cwd)
        .env("TF_PROJECT", &t.project.name)
        .env("TF_AS", "lead")
        .env("TF_TASK", id)
        .env("TASKFLOW_HOME", store::home())
        .env("PATH", path_env)
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(fs::File::create(&err_path)?));
    if std::env::var("MCP_TOOL_TIMEOUT").is_err() {
        cmd.env("MCP_TOOL_TIMEOUT", "300000");
    }
    if std::env::var_os("CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS").is_none() {
        cmd.env("CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS", BG_WAIT_CEILING_MS);
    }
    scrub_claude_env(&mut cmd);
    if let Some(a) = &account {
        crate::accounts::apply_env(&mut cmd, a, &crate::adapters::RealProcs)?;
    }
    if let Some(LeadSession::New(sid) | LeadSession::Continue(sid)) = &session {
        cmd.env("CLAUDE_SESSION_ID", sid);
    }
    if !opts.quiet {
        println!("{id} · lead run #{n} · {model_name} · {}", work.display());
        println!("log: {}", log_path.display());
    }
    let mut child = claude.spawn(&mut cmd).context("failed to start `claude` (is it on PATH?)")?;
    let _ = fs::write(pid_path(t, id), format!("{}\n", child.id()));
    let out = child.stdout.take().unwrap();
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Live::new(crate::phase::STARTING, "waiting for claude to start")));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::phase::write(t, id, crate::phase::STARTING, "waiting for claude to start", me, 0);
    let flusher = {
        let (shared, stop, sp) = (shared.clone(), stop.clone(), crate::phase::state_path(t, id));
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let mut l = shared.lock().unwrap();
                if l.dirty && l.flushed.elapsed() >= std::time::Duration::from_secs(2) {
                    l.dirty = false;
                    l.flushed = std::time::Instant::now();
                    crate::phase::write_at(&sp, l.phase, &l.detail, me, l.step_since, l.last_event);
                }
            }
        })
    };
    let mut steps = Steps::default();
    let mut fmt = Formatter {
        effort: worker_effort.clone().unwrap_or_else(|| "default".into()),
        default_model: effort(t.project.card.front.get("worker_model")).unwrap_or_else(|| "default".into()),
        ..Formatter::default()
    };
    if let Some(LeadSession::Continue(sid)) = &session {
        // claude's total at the end of this run includes the session's earlier runs
        fmt.base_cost = crate::usage::session_total(&dir, sid);
    }
    // models.json: what ran, for the card and `tf show`. A delivery run is not the card's lead run.
    let mut saved = Models::load(&dir);
    if !opts.deliver {
        fmt.ran = saved.clone();
    }
    let mut safe = SafePoints::default();
    let mut paused = false;
    let mut started = false;
    let mut limit_hit: Option<String> = None;
    for line in BufReader::new(out).lines() {
        let line = line?;
        let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
            writeln!(log, "{}", json!({"_ts": now_short(), "_raw": line}))?;
            continue;
        };
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        started |= v.get("type").and_then(Value::as_str) == Some("system") && v.get("subtype").and_then(Value::as_str) == Some("init");
        if let Some(o) = v.as_object_mut() {
            o.insert("_ts".into(), Value::String(ts.clone()));
        }
        writeln!(log, "{v}")?;
        log.flush()?;
        if limit_hit.is_none() {
            limit_hit = crate::limit::detect(&v);
        }
        // always formatted: it also collects the run's stats for History
        for (a, l) in fmt.event(&v) {
            if !opts.quiet {
                println!("{ts} {a:<14} {l}");
            }
        }
        if !opts.deliver {
            save_ran(&fmt.ran, &mut saved, &dir);
        }
        safe.event(&v);
        steps.event(&v);
        {
            let mut l = shared.lock().unwrap();
            let (detail, since) = steps.current();
            l.touch(
                if started { crate::phase::RUNNING } else { crate::phase::STARTING },
                if started { detail } else { "waiting for claude to start".into() },
                since,
            );
        }
        if !paused && pause_path(t, id).exists() {
            if safe.is_safe() {
                paused = true;
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            } else {
                let mut l = shared.lock().unwrap();
                l.phase = crate::phase::STOPPING;
                l.detail = "pause requested, stops at the next safe point".into();
                l.dirty = true;
            }
        }
    }
    let st = child.wait()?;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = flusher.join();
    crate::stats::record_run(t, id, &log_path, opts.deliver);
    let _ = fs::remove_file(pid_path(t, id));
    let pause_pending = pause_path(t, id).exists();
    let _ = fs::remove_file(pause_path(t, id));
    if paused || st.success() {
        crate::phase::write(t, id, crate::phase::FINISHED, if paused { "paused at a safe point" } else { "lead run ended" }, me, 0);
    } else {
        crate::phase::write(t, id, crate::phase::FAILED, &format!("claude exited with {st}"), me, 0);
    }
    Ok(Ended { st, fmt, paused, started, limit_hit, err_path, pause_pending })
}

/// Writes models.json when what ran changed. A failed write is only tried again at the next change:
/// the run matters more than the label.
fn save_ran(ran: &Models, saved: &mut Models, dir: &Path) {
    if ran != saved && ran.save(dir).is_ok() {
        *saved = ran.clone();
    }
}

/// The lead's `claude` arguments; `user_prompt` is the first message so far.
#[allow(clippy::too_many_arguments)]
pub(super) fn lead_args(
    t: &Tracker,
    id: &str,
    opts: &RunOpts,
    chrome: bool,
    account: &Option<crate::accounts::Account>,
    session: &Option<LeadSession>,
    pick: &crate::auto::Pick,
    model_name: &str,
    mut user_prompt: String,
    worker_effort: &Option<String>,
) -> Vec<String> {
    let lead_effort = pick.effort.clone();
    let pf = &t.project.card.front;
    let lead_off = crate::tools::resolve(pf, "lead");
    let worker_off = crate::tools::resolve(pf, "worker");
    let reviewer_off = crate::tools::resolve(pf, "reviewer");
    let (_, ignored) = crate::tools::lead_effective(&lead_off);
    if !ignored.is_empty() {
        eprintln!("tf: lead_tools_off: ignoring {} (the lead needs them)", ignored.join(", "));
    }
    if let Some(line) = crate::tools::turned_off_line(&lead_off, "lead", !chrome && !opts.deliver) {
        user_prompt.push_str("\n\n");
        user_prompt.push_str(&line);
    }
    if chrome {
        user_prompt.push_str(
            "\n\nBrowser: ON (Claude in Chrome, the human's own Chrome with their logins). Follow the Browser \
             safety rules in your instructions. Subagents do not get the browser through you: do the browser steps yourself.",
        );
    }
    if let Some(a) = &account {
        user_prompt.push_str(&format!(
            "\n\nAccount: {} (Claude in Chrome is {} on this account).",
            a.name,
            if a.can_chrome() { "available" } else { "not available" }
        ));
    }
    let agents = agents_json(&t.project.card, &worker_off, &reviewer_off, worker_effort);
    let mut args: Vec<String> = vec![
        "-p".into(),
        user_prompt,
        "--model".into(),
        model_name.to_string(),
        "--permission-mode".into(),
        "bypassPermissions".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--append-system-prompt".into(),
        prompt("LEAD.md", LEAD),
        "--agents".into(),
        agents.to_string(),
    ];
    args.extend(crate::tools::lead_args(&lead_off));
    if chrome {
        args.push("--chrome".into());
    }
    if let Some(e) = &lead_effort {
        args.push("--effort".into());
        args.push(e.clone());
    }
    // The advisor tool (advisorModel in the user's settings) re-sends the whole conversation to
    // another model, uncached, on every call. Leads run without it unless the project sets lead_advisor.
    let advisor = t.project.card.front.get("lead_advisor").filter(|a| !a.is_empty() && a != "off").unwrap_or_default();
    args.push("--settings".into());
    args.push(json!({ "advisorModel": advisor }).to_string());
    args.extend(["-n".into(), format!("{} {id} lead", t.project.name)]);
    match &session {
        Some(LeadSession::New(sid)) => args.extend(["--session-id".into(), sid.clone()]),
        Some(LeadSession::Continue(sid)) => args.extend(["--resume".into(), sid.clone()]),
        None => {}
    }
    args
}

/// What `run_with` records in History and on the card when the lead is about to start.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_start(
    t: &mut Tracker,
    id: &str,
    opts: &RunOpts,
    n: usize,
    status: &str,
    session: &Option<LeadSession>,
    card: &tf_core::Card,
    pick: &crate::auto::Pick,
    chrome: bool,
    account: &Option<crate::accounts::Account>,
    queued_before: &Option<crate::phase::Phase>,
) -> Result<()> {
    let queue_note = queued_before.as_ref().filter(|q| crate::phase::now().saturating_sub(q.since) >= crate::phase::LONG_SECS).map(|q| {
        format!(
            "- {} tf: started after {} in queue: {}",
            now_short(),
            crate::phase::dur(crate::phase::now().saturating_sub(q.since)),
            q.detail
        )
    });
    let how = match &session {
        Some(LeadSession::Continue(_)) => ", continues its session",
        Some(LeadSession::New(_)) if card.front.get("lead_session").is_some_and(|s| !s.is_empty()) => ", new session",
        _ => "",
    };
    if let Some(LeadSession::New(sid)) = &session {
        t.get_mut(id)?.front.set_raw("lead_session", sid);
    }
    if !opts.deliver {
        // until claude reports it, this run's lead version is not known: cleared before the card
        // names the new model, so the old version is never shown with it
        let dir = runs_dir(t, id);
        let mut ran = Models::load(&dir);
        if ran.lead.take().is_some() {
            ran.save(&dir)?;
        }
        // what this run uses: the card header shows it, and `tf set risk` compares against it
        let c = t.get_mut(id)?;
        if crate::handoff::pending(c) {
            let why = c.front.get("handoff_why").unwrap_or_default();
            let acc = account.as_ref().map_or("(default)", |a| a.name.as_str());
            c.append("History", &format!("- {} tf: moved to account {acc} for Chrome: {why}", now_short()));
            c.front.set_raw("handoff", "");
            c.front.set_raw("handoff_why", "");
        }
        c.front.set_raw("lead_using", &pick.key());
        c.front.set_raw("lead_using_auto", if pick.auto { "yes" } else { "" });
        c.front.set_raw("model_switch", "");
        c.front.set_raw("lead_browser", if chrome { "chrome" } else { "" });
        if let Some(a) = &account {
            c.front.set_raw("lead_account", &a.name);
        }
    }
    let how = if let Some(a) = &account { format!("{how}, account {}", a.name) } else { how.to_string() };
    let how = if pick.auto { format!("{how}, {} (auto)", pick.label().trim_end_matches(" (auto)")) } else { how.to_string() };
    if opts.deliver {
        let c = t.get_mut(id)?;
        c.append("History", &format!("- {} tf: delivery run #{n} started", now_short()));
        t.save(id)?;
    } else if status == "todo" {
        let c = t.get_mut(id)?;
        crate::ops::set_status_auto(c, "in_progress");
        c.append("History", &format!("- {} tf: ToDo → In Progress (lead run #{n}{how})", now_short()));
        t.save(id)?;
    } else {
        let c = t.get_mut(id)?;
        c.append("History", &format!("- {} tf: lead run #{n} started{how}", now_short()));
        t.save(id)?;
    }
    if let Some(l) = &queue_note {
        if let Ok(c) = t.get_mut(id) {
            c.append("History", l);
            let _ = t.save(id);
        }
    }
    Ok(())
}

/// Refuse a run that has nothing to do: a subtask, a lead already running, a wrong status, open blockers.
pub(super) fn check_startable(t: &Tracker, id: &str, card: &tf_core::Card, opts: &RunOpts) -> Result<()> {
    if card.parent().is_some() {
        bail!("{id} is a subtask; run its task's lead instead");
    }
    let status = card.status();
    if let Some(pid) = running_lead(t, id) {
        bail!("{id}: a lead is already running (pid {pid})");
    }
    let ob = t.open_blockers(card);
    if opts.deliver {
        if status != "done" {
            bail!("{id}: delivery runs only after accept (now {})", model::label(&status));
        }
        if after_accept_steps(t, id).is_empty() {
            bail!("{id}: no after_accept delivery steps for this task");
        }
        if !opts.force && card.front.get("delivered").is_some() {
            bail!("{id}: delivery already ran (delivered: {}); --force to rerun", card.front.get("delivered").unwrap());
        }
    } else {
        match status.as_str() {
            "todo" | "in_progress" if ob.is_empty() || opts.force => {}
            "todo" | "in_progress" => {
                let s: Vec<_> = ob.iter().map(|(b, s)| format!("{b} ({s})")).collect();
                bail!("{id}: open blockers: {}", s.join(", "));
            }
            _ if opts.force => {}
            s => bail!("{id} is {}: nothing for a lead to do (use --force to run anyway)", model::label(s)),
        }
    }
    Ok(())
}

/// Record the run in History and report how it ended; returns the reloaded tracker and the status after.
pub(super) fn record_end(
    t: &Tracker,
    id: &str,
    opts: &RunOpts,
    n: usize,
    st: std::process::ExitStatus,
    fmt: &Formatter,
    err_path: &Path,
) -> Result<(Tracker, String)> {
    let mut t = Tracker::load(t.project.clone())?;
    let after = t.get(id)?.status();
    let stats = fmt.stats.clone().unwrap_or_else(|| format!("claude exited with {st}"));
    let kind = if opts.deliver { "delivery" } else { "lead" };
    let c = t.get_mut(id)?;
    if opts.deliver && c.front.get("delivered").is_none() {
        c.front.set_raw("delivered", "failed");
        c.append("History", &format!("- {} tf: delivery ended without a result, marked delivered: failed", now_short()));
    }
    for l in fmt.history_lines() {
        c.append("History", &l);
    }
    let stderr = fs::read_to_string(err_path).unwrap_or_default();
    for (limit, list) in stderr.lines().filter_map(super::tasks::stopped_line) {
        c.append(
            "History",
            &format!(
                "- {} tf: claude stopped background tasks still running {limit} after the lead's last turn: {}",
                now_short(),
                one_line(list, 300)
            ),
        );
    }
    c.append("History", &format!("- {} tf: {kind} run #{n} ended ({stats}), status {}", now_short(), model::label(&after)));
    if let Some(l) = fmt.summary_line() {
        c.append("History", &l);
    }
    t.save(id)?;
    if opts.deliver {
        cleanup_closed(&mut t, id);
    }
    println!("\n{id}: {} · {stats}", model::label(&after));
    Ok((t, after))
}
