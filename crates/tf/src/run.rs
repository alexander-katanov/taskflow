//! `tf run`: start a lead (headless `claude -p`) for one task, and `tf log`: read its runs.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tf_core::model;
use tf_core::store::{self, normalize_id, now_short};
use tf_core::{Project, Tracker};

const LEAD: &str = include_str!("../../../prompts/LEAD.md");
const WORKER: &str = include_str!("../../../prompts/WORKER.md");
const REVIEWER: &str = include_str!("../../../prompts/REVIEWER.md");

/// A prompt from `$TASKFLOW_HOME/prompts/<name>` overrides the built-in one.
fn prompt(name: &str, builtin: &str) -> String {
    let p = store::home().join("prompts").join(name);
    fs::read_to_string(p).unwrap_or_else(|_| builtin.to_string())
}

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

/// Above this context size a continued session costs more per step than a fresh lead reading the card.
const MAX_RESUME_TOKENS: u64 = 150_000;

/// Each task keeps one lead session (`lead_session` in the card): a rerun continues it with
/// `--resume`, so the lead doesn't re-read the code it already knows. A new session starts when
/// there is none yet, its transcript is gone, or it grew too big; the card is enough to go on.
enum LeadSession {
    New(String),
    Continue(String),
}

fn lead_session(card: &tf_core::Card, fresh: bool) -> LeadSession {
    if !fresh {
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
fn since_last_run(card: &tf_core::Card) -> Vec<String> {
    let h = card.section("History").unwrap_or_default();
    let lines: Vec<&str> = h.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.iter().rposition(|l| l.contains(" tf: lead run #") && l.contains(" ended")).map_or(0, |i| i + 1);
    let tail = &lines[start..];
    tail[tail.len().saturating_sub(15)..].iter().map(|l| l.trim().to_string()).collect()
}

fn runs_dir(t: &Tracker, id: &str) -> PathBuf {
    t.project.runs_dir().join(id)
}

fn pid_path(t: &Tracker, id: &str) -> PathBuf {
    runs_dir(t, id).join("lead.pid")
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // signal 0: existence check only; EPERM still means the process exists
    let r = unsafe { libc::kill(pid as i32, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Pid of the task's lead if one is running right now (stale pid files are ignored).
pub fn running_lead(t: &Tracker, id: &str) -> Option<u32> {
    let pid: u32 = fs::read_to_string(pid_path(t, id)).ok()?.trim().parse().ok()?;
    pid_alive(pid).then_some(pid)
}

fn pause_path(t: &Tracker, id: &str) -> PathBuf {
    runs_dir(t, id).join("pause")
}

pub fn pause_requested(t: &Tracker, id: &str) -> bool {
    pause_path(t, id).exists()
}

/// A pause request with no live run behind it. It is real (the task goes to Backlog, History
/// "paused while waiting to start") when it is newer than the last state of the previous run;
/// older than that it is a leftover of a killed run and is just dropped. Returns true when paused.
pub fn settle_pause(t: &mut Tracker, id: &str) -> Result<bool> {
    let pp = pause_path(t, id);
    let Ok(meta) = fs::metadata(&pp) else { return Ok(false) };
    if crate::phase::run_alive(t, id) || running_lead(t, id).is_some() {
        return Ok(false);
    }
    let asked = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let last = crate::phase::read(t, id).map(|p| p.updated);
    let _ = fs::remove_file(&pp);
    if !last.is_some_and(|l| asked >= l) {
        return Ok(false);
    }
    let mut t2 = Tracker::load(t.project.clone())?;
    let c = t2.get_mut(id)?;
    if !matches!(c.status().as_str(), "todo" | "in_progress") {
        return Ok(false);
    }
    c.front.set_raw("status", "backlog");
    c.front.set_raw("prep", "");
    c.append("History", &format!("- {} tf: paused while waiting to start; status Backlog, resume: ToDo", now_short()));
    t2.save(id)?;
    crate::phase::clear(t, id);
    Ok(true)
}

/// Asks the running lead to stop at the next safe point (see `SafePoints`).
pub fn request_pause(t: &Tracker, id: &str) -> Result<()> {
    fs::create_dir_all(runs_dir(t, id))?;
    fs::write(pause_path(t, id), format!("{}\n", now_short()))?;
    Ok(())
}

/// A pause request made while the run was still preparing: the lead must not start. Consumes the
/// request; the task goes to Backlog (if it is ToDo / In Progress) with a History line.
fn paused_during_prep(t: &mut Tracker, id: &str) -> Result<bool> {
    if !pause_path(t, id).exists() {
        return Ok(false);
    }
    paused_during_prep_forced(t, id)
}

fn paused_during_prep_forced(t: &mut Tracker, id: &str) -> Result<bool> {
    let _ = fs::remove_file(pause_path(t, id));
    let mut t2 = Tracker::load(t.project.clone())?;
    let c = t2.get_mut(id)?;
    c.front.set_raw("prep", "");
    if matches!(c.status().as_str(), "todo" | "in_progress") {
        c.front.set_raw("status", "backlog");
    }
    c.append("History", &format!("- {} tf: paused before the lead started (during preparation)", now_short()));
    t2.save(id)?;
    println!("\n{id}: paused before the lead started, Backlog");
    Ok(true)
}

/// After a pause stop the task goes to Backlog only if it is still In Progress; a lead that already
/// handed off (needs_input / impediment / review) keeps that status.
fn pause_applies(status: &str) -> bool {
    status == "in_progress"
}

/// What the flusher thread writes to the state file while the lead runs: at most every 2 seconds,
/// so a busy lead does not write a file per event. `last_event` is the time of the last event.
struct Live {
    phase: &'static str,
    detail: String,
    step_since: u64,
    last_event: u64,
    dirty: bool,
    flushed: std::time::Instant,
}

impl Live {
    fn new(phase: &'static str, detail: &str) -> Live {
        Live { phase, detail: detail.into(), step_since: 0, last_event: crate::phase::now(), dirty: true, flushed: std::time::Instant::now() - std::time::Duration::from_secs(10) }
    }

    fn touch(&mut self, phase: &'static str, detail: String, step_since: u64) {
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

/// The lead's tool calls in flight, for the phase file: "Bash ls -la", "waiting for subagent tf-worker".
#[derive(Default)]
struct Steps {
    inflight: Vec<(String, String, u64)>,
}

impl Steps {
    fn event(&mut self, v: &Value) {
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        let content = v.pointer("/message/content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    let (Some(id), Some(name)) = (c.get("id").and_then(Value::as_str), c.get("name").and_then(Value::as_str)) else { continue };
                    let input = c.get("input").cloned().unwrap_or(Value::Null);
                    let label = if matches!(name, "Agent" | "Task") {
                        let ty = input.get("subagent_type").and_then(Value::as_str).unwrap_or("agent");
                        format!("waiting for subagent {ty}")
                    } else {
                        one_line(&format!("{name} {}", tool_summary(name, &input)), 60)
                    };
                    self.inflight.push((id.to_string(), label, crate::phase::now()));
                }
            }
            Some("user") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_result")) {
                    if let Some(id) = c.get("tool_use_id").and_then(Value::as_str) {
                        self.inflight.retain(|(i, _, _)| i != id);
                    }
                }
            }
            _ => {}
        }
    }

    /// The step to show: the oldest call still in flight (a worker Agent call outlives the lead's own
    /// short ones), else "thinking".
    fn current(&self) -> (String, u64) {
        match self.inflight.first() {
            Some((_, l, t)) => (l.clone(), *t),
            None => ("thinking".into(), 0),
        }
    }
}

/// Tracks the lead's own tool calls that are in flight (a `tool_use` of a top-level assistant event
/// until its `tool_result`). A worker Agent call is such a call, so while a worker runs there is no
/// safe point. Events of subagents (with `parent_tool_use_id`) are ignored.
#[derive(Default)]
struct SafePoints {
    in_flight: std::collections::HashSet<String>,
    /// Results still to come after a `SendMessage` to a subagent: the lead's turn ends right after
    /// it (result #1) and the subagent's reply arrives as a new turn (result #2). Until then
    /// the run is busy.
    awaiting_results: u32,
}

impl SafePoints {
    fn event(&mut self, v: &Value) {
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return;
        }
        let content = v.pointer("/message/content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    if let Some(id) = c.get("id").and_then(Value::as_str) {
                        self.in_flight.insert(id.to_string());
                    }
                    if c.get("name").and_then(Value::as_str) == Some("SendMessage") {
                        self.awaiting_results = 2;
                    }
                }
            }
            Some("result") => self.awaiting_results = self.awaiting_results.saturating_sub(1),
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

    fn is_safe(&self) -> bool {
        self.in_flight.is_empty() && self.awaiting_results == 0
    }
}

/// `workspace: in_place` (the default): every lead edits the project folder itself.
pub fn in_place(p: &Project) -> bool {
    p.card.front.get("workspace").unwrap_or_else(|| "in_place".into()) == "in_place"
}

/// How many leads of the project the dispatcher runs at once: `max_leads` (default 1), but only 1
/// for `in_place`, where everyone edits the same folder. The dispatcher and the TUI both use this.
pub fn lead_limit(p: &Project) -> usize {
    if in_place(p) {
        return 1;
    }
    p.card.front.get("max_leads").and_then(|v| v.trim().parse().ok()).unwrap_or(1).max(1)
}

/// The `after_accept` steps for a task: none if the task says `delivery: none`.
pub fn after_accept_steps(t: &Tracker, id: &str) -> Vec<String> {
    let Ok(c) = t.get(id) else { return vec![] };
    if c.front.get("delivery").as_deref() == Some("none") {
        return vec![];
    }
    t.project.card.front.get_nested_list("delivery", "after_accept")
}

fn list_runs(t: &Tracker, id: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(runs_dir(t, id))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Where the lead starts and where it works: `cwd` is always the project folder (so the project's
/// commands, skills and hooks load), `work` is the folder the lead edits.
struct Workspace {
    cwd: PathBuf,
    work: PathBuf,
    /// `copy` mode: (source repo, copy) pairs to create, and files to copy in.
    repos: Vec<(PathBuf, PathBuf)>,
    files: Vec<String>,
    /// `workspace: copy` is configured (the lead may still work in place, see `choose_workspace`).
    copy: bool,
    /// a many-repo project and the card has not chosen its repos yet: no copies and no fetch are
    /// made; the lead picks `repos:` and runs `tf workspace` (see LEAD.md)
    lazy: bool,
    /// (repos the card selected, repos the project has) when the card narrows them
    selected: Option<(usize, usize)>,
    /// the card says `repos: none`: the task needs no code; no copy, no fetch, no git calls
    none: bool,
}

/// A project with more repos than this makes the lead choose its repos before any copy is made.
const LAZY_REPOS: usize = 5;

/// `repos: none` on a card: the task needs no code (no copy, no fetch, no git).
pub const REPOS_NONE: &str = "none";

/// Canonical form of one `repos:` name: the exact repo name, else the one repo whose last path
/// component equals it (`billing-api` → `repo/billing-api`). Unknown or ambiguous: an error naming
/// only the closest candidates, never the whole list.
fn canon_repo(all: &[String], name: &str) -> std::result::Result<String, String> {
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
        return if names.len() == 1 { Ok(vec![REPOS_NONE.to_string()]) } else { Err("repos: `none` cannot be combined with repo names".into()) };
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
fn narrow_repos(kept: Vec<(String, PathBuf)>, only: &[String], id: &str) -> Result<Vec<(String, PathBuf)>> {
    if only.is_empty() || only.iter().any(|o| o == "*") {
        return Ok(kept);
    }
    let names: Vec<String> = kept.iter().map(|(r, _)| r.clone()).collect();
    let only = canon_repos(&names, only).map_err(|e| anyhow::anyhow!("card {id}: repos: {e}; fix `repos:` on the card (`tf set {id} repos=…`)"))?;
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

fn lock_path(t: &Tracker) -> PathBuf {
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
fn choose_workspace(t: &Tracker, id: &str, w: &mut Workspace, dry: bool) -> Option<ProjectLock> {
    if !w.copy || w.repos.iter().all(|(_, d)| d.join(".git").exists()) {
        return None;
    }
    let path = lock_path(t);
    let lock = if dry {
        lock_holder(&path).is_none().then(|| ProjectLock(PathBuf::new()))
    } else {
        try_lock(&path, id)
    };
    let lock = lock?;
    w.work = w.cwd.clone();
    w.repos.clear();
    w.files.clear();
    if dry { None } else { Some(lock) }
}

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs `cmd` without ever waiting on a person: stdin closed, output captured, killed after
/// `limit`. Returns (success, stdout, stderr).
fn run_bounded(mut cmd: Command, limit: std::time::Duration) -> Result<(bool, String, String)> {
    use std::io::Read;
    use std::time::Instant;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = Instant::now();
    let ok = loop {
        if let Some(st) = child.try_wait()? {
            break st.success();
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out after {}s", limit.as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    Ok((ok, out.join().unwrap_or_default(), err.join().unwrap_or_default()))
}

/// git, non-interactive (no credential/editor/pager prompts, stdin closed) and bounded in time,
/// so a stuck git shows an error instead of freezing `tf` or the TUI.
#[track_caller]
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_for(dir, args, GIT_TIMEOUT)
}

#[track_caller]
fn git_for(dir: &Path, args: &[&str], limit: std::time::Duration) -> Result<String> {
    let mut sp = tf_core::trace::command("git", args, dir);
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").env("GIT_PAGER", "cat").env("GIT_OPTIONAL_LOCKS", "0").env("GIT_ASKPASS", "true");
    let (ok, out, err) = run_bounded(c, limit).map_err(|e| {
        if format!("{e}").contains("timed out") { sp.timeout() } else { sp.fail() }
        anyhow::anyhow!("git {}: {e}", args.join(" "))
    })?;
    if !ok {
        // `rev-parse --verify --quiet <ref>` exits 1 with no message when the ref is absent: a normal answer
        if !(err.trim().is_empty() && args.contains(&"--verify") && args.contains(&"--quiet")) {
            sp.fail();
        }
        bail!("git {}: {}", args.join(" "), err.trim());
    }
    Ok(out.trim().to_string())
}

const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// A fetch younger than this (5 min) is not repeated (FETCH_HEAD's age).
const FETCH_FRESH: std::time::Duration = std::time::Duration::from_secs(300);

fn fetch_is_fresh(gitdir: &Path, fresh: std::time::Duration) -> bool {
    fs::metadata(gitdir.join("FETCH_HEAD")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < fresh)
}

/// `git fetch origin` once per object store (worktrees share one): skipped when FETCH_HEAD is
/// fresh, serialized by a lock file in the git dir so parallel runs don't fetch the same repo
/// twice, and bounded by `limit`. Returns a note when the fetch failed or timed out.
fn fetch_repo(dir: &Path, fresh: std::time::Duration, limit: std::time::Duration) -> Option<String> {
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
                let stale = fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|a| a > limit * 2);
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
    let res = if fetch_is_fresh(&key, fresh) { Ok(String::new()) } else { git_for(dir, &["fetch", "--quiet", "origin"], limit) };
    let _ = fs::remove_file(&lock);
    res.err().map(|e| {
        let e = format!("{e}");
        if e.contains("timed out") { format!("fetch timed out after {}s (state may be stale)", limit.as_secs()) } else { format!("fetch failed (state may be stale): {e}") }
    })
}

/// Fetches each distinct object store among `dirs` in parallel (at most 8 at once); `progress(done,
/// total)` is called as fetches finish. Returns, per dir, the fetch note (None = fine).
fn fetch_all(dirs: &[PathBuf], progress: &mut dyn FnMut(usize, usize)) -> Vec<Option<String>> {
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
                let _ = tx.send((k, fetch_repo(&dirs[i], FETCH_FRESH, FETCH_TIMEOUT)));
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
fn origin_default(dir: &Path) -> Option<String> {
    if let Ok(h) = git(dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        if !h.is_empty() {
            return Some(h);
        }
    }
    ["origin/main", "origin/master"].iter().find(|b| git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{b}")]).is_ok()).map(|b| b.to_string())
}

/// The ref a task starts from: `origin/<base>` when the card names a base (None if origin has no
/// such branch), else the repo's default branch (`origin/HEAD`, never hard-coded).
fn base_ref(dir: &Path, base: Option<&str>) -> Option<String> {
    match base.filter(|b| !b.is_empty()) {
        Some(b) => {
            let r = format!("origin/{b}");
            git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{r}")]).ok().map(|_| r)
        }
        None => origin_default(dir),
    }
}

/// Branch name the lead should use for a task: `t-N-<slug of the title>`.
pub fn task_branch(id: &str, title: &str) -> String {
    let slug: String = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().take(5).collect::<Vec<_>>().join("-");
    let base = id.to_lowercase();
    if slug.is_empty() { base } else { format!("{base}-{slug}") }
}

/// A short "Git state" block for the lead's prompt: after a `git fetch`, the current branch,
/// distance to origin's default branch, uncommitted files and whether the task's branch exists.
fn git_state(dir: &Path, id: &str, title: &str, base: Option<&str>, fetch_note: Option<&str>) -> String {
    let head = format!("Git state of {}:", dir.display());
    if let Some(n) = broken_git_dir(dir) {
        return format!("{head} BROKEN checkout, skipped: {n}");
    }
    if git(dir, &["rev-parse", "--git-dir"]).is_err() {
        return format!("{head} not a git repository.");
    }
    let mut l = vec![head];
    if let Some(n) = fetch_note {
        l.push(format!("- {n}"));
    }
    let cur = git(dir, &["branch", "--show-current"]).unwrap_or_default();
    l.push(format!("- current branch: {}", if cur.is_empty() { "(detached HEAD)" } else { &cur }));
    let base = base.filter(|b| !b.is_empty());
    match base_ref(dir, base) {
        Some(def) => {
            let ab = git(dir, &["rev-list", "--left-right", "--count", &format!("HEAD...{def}")]).unwrap_or_default();
            let mut it = ab.split_whitespace();
            let (a, b) = (it.next().unwrap_or("?"), it.next().unwrap_or("?"));
            let kind = if base.is_some() { "base branch (card `base:`)" } else { "base branch (the repo's default)" };
            l.push(format!("- {kind}: {def}; HEAD is {a} ahead, {b} behind it"));
        }
        None => match base {
            Some(b) => l.push(format!("- base branch: the card says `base: {b}` but origin/{b} does not exist: go to Needs input and ask which branch")),
            None => l.push("- base branch: no origin/HEAD, origin/main or origin/master found (no remote?)".into()),
        },
    }
    let st = git(dir, &["status", "--porcelain"]).unwrap_or_default();
    let files: Vec<&str> = st.lines().collect();
    if files.is_empty() {
        l.push("- uncommitted changes: none".into());
    } else {
        let shown: Vec<_> = files.iter().take(15).map(|f| f.trim()).collect();
        l.push(format!("- uncommitted changes: {} file(s): {}{}", files.len(), shown.join(", "), if files.len() > 15 { ", …" } else { "" }));
    }
    let want = task_branch(id, title);
    let prefix = id.to_lowercase();
    let local = git(dir, &["branch", "--list", &format!("{prefix}-*"), "--format=%(refname:short)"]).unwrap_or_default();
    let remote = git(dir, &["branch", "-r", "--list", &format!("origin/{prefix}-*"), "--format=%(refname:short)"]).unwrap_or_default();
    let join = |s: &str| if s.is_empty() { "no".to_string() } else { format!("yes ({})", s.lines().collect::<Vec<_>>().join(", ")) };
    l.push(format!("- task branch (suggested name {want}): local {}; remote {}", join(&local), join(&remote)));
    l.join("\n")
}

/// Git repos one or two levels below `p` (a repo is not searched further), as paths relative to `p`.
pub fn detect_repos(p: &Path) -> Vec<String> {
    fn subdirs(d: &Path) -> Vec<(String, PathBuf)> {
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
fn check_repo(r: &str, src: &Path) -> Result<()> {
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
fn broken_git_dir(src: &Path) -> Option<String> {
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
fn git_dir_key(src: &Path) -> PathBuf {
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
fn git_dir_usable(src: &Path) -> bool {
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
fn dedupe_repos(items: Vec<(String, PathBuf)>, auto: bool) -> Result<Vec<(String, PathBuf)>> {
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
fn plan_workspace(t: &Tracker, id: &str) -> Result<Workspace> {
    let ws = t.project.card.front.get("workspace").unwrap_or_else(|| "in_place".into());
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
        return Ok(Workspace { cwd: p.clone(), work: p, repos: vec![], files: vec![], copy: false, lazy: false, selected: None, none: false });
    }
    if ws != "copy" {
        bail!("workspace: {ws} is not supported (use in_place or copy)");
    }
    let method = t.project.card.front.get("copy_method").unwrap_or_else(|| "worktree".into());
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
    let pairs = kept
        .into_iter()
        .map(|(r, src)| (src, if r == "." { root.clone() } else { root.join(&r) }))
        .collect();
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
    ensure_copy(&ws, &id, base.as_deref())?;
    Ok(ws.work)
}

/// The folder where `branch` is checked out in a worktree of `src`'s repository, if any.
fn branch_worktree(src: &Path, branch: &str) -> Option<PathBuf> {
    let out = git(src, &["worktree", "list", "--porcelain"]).ok()?;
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
fn ensure_copy(w: &Workspace, id: &str, base: Option<&str>) -> Result<()> {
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
        let have_branch = git(src, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok();
        let _ = fetch_repo(src, FETCH_FRESH, FETCH_TIMEOUT);
        let res = if have_branch {
            git(src, &["worktree", "add", &d, &branch])
        } else if let Some(def) = base_ref(src, base) {
            git(src, &["worktree", "add", "-b", &branch, &d, &def])
        } else if let Some(b) = base.filter(|b| !b.is_empty()) {
            bail!("the card says `base: {b}` but origin/{b} does not exist in {}", src.display())
        } else {
            git(src, &["worktree", "add", "-b", &branch, &d])
        };
        res.with_context(|| {
            let busy = branch_worktree(src, &branch).filter(|p| p != dest);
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
fn copies_in(dir: &Path, depth: usize, found: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) {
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

/// The checkout the worktree `copy` was made from (to run `git worktree remove` in): the parent of
/// the common git dir, or the common git dir itself for a bare repo. `copy` itself if unknown.
fn copy_source(copy: &Path) -> PathBuf {
    let key = git_dir_key(copy);
    if key.file_name().is_some_and(|n| n == ".git") {
        if let Some(p) = key.parent() {
            return p.to_path_buf();
        }
    }
    if key.is_dir() { key } else { copy.to_path_buf() }
}

/// Removes the task's copy after the task is closed: `git worktree remove` per repo, then the
/// task folder if it is empty. The branch `tf/T-N` is always kept (it holds the work, and the PR
/// needs it). A copy with uncommitted changes is kept unless `force`. Returns what was done.
pub fn cleanup_copy(t: &Tracker, id: &str, force: bool) -> Result<Vec<String>> {
    let id = normalize_id(id);
    let mut out = vec![];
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
                let m = match git(src, &args) {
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

fn cleanup_and_note(t: &mut Tracker, id: &str) {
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

/// The lead could not start because of the workspace: say why in History and, for a task a lead
/// was about to work on, move it to Impediment so the dispatcher stops retrying and the human sees it.
fn not_started(t: &mut Tracker, id: &str, opts: &RunOpts, e: anyhow::Error) -> anyhow::Error {
    if !opts.dry_run && !opts.deliver {
        crate::phase::write(t, id, crate::phase::FAILED, &format!("{e:#}"), std::process::id(), 0);
        if let Ok(c) = t.get_mut(id) {
            let from = model::label(&c.status());
            c.front.set_raw("status", "impediment");
            c.front.set_raw("prep", "");
            c.append("History", &format!("- {} tf: {from} → Impediment: lead did not start: {e:#}", now_short()));
            let _ = t.save(id);
        }
    }
    e.context(format!("{id}: lead did not start"))
}

pub fn run(mut t: Tracker, id: &str, opts: RunOpts) -> Result<()> {
    let id = normalize_id(id);
    let _total = tf_core::trace::span(if opts.deliver { "delivery.after_accept" } else { "run.total" }).task(&id);
    let card = t.get(&id)?.clone();
    if card.parent().is_some() {
        bail!("{id} is a subtask; run its task's lead instead");
    }
    let status = card.status();
    if let Some(pid) = running_lead(&t, &id) {
        bail!("{id}: a lead is already running (pid {pid})");
    }
    let ob = t.open_blockers(&card);
    if opts.deliver {
        if status != "done" {
            bail!("{id}: delivery runs only after accept (now {})", model::label(&status));
        }
        if after_accept_steps(&t, &id).is_empty() {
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
        s => bail!(
            "{id} is {}: nothing for a lead to do (use --force to run anyway)",
            model::label(s)
        ),
    }
    }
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
    if ws.none {
        if !opts.dry_run && ws.copy {
            fs::create_dir_all(&work)?;
        }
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
    let project_md = t.project.dir.join("PROJECT.md");

    // the delivery phase is a short job of its own and doesn't need the lead's conversation
    let session = (!opts.deliver).then(|| lead_session(&card, opts.fresh));
    // several accounts: the strategy picks one for this run (a continued session stays on its own
    // account unless that is limited and the session file is visible elsewhere); 0/1: as before
    let (accs, strat) = crate::accounts::load();
    let mut account: Option<crate::accounts::Account> = None;
    if accs.len() > 1 {
        use crate::accounts::{pick, pick_resume, Pick};
        let need = crate::browser::needs_chrome(&card, &t.project.card);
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
                let why = crate::accounts::wait_reason(need).unwrap_or_else(|| "usage limit on its account, session not visible on another one".into());
                bail!("{id}: {why}; not started (--force to try anyway)");
            }
        }
    }
    let limit_name = account.as_ref().map(|a| a.name.clone()).unwrap_or_else(crate::limit::default_account);
    let mut user_prompt = match &session {
        Some(LeadSession::Continue(_)) => {
            let since = since_last_run(&card);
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
    };
    if opts.deliver {
        user_prompt.push_str(&format!(
            "\n\nPHASE: DELIVERY. The human accepted this task, so it is Done. Your only job now is to run \
             these delivery.after_accept steps from PROJECT.md, in order: {steps}. They are commands or skills \
             from this project's environment. Record each result with `tf note {id} …`. When all steps \
             succeed, run `tf set {id} delivered=yes`. If a step fails, stop, run `tf set {id} delivered=failed`, \
             and write the exact error and the likely fix with `tf note`. Don't change the code or the status.",
            steps = after_accept_steps(&t, &id).join(", ")
        ));
    }
    // the Git state block: fetches, so it runs after the task has left ToDo (see below)
    let git_block = |t: &mut Tracker, report: bool| -> String {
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
        let dirs: Vec<PathBuf> = if ws.repos.is_empty() { vec![work.clone()] } else { ws.repos.iter().map(|(src, _)| src.clone()).collect() };
        let mut last = 0;
        let notes = fetch_all(&dirs, &mut |done, total| {
            if report && total > 0 && done != last {
                last = done;
                if let Ok(c) = t.get_mut(&id) {
                    c.front.set_raw("prep", &format!("preparing (git fetch {done}/{total})"));
                    let _ = t.save(&id);
                }
                eprintln!("tf: {id}: preparing (git fetch {done}/{total})");
                crate::phase::write(t, &id, crate::phase::PREPARING, &format!("git fetch {done}/{total}"), std::process::id(), 0);
            }
        });
        let base = card.front.get("base");
        let blocks: Vec<String> = dirs.iter().zip(&notes).map(|(d, n)| git_state(d, &id, &title, base.as_deref(), n.as_deref())).collect();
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
    };
    // effort: low … max; empty or "default" leaves claude's own default
    let effort = |v: Option<String>| v.filter(|e| !e.is_empty() && e != "default");
    let lead_effort = pick.effort.clone();
    let worker_effort = effort(t.project.card.front.get("worker_effort"));
    // built-in tools / skills turned off per role (config.yml default, PROJECT.md override)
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
            if a.chrome { "available" } else { "not available" }
        ));
    }
    let agent_prompt = |name: &str, builtin: &str, off: &crate::tools::RoleOff| {
        let mut p = prompt(name, builtin);
        if let Some(line) = crate::tools::turned_off_line(off, "worker", false) {
            p.push_str("\n\n");
            p.push_str(&line);
        }
        p
    };
    let mut agents = json!({
        "tf-worker": {
            "description": "Does one taskflow subtask and writes its Result to the card. Give it the subtask id, the work path, and the needed context.",
            "prompt": agent_prompt("WORKER.md", WORKER, &worker_off),
        },
        "tf-reviewer": {
            "description": "Independently checks one taskflow subtask's result against its Acceptance; does not fix anything.",
            "prompt": agent_prompt("REVIEWER.md", REVIEWER, &reviewer_off),
        }
    });
    if !worker_off.tools.is_empty() {
        agents["tf-worker"]["disallowedTools"] = json!(worker_off.tools);
    }
    if !reviewer_off.tools.is_empty() {
        agents["tf-reviewer"]["disallowedTools"] = json!(reviewer_off.tools);
    }
    // Without a model in the agent definition a subagent inherits the lead's model, so an Agent call
    // that omits `model` would ignore the project's worker_model.
    if let Some(m) = effort(t.project.card.front.get("worker_model")) {
        agents["tf-worker"]["model"] = json!(m);
        agents["tf-reviewer"]["model"] = json!(m);
    }
    // reviewer_model / reviewer_effort override worker_* for the reviewer; unset or "worker" = follow worker
    if let Some(m) = effort(t.project.card.front.get("reviewer_model")).filter(|m| m != "worker") {
        agents["tf-reviewer"]["model"] = json!(m);
    }
    if let Some(e) = &worker_effort {
        agents["tf-worker"]["effort"] = json!(e);
        agents["tf-reviewer"]["effort"] = json!(e);
    }
    if let Some(e) = effort(t.project.card.front.get("reviewer_effort")).filter(|e| e != "worker") {
        agents["tf-reviewer"]["effort"] = json!(e);
    }
    let mut args: Vec<String> = vec![
        "-p".into(),
        user_prompt,
        "--model".into(),
        model_name.clone(),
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
    if opts.dry_run {
        if !opts.deliver {
            args[1].push_str(&git_block(&mut t, false));
        }
        println!("cwd: {}", ws.cwd.display());
        if let Some(a) = &account {
            println!("account: {} (CLAUDE_CONFIG_DIR {})", a.name, a.env_dir().unwrap_or_else(|| "unset".into()));
        }
        println!("claude {}", args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" "));
        return Ok(());
    }

    if !opts.deliver && !opts.force && !matches!(Tracker::load(t.project.clone())?.status_of(&id).as_deref(), Some("todo" | "in_progress")) {
        crate::phase::write(&t, &id, crate::phase::FINISHED, "task no longer In Progress, lead not started", me, 0);
        println!("\n{id}: no longer In Progress, lead not started");
        return Ok(());
    }
    let queue_note = queued_before
        .as_ref()
        .filter(|q| crate::phase::now().saturating_sub(q.since) >= crate::phase::LONG_SECS)
        .map(|q| format!("- {} tf: started after {} in queue: {}", now_short(), crate::phase::dur(crate::phase::now().saturating_sub(q.since)), q.detail));
    let how = match &session {
        Some(LeadSession::Continue(_)) => ", continues its session",
        Some(LeadSession::New(_)) if card.front.get("lead_session").is_some_and(|s| !s.is_empty()) => ", new session",
        _ => "",
    };
    if let Some(LeadSession::New(sid)) = &session {
        t.get_mut(&id)?.front.set_raw("lead_session", sid);
    }
    if !opts.deliver {
        // what this run uses: the card header shows it, and `tf set risk` compares against it
        let c = t.get_mut(&id)?;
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
        let c = t.get_mut(&id)?;
        c.append("History", &format!("- {} tf: delivery run #{n} started", now_short()));
        t.save(&id)?;
    } else if status == "todo" {
        let c = t.get_mut(&id)?;
        c.front.set_raw("status", "in_progress");
        c.append("History", &format!("- {} tf: ToDo → In Progress (lead run #{n}{how})", now_short()));
        t.save(&id)?;
    } else {
        let c = t.get_mut(&id)?;
        c.append("History", &format!("- {} tf: lead run #{n} started{how}", now_short()));
        t.save(&id)?;
    }
    if let Some(l) = &queue_note {
        if let Ok(c) = t.get_mut(&id) {
            c.append("History", l);
            let _ = t.save(&id);
        }
    }
    if !ws.repos.is_empty() {
        ph!(crate::phase::PREPARING, &format!("creating worktrees ({} repos)", ws.repos.len()));
        if let Err(e) = ensure_copy(&ws, &id, card.front.get("base").as_deref()) {
            return Err(not_started(&mut t, &id, &opts, e));
        }
    }
    if !opts.deliver {
        let block = git_block(&mut t, true);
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
    let dir = runs_dir(&t, &id);
    fs::create_dir_all(&dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let log_path = dir.join(format!("{stamp}-run{n}.jsonl"));
    let err_path = dir.join(format!("{stamp}-run{n}.stderr"));
    let mut log = fs::File::create(&log_path)?;

    let path_env = path_with_tf();
    let mut cmd = Command::new("claude");
    cmd.args(&args)
        .current_dir(&ws.cwd)
        .env("TF_PROJECT", &t.project.name)
        .env("TF_AS", "lead")
        .env("TF_TASK", &id)
        .env("TASKFLOW_HOME", store::home())
        .env("PATH", path_env)
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(fs::File::create(&err_path)?));
    if std::env::var("MCP_TOOL_TIMEOUT").is_err() {
        cmd.env("MCP_TOOL_TIMEOUT", "300000");
    }
    scrub_claude_env(&mut cmd);
    if let Some(a) = &account {
        crate::accounts::apply_env(&mut cmd, a);
    }
    if let Some(LeadSession::New(sid) | LeadSession::Continue(sid)) = &session {
        cmd.env("CLAUDE_SESSION_ID", sid);
    }
    if !opts.quiet {
        println!("{id} · lead run #{n} · {model_name} · {}", work.display());
        println!("log: {}", log_path.display());
    }
    let mut child = cmd.spawn().context("failed to start `claude` (is it on PATH?)")?;
    let _ = fs::write(pid_path(&t, &id), format!("{}\n", child.id()));
    let out = child.stdout.take().unwrap();
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Live::new(crate::phase::STARTING, "waiting for claude to start")));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::phase::write(&t, &id, crate::phase::STARTING, "waiting for claude to start", me, 0);
    let flusher = {
        let (shared, stop, sp) = (shared.clone(), stop.clone(), crate::phase::state_path(&t, &id));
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
        safe.event(&v);
        steps.event(&v);
        {
            let mut l = shared.lock().unwrap();
            let (detail, since) = steps.current();
            l.touch(if started { crate::phase::RUNNING } else { crate::phase::STARTING }, if started { detail } else { "waiting for claude to start".into() }, since);
        }
        if !paused && pause_path(&t, &id).exists() {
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
    crate::stats::record_run(&t, &id, &log_path, opts.deliver);
    let _ = fs::remove_file(pid_path(&t, &id));
    let pause_pending = pause_path(&t, &id).exists();
    let _ = fs::remove_file(pause_path(&t, &id));
    if paused || st.success() {
        crate::phase::write(&t, &id, crate::phase::FINISHED, if paused { "paused at a safe point" } else { "lead run ended" }, me, 0);
    } else {
        crate::phase::write(&t, &id, crate::phase::FAILED, &format!("claude exited with {st}"), me, 0);
    }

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
            c.front.set_raw("status", "backlog");
            c.append(
                "History",
                &format!("- {} tf: lead run #{n} paused at a safe point ({st}); status Backlog, resume: ToDo", now_short()),
            );
            println!("\n{id}: paused, Backlog");
        } else {
            c.append(
                "History",
                &format!("- {} tf: lead run #{n} stopped; pause was not needed, the lead had already handed off (status {})", now_short(), model::label(&now)),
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
            &format!("- {} tf: lead run #{n} could not continue its session ({}); starting a new one", now_short(), one_line(err.trim(), 160)),
        );
        t.save(&id)?;
        return run(t, &id, RunOpts { fresh: true, ..opts });
    }

    // Record the run in History and report how it ended.
    let mut t = Tracker::load(t.project.clone())?;
    let after = t.get(&id)?.status();
    let stats = fmt.stats.clone().unwrap_or_else(|| format!("claude exited with {st}"));
    let kind = if opts.deliver { "delivery" } else { "lead" };
    let c = t.get_mut(&id)?;
    if opts.deliver && c.front.get("delivered").is_none() {
        c.front.set_raw("delivered", "failed");
        c.append("History", &format!("- {} tf: delivery ended without a result, marked delivered: failed", now_short()));
    }
    for l in fmt.history_lines() {
        c.append("History", &l);
    }
    c.append(
        "History",
        &format!("- {} tf: {kind} run #{n} ended ({stats}), status {}", now_short(), model::label(&after)),
    );
    if let Some(l) = fmt.summary_line() {
        c.append("History", &l);
    }
    t.save(&id)?;
    if opts.deliver {
        cleanup_closed(&mut t, &id);
    }
    println!("\n{id}: {} · {stats}", model::label(&after));
    // the lead rated the risk and the matrix picks another model / effort: continue the same session with it
    if !opts.deliver && after == "in_progress" && t.get(&id)?.front.get("model_switch").as_deref() == Some("yes") {
        println!("{id}: continuing with the model chosen for the risk");
        return run(t, &id, RunOpts { fresh: false, ..opts });
    }
    if !opts.deliver && after == "in_progress" {
        println!("note: the lead stopped without a hand-off (needs_input / impediment / review). Run `tf run {id}` again to continue.");
    }
    Ok(())
}

pub fn log(t: &Tracker, id: &str, run: Option<usize>, raw: bool) -> Result<()> {
    let id = normalize_id(id);
    let runs = list_runs(t, &id);
    if runs.is_empty() {
        bail!("{id}: no lead runs yet");
    }
    let path = match run {
        Some(n) if n >= 1 && n <= runs.len() => runs[n - 1].clone(),
        Some(n) => bail!("{id}: no run #{n} (there are {})", runs.len()),
        None => runs.last().unwrap().clone(),
    };
    if raw {
        println!("{}", path.display());
        return Ok(());
    }
    if run.is_none() && runs.len() > 1 {
        println!("{} runs; showing the last (tf log {id} --run N)", runs.len());
    }
    println!("{}", path.display());
    let mut fmt = Formatter { base_cost: crate::usage::cost_before(&path), ..Default::default() };
    for line in BufReader::new(fs::File::open(&path)?).lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line?) else { continue };
        let ts = v.get("_ts").and_then(Value::as_str).unwrap_or("").to_string();
        for (a, l) in fmt.event(&v) {
            println!("{ts} {a:<14} {l}");
        }
    }
    Ok(())
}

/// The task's last run log and how many runs there are.
pub fn last_run(t: &Tracker, id: &str) -> Option<(PathBuf, usize)> {
    let runs = list_runs(t, id);
    runs.last().cloned().map(|p| (p, runs.len()))
}

/// A run log as `(time, actor, text)` entries (for the TUI).
pub fn run_entries(path: &Path) -> Vec<(String, String, String)> {
    let mut fmt = Formatter { base_cost: crate::usage::cost_before(path), ..Default::default() };
    let mut out = vec![];
    if let Ok(f) = fs::File::open(path) {
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let ts = v.get("_ts").and_then(Value::as_str).unwrap_or("").to_string();
            for (a, l) in fmt.event(&v) {
                out.push((ts.clone(), a, l));
            }
        }
    }
    out
}

/// Starts `tf run <id> -q` in the background, in its own process group, so it outlives the TUI.
pub fn spawn_detached(t: &Tracker, id: &str) -> Result<u32> {
    use std::os::unix::process::CommandExt;
    // TF_EXE: tests run inside the test binary, which is not `tf`
    let exe = match std::env::var_os("TF_EXE") {
        Some(e) => PathBuf::from(e),
        None => std::env::current_exe()?,
    };
    fs::create_dir_all(runs_dir(t, id))?;
    let err = fs::File::create(runs_dir(t, id).join("spawn.err"))?;
    let child = Command::new(exe)
        .args(["-p", &t.project.name, "run", id, "-q"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .process_group(0)
        .spawn()
        .context("failed to start tf run")?;
    Ok(child.id())
}

/// Turns stream-json events into one-line, human-readable entries with the actor (lead or which subagent).
#[derive(Default)]
struct Formatter {
    agents: HashMap<String, String>,
    stats: Option<String>,
    inits: usize,
    turns: i64,
    cost: f64,
    ms: f64,
    /// What the session had cost before this run (a continued session reports its whole total).
    base_cost: f64,
    /// Project's worker_effort / worker_model when the run started ("default" when unset).
    effort: String,
    default_model: String,
    /// Subagent calls of this run, in start order.
    subs: Vec<SubCall>,
}

/// One subagent call (Agent tool_use of the lead) and how it went.
struct SubCall {
    tool_id: String,
    kind: String,
    model: String,
    sub_id: Option<String>,
    started: String,
    ended: Option<String>,
    t0: std::time::Instant,
    secs: f64,
    turns: usize,
    failed: bool,
}

impl SubCall {
    fn label(&self, effort: &str) -> String {
        if self.kind == "continued" {
            return format!("agent {} continued", self.model);
        }
        format!("{}({}, {effort})", self.kind, self.model)
    }
}

/// Subagent lines in History per run; the rest is folded into "and N more".
const MAX_SUB_LINES: usize = 12;

fn one_line(s: &str, max: usize) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s
    }
}

/// First `T-<n>.<m>…` in the text (a subtask id).
fn find_sub_id(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == b'T' && b[i + 1] == b'-' && b[i + 2].is_ascii_digit() {
            let mut j = i + 2;
            while j < b.len() && (b[j].is_ascii_digit() || (b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit())) {
                j += 1;
            }
            let id = &s[i..j];
            if id.contains('.') {
                return Some(id.to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

fn tool_summary(name: &str, input: &Value) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
    let s = match name {
        "Bash" => get("command"),
        "Read" | "Write" | "Edit" | "NotebookEdit" => get("file_path"),
        "Grep" | "Glob" => get("pattern"),
        "WebFetch" => get("url"),
        "WebSearch" | "ToolSearch" => get("query"),
        _ => None,
    }
    .or_else(|| get("description"))
    .unwrap_or_else(|| input.to_string());
    one_line(&s, 400)
}

impl Formatter {
    /// Start/end lines for the subagents of this run, in time order, capped.
    fn history_lines(&self) -> Vec<String> {
        let mut ev: Vec<(&str, usize, String)> = vec![]; // (time, order, text)
        for (i, s) in self.subs.iter().enumerate() {
            let l = s.label(&self.effort);
            let on = s.sub_id.as_ref().map(|x| format!(" {x}")).unwrap_or_default();
            let started_on = if on.is_empty() { String::new() } else { format!(" on{on}") };
            ev.push((&s.started, i * 2, format!("{l} started{started_on}")));
            if let Some(e) = &s.ended {
                let how = if s.failed { "failed" } else { "finished" };
                ev.push((e, i * 2 + 1, format!("{l}{on} {how} ({} turns, {:.1}m)", s.turns, s.secs / 60.0)));
            }
        }
        ev.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let total = ev.len();
        let mut out: Vec<String> = ev.iter().take(MAX_SUB_LINES).map(|(t, _, x)| format!("- {t} tf: {x}")).collect();
        if total > MAX_SUB_LINES {
            let last = out.pop().unwrap();
            out.push(format!("{last}; and {} more", total - MAX_SUB_LINES + 1));
        }
        out
    }

    /// "subagents: 3 (worker sonnet/high ×2, reviewer sonnet/high ×1)"; None without subagents.
    fn summary_line(&self) -> Option<String> {
        if self.subs.is_empty() {
            return None;
        }
        let mut groups: Vec<(String, usize)> = vec![];
        let cont = self.subs.iter().filter(|s| s.kind == "continued").count();
        for s in self.subs.iter().filter(|s| s.kind != "continued") {
            let k = format!("{} {}/{}", s.kind, s.model, self.effort);
            match groups.iter_mut().find(|g| g.0 == k) {
                Some(g) => g.1 += 1,
                None => groups.push((k, 1)),
            }
        }
        let g: Vec<String> = groups.iter().map(|(k, n)| format!("{k} ×{n}")).collect();
        let fresh = self.subs.len() - cont;
        let extra = if cont > 0 { format!(", {cont} continued with SendMessage") } else { String::new() };
        Some(format!(
            "- {} tf: subagents: {}{} ({}){extra}; cost is not split, they share the run's total",
            now_short(),
            fresh,
            if cont > 0 { " fresh" } else { "" },
            g.join(", ")
        ))
    }

    fn actor(&self, v: &Value) -> String {
        match v.get("parent_tool_use_id").and_then(Value::as_str) {
            Some(p) => self.agents.get(p).cloned().unwrap_or_else(|| "sub".into()),
            None => "lead".into(),
        }
    }

    /// One `(actor, text)` per readable entry.
    fn event(&mut self, v: &Value) -> Vec<(String, String)> {
        let mut out = vec![];
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "system" if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                let model = v.get("model").and_then(Value::as_str).unwrap_or("?");
                self.inits += 1;
                if self.inits > 1 {
                    // the lead's session continues, e.g. after background subagents finished
                    out.push(("tf".into(), "lead continues".into()));
                    return out;
                }
                out.push(("tf".into(), format!("session start · {model}")));
                if let Some(ms) = v.get("mcp_servers").and_then(Value::as_array) {
                    let bad: Vec<String> = ms
                        .iter()
                        .filter_map(|m| {
                            let st = m.get("status").and_then(Value::as_str).unwrap_or("");
                            let n = m.get("name").and_then(Value::as_str).unwrap_or("?");
                            (st != "connected" && st != "pending").then(|| format!("{n} ({st})"))
                        })
                        .collect();
                    if !bad.is_empty() {
                        out.push(("tf".into(), format!("⚠ MCP not connected: {}", bad.join(", "))));
                    }
                }
            }
            "assistant" => {
                if let Some(p) = v.get("parent_tool_use_id").and_then(Value::as_str) {
                    if let Some(sc) = self.subs.iter_mut().find(|s| s.tool_id == p) {
                        sc.turns += 1;
                    }
                }
                let actor = self.actor(v);
                let content = v.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for c in content {
                    match c.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let t = c.get("text").and_then(Value::as_str).unwrap_or("");
                            if !t.trim().is_empty() {
                                out.push((actor.clone(), one_line(t, 600)));
                            }
                        }
                        Some("tool_use") => {
                            let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
                            let input = c.get("input").cloned().unwrap_or(Value::Null);
                            if name == "Agent" || name == "Task" {
                                let ty = input.get("subagent_type").and_then(Value::as_str).unwrap_or("agent");
                                let m = input.get("model").and_then(Value::as_str).unwrap_or("");
                                let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
                                let desc = input.get("description").and_then(Value::as_str).unwrap_or("");
                                let short = ty.trim_start_matches("tf-");
                                let who = match find_sub_id(prompt).or_else(|| find_sub_id(desc)) {
                                    Some(sid) if m.is_empty() => format!("{short} {sid}"),
                                    Some(sid) => format!("{short}({m}) {sid}"),
                                    None if m.is_empty() => short.to_string(),
                                    None => format!("{short}({m})"),
                                };
                                if let Some(id) = c.get("id").and_then(Value::as_str) {
                                    self.agents.insert(id.to_string(), who.clone());
                                    if v.get("parent_tool_use_id").map_or(true, Value::is_null) {
                                        self.subs.push(SubCall {
                                            tool_id: id.to_string(),
                                            kind: short.to_string(),
                                            model: if m.is_empty() { self.default_model.clone() } else { m.to_string() },
                                            sub_id: find_sub_id(prompt).or_else(|| find_sub_id(desc)),
                                            started: now_short(),
                                            ended: None,
                                            t0: std::time::Instant::now(),
                                            secs: 0.0,
                                            turns: 0,
                                            failed: false,
                                        });
                                    }
                                }
                                out.push((actor.clone(), format!("→ {who}: {}", one_line(desc, 300))));
                            } else if name == "SendMessage" && v.get("parent_tool_use_id").map_or(true, Value::is_null) {
                                // continues an earlier subagent: counted apart from fresh spawns
                                if let Some(id) = c.get("id").and_then(Value::as_str) {
                                    let to = input.get("to").and_then(Value::as_str).unwrap_or("?");
                                    let msg = input.get("message").and_then(Value::as_str).unwrap_or("");
                                    self.subs.push(SubCall {
                                        tool_id: id.to_string(),
                                        kind: "continued".into(),
                                        model: to.to_string(),
                                        sub_id: find_sub_id(msg),
                                        started: now_short(),
                                        ended: None,
                                        t0: std::time::Instant::now(),
                                        secs: 0.0,
                                        turns: 0,
                                        failed: false,
                                    });
                                }
                                out.push((actor.clone(), format!("→ continue {}", one_line(&input.to_string(), 300))));
                            } else {
                                out.push((actor.clone(), format!("{name:<6} {}", tool_summary(name, &input))));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                let actor = self.actor(v);
                let content = v.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for c in content {
                    if c.get("type").and_then(Value::as_str) == Some("tool_result")
                        && c.get("is_error").and_then(Value::as_bool) == Some(true)
                    {
                        let txt = match c.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Array(a)) => a
                                .iter()
                                .filter_map(|x| x.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join(" "),
                            _ => String::new(),
                        };
                        out.push((actor.clone(), format!("✗ {}", one_line(&txt, 400))));
                    }
                    if let Some(tid) = c.get("tool_use_id").and_then(Value::as_str) {
                        if v.get("parent_tool_use_id").map_or(true, Value::is_null) {
                            if let Some(sc) = self.subs.iter_mut().find(|s| s.tool_id == tid && s.ended.is_none()) {
                                sc.ended = Some(now_short());
                                sc.secs = sc.t0.elapsed().as_secs_f64();
                                sc.failed = c.get("is_error").and_then(Value::as_bool) == Some(true);
                            }
                        }
                        if let Some(who) = self.agents.get(tid) {
                            if v.get("parent_tool_use_id").map_or(true, Value::is_null) {
                                out.push((who.clone(), "← finished".into()));
                            }
                        }
                    }
                }
            }
            "result" => {
                // A run can contain several results (the session continues after background
                // subagents); sum turns/duration, the cost is already cumulative.
                self.ms += v.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0);
                self.turns += v.get("num_turns").and_then(Value::as_i64).unwrap_or(0);
                self.cost = self.cost.max(v.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0));
                let sub = v.get("subtype").and_then(Value::as_str).unwrap_or("");
                let s = format!(
                    "{:.1}m, {} turns, ${:.2}{}",
                    self.ms / 60000.0,
                    self.turns,
                    (self.cost - self.base_cost).max(0.0),
                    if sub == "success" { String::new() } else { format!(", {sub}") }
                );
                out.push(("tf".into(), format!("turn finished: {s}")));
                self.stats = Some(s);
            }
            _ => {}
        }
        out
    }
}

pub(crate) fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-copy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn card_repos_narrow_the_projects_repos() {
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
    fn short_repo_names_resolve_by_last_path_component() {
        let all: Vec<String> = ["repo/billing-api", "repo/billing-web", "tools/x", "other/x"].iter().map(|s| s.to_string()).collect();
        // exact and short names; stored canonical, deduplicated, `*` kept
        assert_eq!(canon_repos(&all, &["billing-api".into(), "repo/billing-api".into(), "tools/x".into()]).unwrap(), vec!["repo/billing-api", "tools/x"]);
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
    fn finds_repos_one_and_two_levels_down() {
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
    fn bounded_command_is_killed_on_timeout_and_has_no_stdin() {
        let mut c = Command::new("sleep");
        c.arg("5");
        let e = run_bounded(c, std::time::Duration::from_millis(200)).unwrap_err().to_string();
        assert!(e.contains("timed out"), "{e}");
        let c = Command::new("cat"); // would block forever on an open stdin
        let (ok, out, _) = run_bounded(c, std::time::Duration::from_secs(5)).unwrap();
        assert!(ok && out.is_empty());
    }

    #[test]
    fn says_what_to_do_when_nothing_found_or_broken() {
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

    fn sh(dir: &Path, args: &[&str]) {
        let o = Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t", "-c", "user.name=t"]).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    fn repo(d: &Path) {
        fs::create_dir_all(d).unwrap();
        sh(d, &["init", "-q", "-b", "main"]);
        sh(d, &["commit", "-q", "--allow-empty", "-m", "i"]);
    }

    /// A project of `n` real repos plus one broken worktree (`zbroken`), a card T-1 with `repos:`.
    fn many(name: &str, n: usize, card_repos: &str) -> (Tracker, PathBuf) {
        let d = tmp(name);
        let proj = d.join("proj");
        for i in 0..n {
            repo(&proj.join(format!("r{i}")));
        }
        fs::create_dir_all(proj.join("zbroken")).unwrap();
        fs::write(proj.join("zbroken/.git"), "gitdir: /nonexistent/x/.git/worktrees/zbroken\n").unwrap();
        let tdir = d.join("tracker");
        fs::create_dir_all(tdir.join("tasks")).unwrap();
        let md = format!("---\nname: p\nworkspace: copy\n---\n");
        let card = tf_core::Card::parse(tdir.join("PROJECT.md"), &md).unwrap();
        let project = Project { name: "p".into(), dir: tdir.clone(), path: Some(proj), card };
        fs::write(tdir.join("tasks/T-1.md"), format!("---\nid: T-1\ntitle: x\nstatus: in_progress\n{card_repos}---\n\n## History\n")).unwrap();
        (Tracker::load(project).unwrap(), d)
    }

    #[test]
    fn plan_narrows_before_validating_and_ignores_broken_unused_repos() {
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
    fn repos_none_needs_no_code_and_gives_way_to_names() {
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
    fn lazy_plan_makes_no_git_calls() {
        let (t, d) = many("plan-lazy", 6, "");
        // plan_workspace only reads files here (the broken `zbroken` repo would fail any validation)
        let ws = plan_workspace(&t, "T-1").unwrap();
        assert!(ws.lazy && ws.repos.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn cleanup_works_from_the_task_folder_and_keeps_dirty_copies() {
        let (t, d) = many("cleanup-folder", 3, "repos: [r0, r1]\n");
        let ws = plan_workspace(&t, "T-1").unwrap();
        ensure_copy(&ws, "T-1", None).unwrap();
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
    fn repos_sharing_one_git_dir_are_used_once() {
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
    fn git_state_and_copy_from_fresh_origin() {
        let d = tmp("gitstate");
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        repo(&origin);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        // origin moves on after the clone; the clone sits on another branch with a dirty file
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "new"]);
        sh(&clone, &["checkout", "-q", "-b", "t-9-other"]);
        fs::write(clone.join("mine.txt"), "x").unwrap();
        let notes = fetch_all(&[clone.clone()], &mut |_, _| {});
        let st = git_state(&clone, "T-46", "Leads start: from the latest code!", None, notes[0].as_deref());
        assert!(st.contains("current branch: t-9-other"), "{st}");
        assert!(st.contains("origin/main; HEAD is 0 ahead, 1 behind"), "{st}");
        assert!(st.contains("mine.txt"), "{st}");
        assert!(st.contains("t-46-leads-start-from-the") && st.contains("local no; remote no"), "{st}");
        // the copy starts from the fetched origin/main, not from the clone's HEAD
        let dest = d.join("ws/T-46/clone");
        let w = Workspace { cwd: d.clone(), work: d.join("ws/T-46"), repos: vec![(clone.clone(), dest.clone())], files: vec![], copy: true, lazy: false, selected: None, none: false };
        ensure_copy(&w, "T-46", None).unwrap();
        let want = git(&origin, &["rev-parse", "main"]).unwrap();
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]).unwrap(), want);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn fetch_once_per_object_store_skip_fresh_and_survive_offline() {
        let d = tmp("fetchonce");
        let (origin, clone, wt) = (d.join("origin"), d.join("clone"), d.join("wt"));
        repo(&origin);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        sh(&clone, &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()]);
        // clone and its worktree share one object store: one fetch, both get the result
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "new"]);
        let mut calls = vec![];
        let notes = fetch_all(&[clone.clone(), wt.clone()], &mut |d, t| calls.push((d, t)));
        assert_eq!(notes, vec![None, None]);
        assert_eq!(calls.last(), Some(&(1, 1)), "{calls:?}");
        assert!(git(&clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap() == "1");
        // fresh FETCH_HEAD: no second fetch (a new origin commit stays unseen)
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "newer"]);
        assert_eq!(fetch_repo(&clone, FETCH_FRESH, FETCH_TIMEOUT), None);
        assert_eq!(git(&clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap(), "1");
        // stale threshold zero: fetches again
        assert_eq!(fetch_repo(&clone, std::time::Duration::ZERO, FETCH_TIMEOUT), None);
        assert_eq!(git(&clone, &["rev-list", "--count", "HEAD..origin/main"]).unwrap(), "2");
        // unreachable remote: a note, no panic, lock released
        fs::rename(&origin, d.join("gone")).unwrap();
        let note = fetch_repo(&clone, std::time::Duration::ZERO, FETCH_TIMEOUT).unwrap();
        assert!(note.contains("fetch failed"), "{note}");
        assert!(!git_dir_key(&clone).join("tf-fetch.lock").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn fetch_lock_cases_never_spin() {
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
        let note = fetch_repo(&bad, z, FETCH_TIMEOUT).unwrap();
        assert!(note.contains("missing") && t.elapsed().as_secs() < 2, "{note}");
        assert!(git_state(&bad, "T-1", "x", None, None).contains("BROKEN"));
        // stale lock: taken over, fetch runs, lock released
        fs::write(&lock, "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let note = fetch_repo(&clone, z, std::time::Duration::from_millis(10));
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
            let n = fetch_repo(&clone, z, std::time::Duration::from_secs(1));
            assert!(t.elapsed().as_secs() < 10);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            n
        });
        assert!(note.unwrap().contains("still running"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn base_branch_from_card_is_used() {
        let d = tmp("base");
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        repo(&origin);
        sh(&origin, &["checkout", "-q", "-b", "release/1.2"]);
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "rel"]);
        sh(&origin, &["checkout", "-q", "main"]);
        sh(&d, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        fetch_all(&[clone.clone()], &mut |_, _| {});
        let st = git_state(&clone, "T-5", "Hotfix", Some("release/1.2"), None);
        assert!(st.contains("base branch (card `base:`): origin/release/1.2; HEAD is 0 ahead, 1 behind"), "{st}");
        let st = git_state(&clone, "T-5", "Hotfix", Some("nope"), None);
        assert!(st.contains("origin/nope does not exist") && st.contains("Needs input"), "{st}");
        let dest = d.join("ws/T-5/clone");
        let w = Workspace { cwd: d.clone(), work: d.join("ws/T-5"), repos: vec![(clone.clone(), dest.clone())], files: vec![], copy: true, lazy: false, selected: None, none: false };
        ensure_copy(&w, "T-5", Some("release/1.2")).unwrap();
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]).unwrap(), git(&origin, &["rev-parse", "release/1.2"]).unwrap());
        let w2 = Workspace { repos: vec![(clone.clone(), d.join("ws/T-6/clone"))], work: d.join("ws/T-6"), ..w };
        assert!(ensure_copy(&w2, "T-6", Some("nope")).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rerun_reuses_copy_and_busy_branch_is_explained() {
        let d = tmp("rerun");
        repo(&d.join("src"));
        let (src, dest) = (d.join("src"), d.join("ws/T-2/repo/src"));
        let w = Workspace { cwd: d.clone(), work: d.join("ws/T-2"), repos: vec![(src.clone(), dest.clone())], files: vec![], copy: true, lazy: false, selected: None, none: false };
        ensure_copy(&w, "T-2", None).unwrap();
        fs::write(dest.join("work.txt"), "uncommitted").unwrap();
        ensure_copy(&w, "T-2", None).unwrap(); // existing copy: reused, untouched
        assert_eq!(fs::read_to_string(dest.join("work.txt")).unwrap(), "uncommitted");
        // a second folder for the same repo and branch: clear message, existing copy named
        let other = d.join("ws/T-2/repo/src-two");
        let w2 = Workspace { repos: vec![(src.clone(), other)], ..w };
        let e = format!("{:#}", ensure_copy(&w2, "T-2", None).unwrap_err());
        assert!(e.contains("is checked out in") && e.contains("tf cleanup T-2") && e.contains("worktree prune"), "{e}");
        let _ = fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod safe_point_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn use_(id: &str, parent: &str) -> Value {
        ev(&format!(r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Agent","input":{{}}}}]}}}}"#))
    }

    fn result(id: &str, parent: &str) -> Value {
        ev(&format!(r#"{{"type":"user","parent_tool_use_id":{parent},"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}"}}]}}}}"#))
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
mod subagent_history_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }
    fn call(id: &str, ty: &str, model: &str, sub: &str) -> Value {
        let m = if model.is_empty() { String::new() } else { format!(r#","model":"{model}""#) };
        ev(&format!(r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"subagent_type":"{ty}","description":"d","prompt":"do {sub}"{m}}}}}]}}}}"#))
    }
    fn turn(parent: &str) -> Value {
        ev(&format!(r#"{{"type":"assistant","parent_tool_use_id":"{parent}","message":{{"content":[{{"type":"text","text":"x"}}]}}}}"#))
    }
    fn done(id: &str, err: bool) -> Value {
        ev(&format!(r#"{{"type":"user","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":{err}}}]}}}}"#))
    }
    fn fmt() -> Formatter {
        Formatter { effort: "high".into(), default_model: "sonnet".into(), ..Formatter::default() }
    }

    #[test]
    fn two_workers_one_reviewer_with_override() {
        let mut f = fmt();
        for e in [
            call("a", "tf-worker", "", "T-1.1"),
            call("b", "tf-worker", "haiku", "T-1.2"),
            turn("a"),
            turn("a"),
            turn("b"),
            done("a", false),
            done("b", true),
            call("c", "tf-reviewer", "", "T-1.1"),
            turn("c"),
            done("c", false),
        ] {
            f.event(&e);
        }
        let l = f.history_lines();
        assert_eq!(l.len(), 6);
        assert!(l[0].ends_with("tf: worker(sonnet, high) started on T-1.1"), "{}", l[0]);
        assert!(l.iter().any(|x| x.contains("worker(haiku, high) started on T-1.2")));
        assert!(l.iter().any(|x| x.contains("worker(sonnet, high) T-1.1 finished (2 turns,")));
        assert!(l.iter().any(|x| x.contains("worker(haiku, high) T-1.2 failed (1 turns,")));
        assert!(l.iter().any(|x| x.contains("reviewer(sonnet, high) T-1.1 finished (1 turns,")));
        let s = f.summary_line().unwrap();
        assert!(s.contains("subagents: 3 (worker sonnet/high ×1, worker haiku/high ×1, reviewer sonnet/high ×1)"), "{s}");
    }

    #[test]
    fn no_subagents_adds_nothing_and_lines_are_capped() {
        let mut f = fmt();
        f.event(&ev(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"hi"}]}}"#));
        assert!(f.history_lines().is_empty() && f.summary_line().is_none());
        for i in 0..10 {
            f.event(&call(&format!("w{i}"), "tf-worker", "", "T-2.1"));
            f.event(&done(&format!("w{i}"), false));
        }
        let l = f.history_lines();
        assert_eq!(l.len(), MAX_SUB_LINES);
        assert!(l.last().unwrap().ends_with("and 9 more"), "{:?}", l.last());
    }
}

#[cfg(test)]
mod send_message_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn busy_until_continued_worker_replies() {
        let mut sp = SafePoints::default();
        sp.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m1","name":"SendMessage","input":{"to":"a1"}}]}}"#));
        sp.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"m1"}]}}"#));
        assert!(!sp.is_safe());
        sp.event(&ev(r#"{"type":"result"}"#));
        assert!(!sp.is_safe());
        sp.event(&ev(r#"{"type":"result"}"#));
        assert!(sp.is_safe());
    }

    #[test]
    fn continued_counted_apart() {
        let mut f = Formatter::default();
        f.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"subagent_type":"tf-worker","prompt":"T-1.1"}}]}}"#));
        f.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m1","name":"SendMessage","input":{"to":"ag1","message":"do T-1.2"}}]}}"#));
        let l = f.summary_line().unwrap();
        assert!(l.contains("1 fresh") && l.contains("1 continued"), "{l}");
        f.event(&ev(r#"{"type":"result","total_cost_usd":0.5}"#));
        f.event(&ev(r#"{"type":"result","total_cost_usd":0.8}"#));
        assert!((f.cost - 0.8).abs() < 1e-9);
    }
}

#[cfg(test)]
mod pause_prep_tests {
    use super::*;

    fn setup() -> (Tracker, String) {
        let dir = std::env::temp_dir().join(format!("tf-pauseprep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        let card = tf_core::Card::parse(dir.join("PROJECT.md"), "---\nname: p\n---\n").unwrap();
        let project = Project { name: "p".into(), dir: dir.clone(), path: None, card };
        fs::write(
            dir.join("tasks/T-1.md"),
            "---\nid: T-1\ntitle: x\nstatus: in_progress\nprep: preparing\n---\n\n## History\n",
        )
        .unwrap();
        (Tracker::load(project).unwrap(), "T-1".into())
    }

    #[test]
    fn pause_during_preparation_goes_to_backlog() {
        let (mut t, id) = setup();
        assert!(!paused_during_prep(&mut t, &id).unwrap(), "no request, no pause");
        request_pause(&t, &id).unwrap();
        assert!(paused_during_prep(&mut t, &id).unwrap());
        let t2 = Tracker::load(t.project.clone()).unwrap();
        let c = t2.get(&id).unwrap();
        assert_eq!(c.status(), "backlog");
        assert!(c.front.get("prep").unwrap_or_default().is_empty());
        assert!(!pause_requested(&t2, &id), "request consumed");
    }
}

#[cfg(test)]
mod steps_tests {
    use super::*;

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn current_step_is_the_oldest_call_in_flight_and_clears_on_result() {
        let mut s = Steps::default();
        assert_eq!(s.current().0, "thinking");
        s.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Agent","input":{"subagent_type":"tf-worker"}}]}}"#));
        s.event(&ev(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"Bash","input":{"command":"ls -la"}}]}}"#));
        assert_eq!(s.current().0, "waiting for subagent tf-worker");
        // events of subagents are ignored
        s.event(&ev(r#"{"type":"assistant","parent_tool_use_id":"a","message":{"content":[{"type":"tool_use","id":"c","name":"Read","input":{"file_path":"/x"}}]}}"#));
        assert_eq!(s.inflight.len(), 2);
        s.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}"#));
        assert_eq!(s.current().0, "Bash ls -la");
        s.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b"}]}}"#));
        assert_eq!(s.current().0, "thinking");
    }
}
