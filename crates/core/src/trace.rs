//! Built-in timing trace: spans appended as JSON lines to `<home>/trace/<date>.jsonl`.
//!
//! A line holds the time, process, operation, task id, duration, result, and for external commands
//! only the program + subcommand and the repo folder name. Never arguments, prompts, card text or
//! secrets. Off with `TF_TRACE=off`. Capped: files older than 7 days go, and the folder stays under 20 MB.
#![allow(clippy::disallowed_methods)] // tracing stamps events with the real clock
use crate::store::home;
use chrono::{Local, TimeZone};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub const KEEP_DAYS: i64 = 7;
pub const CAP_BYTES: u64 = 20 * 1024 * 1024;

static PROCESS: OnceLock<String> = OnceLock::new();
static COUNTER: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
/// What is running now (innermost external command), for a "working…" line in the TUI.
static LABEL: Mutex<Option<String>> = Mutex::new(None);

thread_local! {
    static STACK: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static WINDOW: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
}

pub fn trace_dir() -> PathBuf {
    home().join("trace")
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = matches!(std::env::var("TF_TRACE").as_deref(), Ok("off" | "0" | "no"));
        // `cargo test` binaries live in target/*/deps: their spans must not land in the real trace
        let testing = std::env::current_exe().is_ok_and(|p| p.components().any(|c| c.as_os_str() == "deps"));
        !off && !testing
    })
}

/// Names this process in every span (tui / cli / server / daemon / run). Call once, early.
pub fn init(process: &str) {
    let _ = PROCESS.set(process.to_string());
}

pub fn current_label() -> Option<String> {
    LABEL.lock().ok().and_then(|l| l.clone())
}

/// Start measuring one blocking stretch on this thread; see `window_end`.
pub fn window_start() {
    WINDOW.with(|w| *w.borrow_mut() = Some((String::new(), 0)));
}

/// The slowest span that finished on this thread since `window_start`.
pub fn window_end() -> Option<(String, u64)> {
    WINDOW.with(|w| w.borrow_mut().take()).filter(|(op, _)| !op.is_empty())
}

pub fn current_id() -> Option<String> {
    STACK.with(|s| s.borrow().last().cloned())
}

/// Makes spans started on this (new) thread children of `parent`.
pub struct Adopt(bool);
pub fn adopt(parent: Option<String>) -> Adopt {
    match parent {
        Some(p) => {
            STACK.with(|s| s.borrow_mut().push(p));
            Adopt(true)
        }
        None => Adopt(false),
    }
}
impl Drop for Adopt {
    fn drop(&mut self) {
        if self.0 {
            STACK.with(|s| {
                s.borrow_mut().pop();
            });
        }
    }
}

pub struct Span {
    id: String,
    parent: Option<String>,
    op: String,
    task: Option<String>,
    prog: Option<String>,
    repo: Option<String>,
    /// where in the code the command was started (file:line), for spans of external commands
    src: Option<String>,
    res: &'static str,
    start: Instant,
    ts: i64,
    on: bool,
    labelled: bool,
    min_ms: u64,
}

/// Starts a span; it is written when dropped. Keep it in a `let _s = …` binding.
pub fn span(op: &str) -> Span {
    let on = enabled();
    let id = format!("{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    let parent = STACK.with(|s| s.borrow().last().cloned());
    if on {
        STACK.with(|s| s.borrow_mut().push(id.clone()));
    }
    Span {
        id,
        parent,
        op: op.into(),
        task: None,
        prog: None,
        repo: None,
        src: None,
        res: "ok",
        start: Instant::now(),
        ts: Local::now().timestamp_millis(),
        on,
        labelled: false,
        min_ms: 0,
    }
}

/// A span for an external command: `git fetch` in repo folder `dir`. Only the program and the
/// subcommand are kept (the first word that is not a flag), never the other arguments.
#[track_caller]
pub fn command(program: &str, args: &[&str], dir: &Path) -> Span {
    let mut it = args.iter();
    let mut sub = "";
    while let Some(a) = it.next() {
        if matches!(*a, "-c" | "-C") {
            it.next(); // its value
        } else if !a.starts_with('-') {
            sub = a;
            break;
        }
    }
    let sub: String = sub.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(24).collect();
    let mut s = span(&format!("{program}.{sub}"));
    s.prog = Some(format!("{program} {sub}").trim().to_string());
    let loc = std::panic::Location::caller();
    s.src = Some(format!("{}:{}", loc.file().rsplit('/').next().unwrap_or(""), loc.line()));
    s.repo = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    if s.on {
        if let Ok(mut l) = LABEL.lock() {
            *l = Some(format!("{} ({})", s.prog.clone().unwrap_or_default(), s.repo.clone().unwrap_or_default()));
            s.labelled = true;
        }
    }
    s
}

impl Span {
    pub fn task(mut self, id: &str) -> Self {
        self.task = Some(id.to_string());
        self
    }
    /// Write the span only if it took at least `n` ms (for things that run very often).
    pub fn min_ms(mut self, n: u64) -> Self {
        self.min_ms = n;
        self
    }
    pub fn set_task(&mut self, id: &str) {
        self.task = Some(id.to_string());
    }
    pub fn fail(&mut self) {
        self.res = "error";
    }
    pub fn timeout(&mut self) {
        self.res = "timeout";
    }
    /// ok / error by a Result.
    pub fn result<T, E>(&mut self, r: &Result<T, E>) {
        if r.is_err() {
            self.res = "error";
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if !self.on {
            return;
        }
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(i) = s.iter().rposition(|x| *x == self.id) {
                s.truncate(i);
            }
        });
        if self.labelled {
            if let Ok(mut l) = LABEL.lock() {
                *l = None;
            }
        }
        let ms = self.start.elapsed().as_millis() as u64;
        WINDOW.with(|w| {
            if let Some((op, best)) = w.borrow_mut().as_mut() {
                if ms >= *best && !self.op.starts_with("tui.") {
                    *op = self.op.clone();
                    *best = ms;
                }
            }
        });
        if ms < self.min_ms {
            return;
        }
        let mut v = json!({"ts": self.ts, "proc": PROCESS.get().map(String::as_str).unwrap_or("cli"), "op": self.op, "id": self.id, "ms": ms, "res": self.res});
        let o = v.as_object_mut().unwrap();
        for (k, x) in [("parent", &self.parent), ("task", &self.task), ("prog", &self.prog), ("repo", &self.repo), ("src", &self.src)] {
            if let Some(x) = x {
                o.insert(k.into(), Value::String(x.clone()));
            }
        }
        write_line(&v.to_string());
    }
}

/// Records a finished operation without a guard (e.g. a stall measured by hand).
pub fn record(op: &str, ms: u64, detail_op: Option<&str>) {
    let mut s = span(op);
    s.prog = detail_op.map(str::to_string);
    s.ts = Local::now().timestamp_millis() - ms as i64;
    s.start = Instant::now() - std::time::Duration::from_millis(ms);
}

fn day_file(dir: &Path) -> PathBuf {
    dir.join(format!("{}.jsonl", Local::now().format("%Y-%m-%d")))
}

fn write_line(line: &str) {
    let dir = trace_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    if n.is_multiple_of(200) {
        prune(&dir, KEEP_DAYS, CAP_BYTES, &Local::now().format("%Y-%m-%d").to_string());
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(day_file(&dir)) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// Keeps the trace folder small: deletes day files older than `keep_days`, then the oldest days
/// until the total is under `cap`; a single day that is still too big loses its older half.
pub fn prune(dir: &Path, keep_days: i64, cap: u64, today: &str) {
    let Ok(today_d) = chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d") else { return };
    let mut files: Vec<(String, PathBuf, u64)> = vec![];
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(day) = name.strip_suffix(".jsonl") else { continue };
        let Ok(d) = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") else { continue };
        if (today_d - d).num_days() >= keep_days {
            let _ = fs::remove_file(e.path());
            continue;
        }
        files.push((day.to_string(), e.path(), e.metadata().map(|m| m.len()).unwrap_or(0)));
    }
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.2).sum();
    while total > cap && files.len() > 1 {
        let (_, p, sz) = files.remove(0);
        let _ = fs::remove_file(p);
        total -= sz;
    }
    if total > cap {
        if let Some((_, p, _)) = files.first() {
            if let Ok(text) = fs::read_to_string(p) {
                let lines: Vec<&str> = text.lines().collect();
                let keep = lines[lines.len() / 2..].join("\n");
                let _ = fs::write(p, format!("{keep}\n"));
            }
        }
    }
}

/// One span record read back.
#[derive(Clone, Debug)]
pub struct Rec {
    pub ts: i64,
    pub proc_: String,
    pub op: String,
    pub id: String,
    pub parent: Option<String>,
    pub task: Option<String>,
    pub prog: Option<String>,
    pub repo: Option<String>,
    /// file:line that started an external command (absent in older traces)
    pub src: Option<String>,
    pub ms: u64,
    pub res: String,
}

impl Rec {
    pub fn parse(line: &str) -> Option<Rec> {
        let v: Value = serde_json::from_str(line).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Rec {
            ts: v.get("ts")?.as_i64()?,
            proc_: s("proc")?,
            op: s("op")?,
            id: s("id")?,
            parent: s("parent"),
            task: s("task"),
            prog: s("prog"),
            repo: s("repo"),
            src: s("src"),
            ms: v.get("ms")?.as_u64()?,
            res: s("res").unwrap_or_default(),
        })
    }
    pub fn when(&self) -> String {
        Local.timestamp_millis_opt(self.ts).single().map(|t| t.format("%m-%d %H:%M:%S").to_string()).unwrap_or_default()
    }
}

/// Records from the trace folder that started within the last `since_ms`.
pub fn read_since(dir: &Path, since_ms: i64) -> Vec<Rec> {
    let cut = Local::now().timestamp_millis() - since_ms;
    let mut out = vec![];
    let mut names: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    names.sort();
    for p in names {
        for l in fs::read_to_string(p).unwrap_or_default().lines() {
            if let Some(r) = Rec::parse(l) {
                if r.ts + r.ms as i64 >= cut {
                    out.push(r);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_keeps_only_program_subcommand_and_repo_folder() {
        let s = command("git", &["-c", "x=SECRET", "fetch", "--quiet", "https://u:SECRET@h/r"], Path::new("/home/me/proj/repo-a"));
        assert_eq!(s.prog.as_deref(), Some("git fetch"));
        assert_eq!(s.repo.as_deref(), Some("repo-a"));
        let line = serde_json::to_string(&json!({"prog": s.prog, "repo": s.repo})).unwrap();
        assert!(!line.contains("SECRET") && !line.contains("/home"));
    }

    #[test]
    fn prune_drops_old_days_and_enforces_cap() {
        let d = std::env::temp_dir().join(format!("tf-trace-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let line = format!("{}\n", "x".repeat(99));
        for day in ["2026-11-20", "2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04"] {
            fs::write(d.join(format!("{day}.jsonl")), line.repeat(10)).unwrap();
        }
        prune(&d, 7, 1_000_000, "2026-12-04");
        assert!(!d.join("2026-11-20.jsonl").exists() && d.join("2026-12-01.jsonl").exists());
        prune(&d, 7, 2500, "2026-12-04");
        let total: u64 = fs::read_dir(&d).unwrap().flatten().map(|e| e.metadata().unwrap().len()).sum();
        assert!(total <= 2500, "total {total}");
        assert!(d.join("2026-12-04.jsonl").exists());
        prune(&d, 7, 400, "2026-12-04"); // one day alone is too big: halves
        let total: u64 = fs::read_dir(&d).unwrap().flatten().map(|e| e.metadata().unwrap().len()).sum();
        assert!(total <= 600);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rec_roundtrip() {
        let r = Rec::parse(r#"{"ts":1,"proc":"cli","op":"accept","id":"1-0","ms":5,"res":"ok","task":"T-1"}"#).unwrap();
        assert_eq!((r.op.as_str(), r.ms, r.task.as_deref()), ("accept", 5, Some("T-1")));
    }
}
