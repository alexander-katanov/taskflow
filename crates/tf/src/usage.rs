//! Approximate spend: cost and tokens read from the lead runs' logs (`runs/<T-N>/*.jsonl`).
//! The last `result` record of a run is cumulative and includes the subagents. When a run continues
//! the lead's earlier session (`claude --resume`), that record also includes the earlier runs of the
//! session, so a run's own share is its total minus the previous run of the same session. The
//! interactive main session leaves no such log, so it is not counted. Parsed files are cached by
//! mtime+size.

use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Usage {
    pub cost: f64,
    pub tokens: u64,
}

impl Usage {
    pub fn add(&mut self, o: Usage) {
        self.cost += o.cost;
        self.tokens += o.tokens;
    }
    /// This minus an earlier cumulative total of the same session (never below zero).
    pub fn since(&self, before: Usage) -> Usage {
        Usage { cost: (self.cost - before.cost).max(0.0), tokens: self.tokens.saturating_sub(before.tokens) }
    }
    pub fn is_empty(&self) -> bool {
        self.cost == 0.0 && self.tokens == 0
    }
    /// e.g. `$1.84 · 2.1M tok`
    pub fn label(&self) -> String {
        format!("${:.2} · {} tok", self.cost, human(self.tokens))
    }
}

fn human(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Usage of one run log: its last `result` record.
pub fn parse_run(text: &str) -> Usage {
    let last = text.lines().rev().filter(|l| l.contains("\"type\":\"result\"")).find_map(|l| serde_json::from_str::<Value>(l).ok());
    let Some(v) = last else { return Usage::default() };
    let cost = v.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
    let mut tokens = 0;
    if let Some(m) = v.get("modelUsage").and_then(Value::as_object) {
        for u in m.values() {
            for k in ["inputTokens", "outputTokens", "cacheCreationInputTokens", "cacheReadInputTokens"] {
                tokens += u.get(k).and_then(Value::as_u64).unwrap_or(0);
            }
        }
    }
    Usage { cost, tokens }
}

/// The claude session a run log belongs to (its first `init` record).
pub fn parse_session(text: &str) -> Option<String> {
    text.lines().filter(|l| l.contains("\"subtype\":\"init\"")).find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        v.get("session_id").and_then(Value::as_str).map(String::from)
    })
}

type Cache = Mutex<HashMap<PathBuf, (SystemTime, u64, (Option<String>, Usage))>>;

/// A run log's session and its cumulative usage.
fn file_usage(p: &Path) -> (Option<String>, Usage) {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let Ok(md) = fs::metadata(p) else { return (None, Usage::default()) };
    let key = (md.modified().unwrap_or(SystemTime::UNIX_EPOCH), md.len());
    if let Some((m, l, u)) = cache.lock().unwrap().get(p) {
        if (*m, *l) == key {
            return u.clone();
        }
    }
    let text = fs::read_to_string(p).unwrap_or_default();
    let u = (parse_session(&text), parse_run(&text));
    cache.lock().unwrap().insert(p.to_path_buf(), (key.0, key.1, u.clone()));
    u
}

/// A task's run logs, oldest first (the names start with a timestamp).
fn run_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Each run's own usage, oldest first: a run that continued a session counts only what it added.
pub fn runs_usage(dir: &Path) -> Vec<(PathBuf, Usage)> {
    let mut last: HashMap<String, Usage> = HashMap::new();
    run_files(dir)
        .into_iter()
        .map(|p| {
            let (sid, cum) = file_usage(&p);
            let own = match &sid {
                Some(s) => {
                    let own = last.get(s).map_or(cum, |b| cum.since(*b));
                    if !cum.is_empty() {
                        last.insert(s.clone(), cum);
                    }
                    own
                }
                None => cum,
            };
            (p, own)
        })
        .collect()
}

/// The cumulative cost a session had reached before this run log (0 for a new session): what to
/// subtract from the cost claude reports at the end of a continued run.
pub fn cost_before(path: &Path) -> f64 {
    let (Some(dir), (Some(sid), _)) = (path.parent(), file_usage(path)) else { return 0.0 };
    run_files(dir)
        .into_iter()
        .take_while(|p| p.as_path() != path)
        .filter_map(|p| match file_usage(&p) {
            (Some(s), u) if s == sid && !u.is_empty() => Some(u.cost),
            _ => None,
        })
        .last()
        .unwrap_or(0.0)
}

/// The cumulative cost a session has reached so far in this task's runs (0 if it has none).
pub fn session_total(dir: &Path, sid: &str) -> f64 {
    run_files(dir)
        .into_iter()
        .filter_map(|p| match file_usage(&p) {
            (Some(s), u) if s == sid && !u.is_empty() => Some(u.cost),
            _ => None,
        })
        .next_back()
        .unwrap_or(0.0)
}

/// Sum over all runs of one task (`dir` = `runs/<T-N>`).
pub fn dir_usage(dir: &Path) -> Usage {
    let mut t = Usage::default();
    for (_, u) in runs_usage(dir) {
        t.add(u);
    }
    t
}

/// Per task (sorted by id) and the project total (`runs` = project's runs dir).
pub fn project_usage(runs: &Path) -> (Vec<(String, Usage)>, Usage) {
    let mut per = vec![];
    let mut total = Usage::default();
    if let Ok(rd) = fs::read_dir(runs) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                let u = dir_usage(&e.path());
                total.add(u);
                if !u.is_empty() {
                    per.push((e.file_name().to_string_lossy().into_owned(), u));
                }
            }
        }
    }
    per.sort_by_key(|(id, _)| id.trim_start_matches("T-").parse::<u32>().unwrap_or(0));
    (per, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_last_result_with_subagents() {
        let log = r#"{"type":"assistant","message":{}}
{"type":"result","total_cost_usd":0.5,"modelUsage":{"a":{"inputTokens":10,"outputTokens":5,"cacheCreationInputTokens":100,"cacheReadInputTokens":1000}}}
{"type":"result","total_cost_usd":0.75,"modelUsage":{"a":{"inputTokens":10,"outputTokens":5,"cacheCreationInputTokens":100,"cacheReadInputTokens":1000},"b":{"inputTokens":1,"outputTokens":2,"cacheCreationInputTokens":0,"cacheReadInputTokens":0}}}
"#;
        let u = parse_run(log);
        assert_eq!(u, Usage { cost: 0.75, tokens: 1118 });
        assert_eq!(parse_run("garbage\n"), Usage::default());
        assert_eq!(Usage { cost: 1.84, tokens: 2_100_000 }.label(), "$1.84 · 2.1M tok");
    }

    #[test]
    fn continued_session_counts_only_its_own_share() {
        let dir = std::env::temp_dir().join(format!("tf-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let run = |sid: &str, cost: f64, tok: u64| {
            format!(
                "{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{sid}\"}}\n{{\"type\":\"result\",\"total_cost_usd\":{cost},\"modelUsage\":{{\"a\":{{\"inputTokens\":{tok}}}}}}}\n"
            )
        };
        fs::write(dir.join("20260101-000001-run1.jsonl"), run("s1", 0.10, 100)).unwrap();
        fs::write(dir.join("20260101-000002-run2.jsonl"), run("s1", 0.85, 900)).unwrap(); // continued: +0.75
        fs::write(dir.join("20260101-000003-run3.jsonl"), run("s2", 0.20, 50)).unwrap(); // new session
        fs::write(dir.join("20260101-000004-run4.jsonl"), run("s1", 0.90, 1000)).unwrap(); // continued: +0.05
        let own: Vec<f64> = runs_usage(&dir).iter().map(|(_, u)| (u.cost * 100.0).round() / 100.0).collect();
        assert_eq!(own, vec![0.10, 0.75, 0.20, 0.05]);
        let total = dir_usage(&dir);
        assert!((total.cost - 1.10).abs() < 1e-9 && total.tokens == 1050, "{total:?}");
        assert!((cost_before(&dir.join("20260101-000004-run4.jsonl")) - 0.85).abs() < 1e-9);
        assert_eq!(cost_before(&dir.join("20260101-000003-run3.jsonl")), 0.0);
        let _ = fs::remove_dir_all(&dir);
    }
}
