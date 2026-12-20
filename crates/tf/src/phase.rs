//! What a task is doing right now: `runs/<T-N>/state` (json: phase, detail, since, pid, updated,
//! step_since). Written by `tf run` (preparing → starting → running → stopping → finished / failed)
//! and by the dispatcher (queued: why the task is not started). The board, `tf ls`, `tf show` and
//! the card header read it through `view`.

use crate::run::pid_alive;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use tf_core::{Card, Tracker};

/// No event from the lead for this long: shown as "no progress".
pub const STUCK_SECS: u64 = 600;
/// A phase that took at least this long is written to History.
pub const LONG_SECS: u64 = 60;

pub const QUEUED: &str = "queued";
/// the run ended on the account's usage limit; detail = the reset time of day
pub const LIMIT: &str = "limit";
pub const PREPARING: &str = "preparing";
pub const STARTING: &str = "starting";
pub const RUNNING: &str = "running";
pub const STOPPING: &str = "stopping";
pub const FINISHED: &str = "finished";
pub const FAILED: &str = "failed";

#[derive(Clone, Debug, PartialEq)]
pub struct Phase {
    pub phase: String,
    pub detail: String,
    pub since: u64,
    pub pid: u32,
    pub updated: u64,
    /// when the current step (tool call) began; 0 = none
    pub step_since: u64,
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn path(t: &Tracker, id: &str) -> PathBuf {
    t.project.runs_dir().join(id).join("state")
}

pub fn pause_path(t: &Tracker, id: &str) -> PathBuf {
    t.project.runs_dir().join(id).join("pause")
}

pub fn read(t: &Tracker, id: &str) -> Option<Phase> {
    read_path(&path(t, id))
}

fn read_path(p: &std::path::Path) -> Option<Phase> {
    let v: Value = serde_json::from_str(&fs::read_to_string(p).ok()?).ok()?;
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(Phase {
        phase: v.get("phase")?.as_str()?.to_string(),
        detail: v.get("detail").and_then(Value::as_str).unwrap_or("").to_string(),
        since: n("since"),
        pid: n("pid") as u32,
        updated: n("updated"),
        step_since: n("step_since"),
    })
}

/// Writes the state atomically. `since` is kept while the phase stays the same. Returns the previous
/// state. `step_since` 0 means "no step in flight".
pub fn write(t: &Tracker, id: &str, phase: &str, detail: &str, pid: u32, step_since: u64) -> Option<Phase> {
    write_at(&path(t, id), phase, detail, pid, step_since, now())
}

/// Same, on a known file and with an explicit `updated` (the time of the last event of the run).
pub fn write_at(p: &std::path::Path, phase: &str, detail: &str, pid: u32, step_since: u64, updated: u64) -> Option<Phase> {
    let prev = read_path(p);
    let since = match &prev {
        Some(q) if q.phase == phase && q.pid == pid => q.since,
        _ => now(),
    };
    let _ = fs::create_dir_all(p.parent().unwrap());
    let body = json!({"phase": phase, "detail": detail, "since": since, "pid": pid, "updated": updated, "step_since": step_since});
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, body.to_string()).is_ok() {
        let _ = fs::rename(&tmp, p);
    }
    prev
}

pub fn state_path(t: &Tracker, id: &str) -> PathBuf {
    path(t, id)
}

pub fn clear(t: &Tracker, id: &str) {
    let _ = fs::remove_file(path(t, id));
}

/// "45s", "5m10s", "2h03m"
pub fn dur(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60).replace("m00s", "m"),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level {
    Normal,
    Warn,
    Dim,
}

#[derive(Clone, Debug)]
pub struct View {
    pub icon: &'static str,
    /// short, for a list row
    pub short: String,
    /// with elapsed time and the last step, for the card header
    pub long: String,
    pub level: Level,
}

/// The account name shown in a list row: at most this many chars, then `…`.
pub const ROW_ACCT_CHARS: usize = 12;

impl View {
    /// While the lead waits for subagents (workers / reviewers) the line names them and their account:
    /// `waiting for subagent worker ×2, reviewer running 40s` → `worker ×2, reviewer · acct tok (token) · running 40s`
    /// (the row: `… · tok (token) · …`, the name cut to `ROW_ACCT_CHARS`). Subagents run inside the
    /// lead's claude process, so the account is the lead's.
    pub fn with_agent_account(mut self, name: &str, token: bool) -> View {
        let kind = if token { " (token)" } else { "" };
        let cut = if name.chars().count() > ROW_ACCT_CHARS {
            format!("{}…", name.chars().take(ROW_ACCT_CHARS - 1).collect::<String>())
        } else {
            name.to_string()
        };
        insert_account(&mut self.short, &format!("{cut}{kind}"));
        insert_account(&mut self.long, &format!("acct {name}{kind}"));
        self
    }
}

/// The step text of a lead waiting for subagents (written by the run, read by `with_agent_account`).
pub const SUBAGENT_PREFIX: &str = "waiting for subagent ";

fn insert_account(text: &mut String, acct: &str) {
    let Some(i) = text.find(SUBAGENT_PREFIX) else { return };
    let start = i + SUBAGENT_PREFIX.len();
    let end = [" running ", " · "].iter().filter_map(|m| text[start..].find(m)).min().map_or(text.len(), |n| start + n);
    let sep = if text[end..].is_empty() || text[end..].starts_with(" ·") { "" } else { " ·" };
    // older runs wrote the type as is (`tf-worker`)
    let new = format!("{} · {acct}{sep}", text[start..end].replace("tf-", ""));
    text.replace_range(i..end, &new);
}

/// A run process of the task is alive (its state says an active phase and its pid exists).
pub fn live_run(p: &Option<Phase>) -> bool {
    p.as_ref().is_some_and(|p| matches!(p.phase.as_str(), PREPARING | STARTING | RUNNING | STOPPING) && pid_alive(p.pid))
}

pub fn run_alive(t: &Tracker, id: &str) -> bool {
    live_run(&read(t, id))
}

/// The phase to show for a task, or None when there is nothing to say (closed, handed off, blocked).
pub fn view(t: &Tracker, c: &Card) -> Option<View> {
    let id = c.id();
    let st = c.status();
    if !matches!(st.as_str(), "todo" | "in_progress") {
        return None;
    }
    let blocked = !t.open_blockers(c).is_empty();
    // a lead started by an older tf has no state file: its pid file still says it runs
    if read(t, &id).is_none() && crate::run::running_lead(t, &id).is_some() {
        return Some(View {
            icon: "▶",
            short: "running".into(),
            long: "running (no state file: started by an older tf)".into(),
            level: Level::Normal,
        });
    }
    // a limit phase only means something while the limit holds
    let ph = read(t, &id).filter(|p| p.phase != LIMIT || crate::accounts::any_limited());
    view_of(ph, st == "in_progress", blocked, pause_path(t, &id).exists(), crate::daemon::daemon_pid().is_some(), now())
}

/// The pure part of `view`, for tests.
pub fn view_of(ph: Option<Phase>, in_progress: bool, blocked: bool, pause: bool, daemon: bool, now: u64) -> Option<View> {
    let mk = |icon, short: String, long: String, level| Some(View { icon, short, long, level });
    if live_run(&ph) {
        let p = ph.unwrap();
        let since = dur(now.saturating_sub(p.since));
        let quiet = now.saturating_sub(p.updated);
        let step = if p.step_since > 0 && !p.detail.is_empty() {
            format!("{} running {}", p.detail, dur(now.saturating_sub(p.step_since)))
        } else {
            p.detail.clone()
        };
        if pause || p.phase == STOPPING {
            return mk("‖", "pausing".into(), format!("pausing · stops at the next safe point · {since}"), Level::Normal);
        }
        if quiet > STUCK_SECS && matches!(p.phase.as_str(), RUNNING | STARTING) {
            let last = if p.detail.is_empty() { String::new() } else { format!(" · last: {}", p.detail) };
            return mk(
                "⚠",
                format!("no progress for {}", dur(quiet)),
                format!("{} · no progress for {}{last}", p.phase, dur(quiet)),
                Level::Warn,
            );
        }
        return match p.phase.as_str() {
            PREPARING => mk("⟳", format!("preparing {}", p.detail), format!("preparing · {} · {since}", p.detail), Level::Normal),
            STARTING => mk("▶", "starting".into(), format!("starting · {} · {since}", p.detail), Level::Normal),
            _ => mk(
                "▶",
                format!("running · {step}"),
                format!("running · {step} · last event {} ago · run {since}", dur(quiet)),
                Level::Normal,
            ),
        };
    }
    if blocked || !(in_progress || ph.as_ref().is_some_and(|p| p.phase == QUEUED)) {
        return None;
    }
    if let Some(p) = ph.as_ref().filter(|p| p.phase == LIMIT && in_progress) {
        return mk(
            "⏳",
            format!("waiting for usage limit · resets {}", p.detail),
            format!("waiting for usage limit · resets {} · the lead continues after the reset", p.detail),
            Level::Warn,
        );
    }
    if pause {
        return mk(
            "‖",
            "stale pause request".into(),
            "stale pause request: no run is alive (cleaned up by the dispatcher)".into(),
            Level::Dim,
        );
    }
    if !daemon {
        return mk("⏳", "queued: dispatcher off".into(), "queued: dispatcher (tf daemon) is not running".into(), Level::Warn);
    }
    match ph {
        Some(p) if p.phase == QUEUED && pid_alive(p.pid) => {
            mk("⏳", format!("queued: {}", p.detail), format!("queued · {} · {}", p.detail, dur(now.saturating_sub(p.since))), Level::Warn)
        }
        _ if in_progress => mk("⏳", "waiting to start".into(), "waiting for the dispatcher to start the lead".into(), Level::Dim),
        _ => None,
    }
}

/// One text line for `tf ls` / `tf show`.
pub fn line(t: &Tracker, c: &Card) -> Option<String> {
    view(t, c).map(|v| format!("{} {}", v.icon, v.long))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ph(phase: &str, detail: &str, since: u64, updated: u64) -> Option<Phase> {
        Some(Phase { phase: phase.into(), detail: detail.into(), since, pid: std::process::id(), updated, step_since: 0 })
    }

    fn tracker(name: &str) -> (Tracker, String) {
        let dir = std::env::temp_dir().join(format!("tf-phase-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        let card = tf_core::Card::parse(dir.join("PROJECT.md"), "---\nname: p\n---\n").unwrap();
        let p = tf_core::Project { name: "p".into(), dir: dir.clone(), path: None, card };
        fs::write(dir.join("tasks/T-1.md"), "---\nid: T-1\ntitle: x\nstatus: in_progress\n---\n\n## History\n").unwrap();
        (Tracker::load(p).unwrap(), "T-1".into())
    }

    #[test]
    fn write_read_roundtrip_keeps_since_while_phase_same() {
        let (t, id) = tracker("rt");
        assert!(read(&t, &id).is_none());
        write(&t, &id, PREPARING, "git fetch 1/5", std::process::id(), 0);
        let a = read(&t, &id).unwrap();
        assert_eq!((a.phase.as_str(), a.detail.as_str()), (PREPARING, "git fetch 1/5"));
        let mut b = a.clone();
        b.since -= 100;
        fs::write(
            path(&t, &id),
            json!({"phase": b.phase, "detail": b.detail, "since": b.since, "pid": b.pid, "updated": b.updated, "step_since": 0})
                .to_string(),
        )
        .unwrap();
        write(&t, &id, PREPARING, "git fetch 2/5", std::process::id(), 0);
        let c = read(&t, &id).unwrap();
        assert_eq!(c.since, b.since, "same phase keeps since");
        assert_eq!(c.detail, "git fetch 2/5");
        write(&t, &id, RUNNING, "", std::process::id(), 0);
        assert!(read(&t, &id).unwrap().since >= c.since, "new phase restarts the clock");
        clear(&t, &id);
        assert!(read(&t, &id).is_none());
    }

    #[test]
    fn garbage_state_file_is_none() {
        let (t, id) = tracker("garbage");
        fs::create_dir_all(path(&t, &id).parent().unwrap()).unwrap();
        fs::write(path(&t, &id), "{not json").unwrap();
        assert!(read(&t, &id).is_none());
    }

    #[test]
    fn subagent_line_names_the_agent_and_account() {
        let p = ph(RUNNING, "waiting for subagent tf-reviewer", 100, 140).map(|p| Phase { step_since: 100, ..p });
        let v = view_of(p, true, false, false, true, 140).unwrap();
        assert!(v.long.contains("waiting for subagent tf-reviewer"), "{}", v.long);
        let v = v.with_agent_account("tok", true);
        assert!(v.long.starts_with("running · reviewer · acct tok (token) · running "), "{}", v.long);
        assert_eq!(v.short, "running · reviewer · tok (token) · running 40s");
        let plain = view_of(ph(RUNNING, "Bash ls", 100, 140), true, false, false, true, 140).unwrap().with_agent_account("x", false);
        assert!(!plain.long.contains("acct"));
    }

    #[test]
    fn several_subagents_and_a_long_account_name() {
        let p = ph(RUNNING, "waiting for subagent worker ×2, reviewer", 100, 140).map(|p| Phase { step_since: 100, ..p });
        let v = view_of(p, true, false, false, true, 140).unwrap().with_agent_account("a-very-long-account", false);
        assert!(v.long.starts_with("running · worker ×2, reviewer · acct a-very-long-account · running 40s"), "{}", v.long);
        assert_eq!(v.short, "running · worker ×2, reviewer · a-very-long… · running 40s");
    }

    #[test]
    fn durations() {
        assert_eq!(dur(45), "45s");
        assert_eq!(dur(130), "2m10s");
        assert_eq!(dur(600), "10m");
        assert_eq!(dur(7380), "2h03m");
    }

    #[test]
    fn preparing_shows_progress() {
        let v = view_of(ph(PREPARING, "git fetch 12/49", 1000, 1130), true, false, false, true, 1130).unwrap();
        assert_eq!(v.short, "preparing git fetch 12/49");
        assert!(v.long.contains("2m10s"), "{}", v.long);
    }

    #[test]
    fn long_tool_is_running_not_stuck_but_silence_is() {
        let mut p = ph(RUNNING, "Bash sleep 900", 0, 1000).unwrap();
        p.step_since = 1000;
        let v = view_of(Some(p.clone()), true, false, false, true, 1000 + 420).unwrap();
        assert!(v.short.contains("Bash sleep 900 running 7m"), "{}", v.short);
        assert_eq!(v.level, Level::Normal);
        let v = view_of(Some(p), true, false, false, true, 1000 + 601).unwrap();
        assert_eq!(v.level, Level::Warn);
        assert!(v.short.starts_with("no progress for 10m"), "{}", v.short);
        assert!(v.long.contains("last: Bash sleep 900"), "{}", v.long);
    }

    #[test]
    fn pause_mark_only_with_live_run() {
        let live = ph(RUNNING, "Bash", 0, 100);
        assert_eq!(view_of(live, true, false, true, true, 110).unwrap().icon, "‖");
        // dead pid: the pause file is stale
        let dead = Some(Phase { pid: 0, ..ph(RUNNING, "Bash", 0, 100).unwrap() });
        let v = view_of(dead, true, false, true, true, 110).unwrap();
        assert_eq!(v.short, "stale pause request");
        let v = view_of(None, true, false, false, true, 110).unwrap();
        assert_ne!(v.icon, "‖");
    }

    #[test]
    fn queued_says_why_and_dispatcher_off() {
        let q = ph(QUEUED, "max_leads 5/5", 100, 100);
        let v = view_of(q.clone(), false, false, false, true, 160).unwrap();
        assert_eq!(v.short, "queued: max_leads 5/5");
        assert!(v.long.contains("1m"));
        let v = view_of(q, true, false, false, false, 160).unwrap();
        assert!(v.short.contains("dispatcher off"));
        let l = ph(LIMIT, "18:40", 100, 100);
        assert_eq!(view_of(l, true, false, false, true, 160).unwrap().short, "waiting for usage limit · resets 18:40");
        assert!(view_of(None, false, false, false, true, 1).is_none(), "plain todo: nothing to say");
        assert!(view_of(None, true, true, false, true, 1).is_none(), "blocked: blockers are shown instead");
    }
}
