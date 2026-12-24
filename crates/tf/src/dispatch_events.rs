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

/// Changes when the events file does (it is appended to, or replaced by `trim`); None = no file.
pub fn stamp() -> Option<(u64, u64, std::time::SystemTime)> {
    let m = fs::metadata(events_file()).ok()?;
    Some((std::os::unix::fs::MetadataExt::ino(&m), m.len(), m.modified().ok()?))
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

/// Longest the project column gets.
pub const PROJECT_COL_MAX: usize = 12;
/// Width of "17:42:10  " before the project column.
pub const CLOCK_COLS: usize = 10;

/// Width of the project column for these events: the longest project name, at most
/// PROJECT_COL_MAX; 0 when none of them has a project (no column then).
pub fn project_col_width(ev: &[Event]) -> usize {
    ev.iter().filter_map(|e| e.project.as_deref()).map(|p| p.chars().count()).max().unwrap_or(0).min(PROJECT_COL_MAX)
}

/// The project cell of a line: the name cut / padded to `pw` plus two spaces ("" when pw is 0).
pub fn project_cell(e: &Event, pw: usize) -> String {
    if pw == 0 {
        return String::new();
    }
    let p: String = e.project.as_deref().unwrap_or("").chars().take(pw).collect();
    format!("{p:<pw$}  ")
}

/// One event as a line: "17:42:10  atlas  started lead for T-12". `pw` is the project column
/// width (see project_col_width); events without a project leave it blank.
pub fn event_line(e: &Event, pw: usize) -> String {
    format!("{}  {}{}", clock_secs(e.ts), project_cell(e, pw), e.text)
}

/// Which events the dispatcher view shows; `f` opens a list to pick one.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum LogFilter {
    #[default]
    All,
    /// errors, limits, leads and status changes: no gh and pr lines
    Important,
    /// `error` and `limit` events
    Errors,
    /// `lead` and `delivery` events
    Leads,
    /// `gh` and `pr` events
    Github,
    /// `system` events
    System,
    /// events of the task selected on the board
    Task,
    /// one project's events; the empty name means events without a project
    Project(String),
}

impl LogFilter {
    /// The name saved in `tui-dispfilter`.
    pub fn name(&self) -> String {
        match self {
            LogFilter::All => "all".into(),
            LogFilter::Important => "important".into(),
            LogFilter::Errors => "errors".into(),
            LogFilter::Leads => "leads".into(),
            LogFilter::Github => "github".into(),
            LogFilter::System => "system".into(),
            LogFilter::Task => "task".into(),
            LogFilter::Project(p) => format!("project:{p}"),
        }
    }
    /// Reads a saved name. A project that is not in `projects` (and unknown text) gives `All`.
    pub fn from_name(s: &str, projects: &[String]) -> LogFilter {
        let s = s.trim();
        if let Some(p) = s.strip_prefix("project:") {
            return if p.is_empty() || projects.iter().any(|x| x == p) { LogFilter::Project(p.into()) } else { LogFilter::All };
        }
        [LogFilter::All, LogFilter::Important, LogFilter::Errors, LogFilter::Leads, LogFilter::Github, LogFilter::System, LogFilter::Task]
            .into_iter()
            .find(|f| f.name() == s)
            .unwrap_or_default()
    }
    /// For the pane title and the list: "all", "errors", "project: atlas", "task: T-5".
    pub fn label(&self, task: Option<&str>) -> String {
        match self {
            LogFilter::Project(p) if p.is_empty() => "project: (none)".into(),
            LogFilter::Project(p) => format!("project: {p}"),
            LogFilter::Task => format!("task: {}", task.unwrap_or("none selected")),
            f => f.name(),
        }
    }
    /// `task` is the task selected on the board.
    pub fn keeps(&self, e: &Event, task: Option<&str>) -> bool {
        let kind = e.kind.as_str();
        match self {
            LogFilter::All => true,
            LogFilter::Important => !matches!(kind, "gh" | "pr"),
            LogFilter::Errors => matches!(kind, "error" | "limit"),
            LogFilter::Leads => matches!(kind, "lead" | "delivery"),
            LogFilter::Github => matches!(kind, "gh" | "pr"),
            LogFilter::System => kind == "system",
            LogFilter::Task => task.is_some() && e.task.as_deref() == task,
            LogFilter::Project(p) => e.project.as_deref().unwrap_or("") == p,
        }
    }
}

/// The filters the list offers: the fixed ones, then the current project, the other projects in
/// `ev` (sorted), and last the events without a project (when there are some).
pub fn filter_choices(ev: &[Event], current: &str) -> Vec<LogFilter> {
    let mut v = vec![
        LogFilter::All,
        LogFilter::Important,
        LogFilter::Errors,
        LogFilter::Leads,
        LogFilter::Github,
        LogFilter::System,
        LogFilter::Task,
    ];
    if !current.is_empty() {
        v.push(LogFilter::Project(current.into()));
    }
    let mut others: Vec<&str> = ev.iter().filter_map(|e| e.project.as_deref()).filter(|p| !p.is_empty() && *p != current).collect();
    others.sort();
    others.dedup();
    v.extend(others.into_iter().map(|p| LogFilter::Project(p.into())));
    if ev.iter().any(|e| e.project.is_none()) {
        v.push(LogFilter::Project(String::new()));
    }
    v
}

pub fn filter_events(ev: Vec<Event>, f: &LogFilter, task: Option<&str>) -> Vec<Event> {
    ev.into_iter().filter(|e| f.keeps(e, task)).collect()
}

/// Whether the search `q` (case-insensitive substring) hits the event: its text, task id,
/// project or PR number. An empty query hits everything.
pub fn matches(e: &Event, q: &str) -> bool {
    let q = q.to_lowercase();
    q.is_empty()
        || e.text.to_lowercase().contains(&q)
        || e.task.as_deref().is_some_and(|t| t.to_lowercase().contains(&q))
        || e.project.as_deref().is_some_and(|p| p.to_lowercase().contains(&q))
        || e.pr.is_some_and(|n| n.to_string().contains(&q))
}

/// Char ranges of `line` that the case-insensitive search `q` covers, left to right, not overlapping.
pub fn match_ranges(line: &[char], q: &str) -> Vec<(usize, usize)> {
    let q: Vec<char> = q.to_lowercase().chars().collect();
    let low: Vec<char> = line.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let mut out = vec![];
    let mut i = 0;
    while !q.is_empty() && i + q.len() <= low.len() {
        if low[i..i + q.len()] == q[..] {
            out.push((i, i + q.len()));
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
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
        let e = Event {
            ts: 5,
            kind: "gh".into(),
            project: Some("p".into()),
            task: Some("T-1".into()),
            pr: Some(99),
            text: "PR #99 changes requested".into(),
        };
        assert_eq!(Event::from_json(&e.to_json()), Some(e));
        let bare = Event { ts: 6, kind: "system".into(), text: "started".into(), ..Default::default() };
        let j = bare.to_json();
        assert!(j.get("task").is_none() && j.get("pr").is_none());
        assert_eq!(Event::from_json(&j), Some(bare));
    }

    #[test]
    fn search_matches_text_task_project_and_pr_ignoring_case() {
        let e = Event {
            ts: 1,
            kind: "gh".into(),
            project: Some("Atlas".into()),
            task: Some("T-12".into()),
            pr: Some(345),
            text: "Changes Requested".into(),
        };
        for q in ["", "changes req", "CHANGES", "t-12", "atlas", "ATL", "345", "45"] {
            assert!(matches(&e, q), "{q}");
        }
        for q in ["nope", "T-13", "346"] {
            assert!(!matches(&e, q), "{q}");
        }
        let bare = Event::new("system", "started");
        assert!(matches(&bare, "START") && !matches(&bare, "T-1"));
    }

    #[test]
    fn search_after_filter_and_ranges() {
        let mk = |k: &str, t: &str| Event::new(k, t);
        let ev = vec![mk("error", "boom one"), mk("gh", "boom two"), mk("error", "fine")];
        let kept: Vec<_> = filter_events(ev, &LogFilter::Errors, None).into_iter().filter(|e| matches(e, "BOOM")).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "boom one");
        let l: Vec<char> = "Foo foo FOO".chars().collect();
        assert_eq!(match_ranges(&l, "foo"), vec![(0, 3), (4, 7), (8, 11)]);
        assert!(match_ranges(&l, "").is_empty() && match_ranges(&l, "x").is_empty());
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

    fn ev(kind: &str, project: Option<&str>, text: &str) -> Event {
        Event { ts: 0, kind: kind.into(), project: project.map(String::from), text: text.into(), ..Default::default() }
    }

    #[test]
    fn event_line_has_a_project_column_only_when_asked() {
        let a = ev("lead", Some("atlas"), "started lead for T-105");
        let b = ev("system", None, "dispatcher started");
        let c = ev("lead", Some("a-very-long-project-name"), "x");
        assert_eq!(project_col_width(&[a.clone(), b.clone(), c.clone()]), 12);
        assert_eq!(project_col_width(std::slice::from_ref(&b)), 0);
        assert!(event_line(&a, 7).ends_with("  atlas    started lead for T-105"));
        assert!(event_line(&b, 7).ends_with(&format!("  {}  dispatcher started", " ".repeat(7))));
        assert!(event_line(&c, 12).ends_with("  a-very-long-  x"));
        assert!(event_line(&b, 0).ends_with("  dispatcher started") && !event_line(&b, 0).ends_with("   dispatcher started"));
    }

    fn mixed() -> Vec<Event> {
        let mut t = ev("lead", Some("a"), "lead a");
        t.task = Some("T-1".into());
        vec![
            ev("system", None, "started"),
            t,
            ev("lead", Some("b"), "lead b"),
            ev("delivery", Some("b"), "delivered"),
            ev("gh", None, "gh call"),
            ev("pr", Some("a"), "pr a"),
            ev("error", None, "boom"),
            ev("limit", None, "limit"),
        ]
    }

    #[test]
    fn each_filter_keeps_its_events() {
        let list = mixed();
        let texts =
            |f: LogFilter, task: Option<&str>| filter_events(list.clone(), &f, task).into_iter().map(|e| e.text).collect::<Vec<_>>();
        assert_eq!(texts(LogFilter::All, None).len(), 8);
        assert_eq!(texts(LogFilter::Important, None), ["started", "lead a", "lead b", "delivered", "boom", "limit"]);
        assert_eq!(texts(LogFilter::Errors, None), ["boom", "limit"]);
        assert_eq!(texts(LogFilter::Leads, None), ["lead a", "lead b", "delivered"]);
        assert_eq!(texts(LogFilter::Github, None), ["gh call", "pr a"]);
        assert_eq!(texts(LogFilter::System, None), ["started"]);
        assert_eq!(texts(LogFilter::Task, Some("T-1")), ["lead a"]);
        assert!(texts(LogFilter::Task, None).is_empty());
        assert_eq!(texts(LogFilter::Project("a".into()), None), ["lead a", "pr a"]);
        assert_eq!(texts(LogFilter::Project(String::new()), None), ["started", "gh call", "boom", "limit"]);
        // a kind that is in no list still shows under all
        let odd = vec![ev("queue", None, "q")];
        assert_eq!(filter_events(odd, &LogFilter::All, None).len(), 1);
    }

    #[test]
    fn choices_list_the_current_project_first() {
        let c = filter_choices(&mixed(), "b");
        assert_eq!(
            &c[..7],
            [
                LogFilter::All,
                LogFilter::Important,
                LogFilter::Errors,
                LogFilter::Leads,
                LogFilter::Github,
                LogFilter::System,
                LogFilter::Task
            ]
        );
        assert_eq!(&c[7..], [LogFilter::Project("b".into()), LogFilter::Project("a".into()), LogFilter::Project(String::new())]);
        // no events without a project: no such entry; current project not in the log still listed
        let only = vec![ev("lead", Some("a"), "x")];
        assert_eq!(filter_choices(&only, "z")[7..], [LogFilter::Project("z".into()), LogFilter::Project("a".into())]);
    }

    #[test]
    fn saved_names_load_back() {
        let projects = vec!["a".to_string()];
        for f in filter_choices(&mixed(), "a") {
            assert_eq!(
                LogFilter::from_name(&f.name(), &projects),
                if matches!(&f, LogFilter::Project(p) if p == "b") { LogFilter::All } else { f }
            );
        }
        assert_eq!(LogFilter::from_name(" errors\n", &projects), LogFilter::Errors);
        assert_eq!(LogFilter::from_name("project:gone", &projects), LogFilter::All);
        assert_eq!(LogFilter::from_name("project", &projects), LogFilter::All, "the old saved value");
        assert_eq!(LogFilter::from_name("junk", &projects), LogFilter::All);
        assert_eq!(LogFilter::Project("atlas".into()).label(None), "project: atlas");
        assert_eq!(LogFilter::Task.label(Some("T-5")), "task: T-5");
    }

    #[test]
    fn uptime_units() {
        assert_eq!([uptime(5), uptime(300), uptime(7200), uptime(90000)], ["5s", "5m", "2h 0m", "1d 1h"]);
    }
}
