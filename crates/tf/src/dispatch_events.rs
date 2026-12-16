//! What the dispatcher (`tf daemon`) does, in a form the TUI reads without parsing text: one JSON
//! object per line in `<home>/tfd.events.jsonl`, a status file `<home>/tfd.status.json`, and a gh
//! counter file `<home>/tfd.gh.json`. `tfd.log` stays the free-text log for people.
//!
//! GitHub calls: everything tf sends to GitHub goes through `gh_call`, so the header can say how many
//! requests went out this hour and how many the rate limit has left (from the last response headers).

use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use tf_core::store;

const KEEP: usize = 500;
const MAX_BYTES: u64 = 256 * 1024;
const HOUR: u64 = 3600;

fn events_file() -> PathBuf {
    store::home().join("tfd.events.jsonl")
}
pub fn status_path() -> PathBuf {
    status_file()
}
fn status_file() -> PathBuf {
    store::home().join("tfd.status.json")
}
fn gh_file() -> PathBuf {
    store::home().join("tfd.gh.json")
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Event {
    /// unix seconds
    pub ts: u64,
    /// what kind of thing: lead, delivery, queue, limit, gh, error, system (open: new kinds are fine)
    pub kind: String,
    pub project: Option<String>,
    pub task: Option<String>,
    /// pull request number, for gh events about one
    pub pr: Option<u64>,
    /// the event in plain words
    pub text: String,
}

impl Event {
    pub fn new(kind: &str, text: impl Into<String>) -> Event {
        Event { ts: crate::phase::now(), kind: kind.into(), text: text.into(), ..Default::default() }
    }
    pub fn task(mut self, project: &str, id: &str) -> Event {
        self.project = Some(project.into());
        self.task = Some(id.into());
        self
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"ts": self.ts, "kind": self.kind, "text": self.text});
        if let Some(p) = &self.project {
            v["project"] = json!(p);
        }
        if let Some(t) = &self.task {
            v["task"] = json!(t);
        }
        if let Some(n) = self.pr {
            v["pr"] = json!(n);
        }
        v
    }

    pub fn from_json(v: &Value) -> Option<Event> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        Some(Event {
            ts: v.get("ts")?.as_u64()?,
            kind: s("kind")?,
            project: s("project"),
            task: s("task"),
            pr: v.get("pr").and_then(Value::as_u64),
            text: s("text")?,
        })
    }
}

/// Appends one event. Never fails the caller: an event that cannot be written is only lost.
pub fn emit(e: Event) {
    let _ = append_to(&events_file(), &e);
}

fn append_to(path: &std::path::Path, e: &Event) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{}", e.to_json())
}

/// Parses event lines; bad lines are skipped.
pub fn parse_lines(text: &str) -> Vec<Event> {
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| Event::from_json(&v)).collect()
}

/// The last `n` events, oldest first.
pub fn tail(n: usize) -> Vec<Event> {
    let all = parse_lines(&fs::read_to_string(events_file()).unwrap_or_default());
    let skip = all.len().saturating_sub(n);
    all.into_iter().skip(skip).collect()
}

/// Keeps the file small: past MAX_BYTES only the last KEEP events stay. Only the dispatcher calls it.
pub fn trim() {
    let p = events_file();
    if fs::metadata(&p).map(|m| m.len()).unwrap_or(0) <= MAX_BYTES {
        return;
    }
    let all = parse_lines(&fs::read_to_string(&p).unwrap_or_default());
    let keep = &all[all.len().saturating_sub(KEEP)..];
    let body: String = keep.iter().map(|e| format!("{}\n", e.to_json())).collect();
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::rename(&tmp, &p);
    }
}

// ---------- status ----------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    pub build: String,
    pub pid: u32,
    /// unix seconds the dispatcher started
    pub started: u64,
    /// the next thing it will do, in words ("update check at 18:40"); empty = nothing scheduled
    pub next: String,
}

pub fn write_status(s: &Status) {
    let v = json!({"build": s.build, "pid": s.pid, "started": s.started, "next": s.next});
    let _ = fs::write(status_file(), v.to_string());
}

pub fn read_status() -> Option<Status> {
    let v: Value = serde_json::from_str(&fs::read_to_string(status_file()).ok()?).ok()?;
    Some(Status {
        build: v.get("build")?.as_str()?.into(),
        pid: v.get("pid")?.as_u64()? as u32,
        started: v.get("started")?.as_u64()?,
        next: v.get("next").and_then(Value::as_str).unwrap_or("").into(),
    })
}

// ---------- GitHub request counter ----------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Gh {
    /// unix seconds of each request sent
    pub requests: Vec<u64>,
    /// requests the rate limit has left, from the last response; None = unknown
    pub remaining: Option<u64>,
    /// when the rate limit resets (unix seconds), when known
    pub reset: Option<u64>,
}

impl Gh {
    pub fn this_hour(&self, now: u64) -> usize {
        self.requests.iter().filter(|t| **t + HOUR > now).count()
    }
}

pub fn read_gh() -> Gh {
    let Some(v) = fs::read_to_string(gh_file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Gh::default() };
    Gh {
        requests: v.get("requests").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default(),
        remaining: v.get("remaining").and_then(Value::as_u64),
        reset: v.get("reset").and_then(Value::as_u64),
    }
}

/// Counts one GitHub request made at `now`; `remaining` / `reset` come from the response's rate-limit
/// headers (x-ratelimit-remaining / -reset) when the call has them.
pub fn count_gh(g: &mut Gh, now: u64, remaining: Option<u64>, reset: Option<u64>) {
    g.requests.retain(|t| *t + HOUR > now);
    g.requests.push(now);
    if remaining.is_some() {
        g.remaining = remaining;
        g.reset = reset;
    }
}

/// Records one request tf sent to GitHub: bumps the counter and, if `text` is not empty, logs it as
/// a `gh` event (`task` / `pr` when it is about one). The PR watcher calls this for every request.
pub fn gh_call(text: &str, task: Option<(&str, &str)>, pr: Option<u64>, remaining: Option<u64>, reset: Option<u64>) {
    let mut g = read_gh();
    count_gh(&mut g, crate::phase::now(), remaining, reset);
    let v = json!({"requests": g.requests, "remaining": g.remaining, "reset": g.reset});
    let _ = fs::write(gh_file(), v.to_string());
    if !text.is_empty() {
        let mut e = Event::new("gh", text);
        if let Some((p, t)) = task {
            e = e.task(p, t);
        }
        e.pr = pr;
        emit(e);
    }
}

// ---------- view model ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dot {
    Running,
    Stopped,
    OldBuild,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DispAction {
    Start,
    Restart,
}

pub fn dot(running: bool, outdated: bool) -> Dot {
    match (running, outdated) {
        (false, _) => Dot::Stopped,
        (true, true) => Dot::OldBuild,
        (true, false) => Dot::Running,
    }
}

/// A button only when it makes sense: start when stopped, restart on an old build.
pub fn action(d: Dot) -> Option<DispAction> {
    match d {
        Dot::Stopped => Some(DispAction::Start),
        Dot::OldBuild => Some(DispAction::Restart),
        Dot::Running => None,
    }
}

pub fn dot_label(d: Dot) -> &'static str {
    match d {
        Dot::Running => "running",
        Dot::Stopped => "stopped",
        Dot::OldBuild => "old build",
    }
}

pub fn uptime(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {}h", secs / 86400, secs % 86400 / 3600),
    }
}

/// The header lines above the events.
pub fn header(st: Option<&Status>, running: bool, gh: &Gh, now: u64) -> Vec<String> {
    let mut v = vec![];
    match (st, running) {
        (Some(s), true) => {
            v.push(format!("build {} · pid {} · up {}", s.build, s.pid, uptime(now.saturating_sub(s.started))));
            v.push(format!("next: {}", if s.next.is_empty() { "nothing scheduled" } else { &s.next }));
        }
        _ => v.push("not running".to_string()),
    }
    let rem = match gh.remaining {
        Some(r) => format!("{r} remaining"),
        None => "remaining unknown".to_string(),
    };
    v.push(format!("gh: {} requests this hour · {rem}", gh.this_hour(now)));
    v
}

/// One event as a line: "17:42:10  started lead for T-12".
pub fn event_line(e: &Event) -> String {
    format!("{}  {}", clock_secs(e.ts), e.text)
}

fn clock_secs(ts: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(ts as i64, 0).single().map(|d| d.format("%H:%M:%S").to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_round_trips_with_optional_fields() {
        let e = Event { ts: 5, kind: "gh".into(), project: Some("p".into()), task: Some("T-1".into()), pr: Some(99), text: "PR #99 changes requested".into() };
        assert_eq!(Event::from_json(&e.to_json()), Some(e));
        let bare = Event { ts: 6, kind: "system".into(), text: "started".into(), ..Default::default() };
        let j = bare.to_json();
        assert!(j.get("task").is_none() && j.get("pr").is_none());
        assert_eq!(Event::from_json(&j), Some(bare));
    }

    #[test]
    fn bad_lines_and_missing_fields_are_skipped() {
        let t = "not json\n{\"ts\":1,\"kind\":\"lead\",\"text\":\"a\"}\n{\"kind\":\"x\"}\n\n{\"ts\":2,\"kind\":\"gh\",\"text\":\"b\",\"extra\":1}\n";
        let ev = parse_lines(t);
        assert_eq!(ev.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn append_writes_one_line_per_event() {
        let d = std::env::temp_dir().join(format!("tf-ev-{}", std::process::id()));
        let p = d.join("e.jsonl");
        append_to(&p, &Event::new("lead", "one")).unwrap();
        append_to(&p, &Event::new("lead", "two\nlines")).unwrap();
        let s = fs::read_to_string(&p).unwrap();
        assert_eq!(s.lines().count(), 2);
        assert_eq!(parse_lines(&s)[1].text, "two\nlines");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn gh_counter_keeps_the_hour_and_the_last_known_remaining() {
        let mut g = Gh::default();
        count_gh(&mut g, 1000, Some(59), Some(4000));
        count_gh(&mut g, 2000, None, None);
        assert_eq!((g.this_hour(2000), g.remaining, g.reset), (2, Some(59), Some(4000)));
        count_gh(&mut g, 5000, Some(58), None);
        assert_eq!(g.requests, vec![2000, 5000]);
        assert_eq!(g.this_hour(5000), 2);
        assert_eq!(g.this_hour(5600), 1);
    }

    #[test]
    fn dot_and_action_per_state() {
        assert_eq!(dot(false, true), Dot::Stopped);
        assert_eq!(dot(true, true), Dot::OldBuild);
        assert_eq!(dot(true, false), Dot::Running);
        assert_eq!(action(Dot::Stopped), Some(DispAction::Start));
        assert_eq!(action(Dot::OldBuild), Some(DispAction::Restart));
        assert_eq!(action(Dot::Running), None);
    }

    #[test]
    fn header_says_build_uptime_next_and_gh() {
        let st = Status { build: "0.9 abc".into(), pid: 42, started: 1000, next: "update check at 18:40".into() };
        let gh = Gh { requests: vec![2000, 4000], remaining: Some(4990), reset: None };
        let h = header(Some(&st), true, &gh, 1000 + 3725);
        assert_eq!(h[0], "build 0.9 abc · pid 42 · up 1h 2m");
        assert_eq!(h[1], "next: update check at 18:40");
        assert_eq!(h[2], "gh: 2 requests this hour · 4990 remaining");
        let h = header(None, false, &Gh::default(), 10);
        assert_eq!(h, vec!["not running", "gh: 0 requests this hour · remaining unknown"]);
    }

    #[test]
    fn uptime_units() {
        assert_eq!([uptime(5), uptime(300), uptime(7200), uptime(90000)], ["5s", "5m", "2h 0m", "1d 1h"]);
    }
}
