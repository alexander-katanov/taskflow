//! Per-role "turned off" lists for claude's built-in tools and skills.
//!
//! Flat keys, in `~/.taskflow/config.yml` (machine default) and PROJECT.md front (per-project
//! override; the project wins whenever the key is present, even empty):
//! `<role>_tools_off` (comma list of built-in tool names) and `<role>_skills` (`on`|`off`,
//! default on; claude only supports all-or-nothing for skills), role = lead | worker | reviewer.

use crate::stats;
use std::fs;
use std::path::Path;
use tf_core::front::Front;

/// A lead can't work without these (tf runs through Bash, subagents through Agent, SendMessage continues a worker). ToolSearch:
/// turning it off loads every deferred tool into the context up front (measured +12k tokens).
pub const LEAD_PROTECTED: &[&str] = &["Bash", "Read", "Edit", "Write", "Grep", "Glob", "Agent", "ToolSearch", "SendMessage"];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoleOff {
    pub tools: Vec<String>,
    pub skills_on: bool,
}

pub fn parse_list(v: &str) -> Vec<String> {
    let v = v.trim().trim_start_matches('[').trim_end_matches(']');
    let mut out: Vec<String> = Vec::new();
    for s in v.split(',') {
        let s = s.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn has_key(front: &Front, key: &str) -> bool {
    let pfx = format!("{key}:");
    front.lines().iter().any(|l| l.starts_with(&pfx))
}

/// Raw value of `key`: project front first (present even if empty wins), then the machine config.
fn lookup(front: &Front, key: &str, cfg: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if has_key(front, key) {
        return Some(front.get(key).unwrap_or_default());
    }
    cfg(key)
}

fn skills_value(v: &str) -> bool {
    !matches!(v.trim().to_lowercase().as_str(), "off" | "no" | "false" | "0")
}

/// Pure core of `resolve`, with the machine config injected.
pub fn resolve_with(front: &Front, role: &str, cfg: &dyn Fn(&str) -> Option<String>) -> RoleOff {
    let mut key_role = role;
    let mut tools_raw = lookup(front, &format!("{key_role}_tools_off"), cfg);
    let mut skills_raw = lookup(front, &format!("{key_role}_skills"), cfg);
    if role == "reviewer" {
        // reviewer falls back to the worker's settings when its own key is unset
        key_role = "worker";
        if tools_raw.is_none() {
            tools_raw = lookup(front, &format!("{key_role}_tools_off"), cfg);
        }
        if skills_raw.is_none() {
            skills_raw = lookup(front, &format!("{key_role}_skills"), cfg);
        }
    }
    RoleOff {
        tools: tools_raw.map(|v| parse_list(&v)).unwrap_or_default(),
        skills_on: skills_raw.map(|v| skills_value(&v)).unwrap_or(true),
    }
}

pub fn resolve(project: &Front, role: &str) -> RoleOff {
    resolve_with(project, role, &stats::config_get)
}

/// The lead's off list without the protected tools, plus the ones that were ignored.
pub fn lead_effective(off: &RoleOff) -> (Vec<String>, Vec<String>) {
    let (bad, ok): (Vec<String>, Vec<String>) =
        off.tools.iter().cloned().partition(|t| LEAD_PROTECTED.contains(&t.as_str()));
    (ok, bad)
}

/// Extra claude args for the lead.
pub fn lead_args(off: &RoleOff) -> Vec<String> {
    let (tools, _) = lead_effective(off);
    let mut a = Vec::new();
    if !tools.is_empty() {
        a.push("--disallowedTools".to_string());
        a.push(tools.join(","));
    }
    if !off.skills_on {
        a.push("--disable-slash-commands".to_string());
    }
    a
}

/// The "Turned off" line for a prompt; None when nothing is off.
/// `role` is "lead" for the lead's own wording, anything else for worker/reviewer.
/// `browser_off`: the lead has no browser (Claude in Chrome); it may ask for it.
pub fn turned_off_line(off: &RoleOff, role: &str, browser_off: bool) -> Option<String> {
    let tools = if role == "lead" { lead_effective(off).0 } else { off.tools.clone() };
    if tools.is_empty() && off.skills_on && !browser_off {
        return None;
    }
    let mut parts = Vec::new();
    if !off.skills_on {
        parts.push("skills: all".to_string());
    }
    if !tools.is_empty() {
        parts.push(format!("tools: {}", tools.join(", ")));
    }
    if browser_off {
        parts.push("browser (Claude in Chrome)".to_string());
    }
    let how = if role == "lead" {
        "If the task needs one, ask: move the task to Needs input with a question naming exactly what to turn on \
         (e.g. Turn on WebFetch for lead: needed to ...). For the browser ask: Turn on browser: chrome for this task: \
         <why, and which sites to open>; only the human can set it."
    } else {
        "If the task needs one, you cannot ask the human: stop and write in your Result: needs <tool>: <why>."
    };
    Some(format!("Turned off: {}. {how}", parts.join("; ")))
}

/// Tools and skills seen in the newest run's init event on this machine (for the TUI).
pub fn known_items(runs_root: &Path) -> (Vec<String>, Vec<String>) {
    let mut newest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    if let Ok(tasks) = fs::read_dir(runs_root) {
        for t in tasks.flatten() {
            let Ok(files) = fs::read_dir(t.path()) else { continue };
            for f in files.flatten() {
                let p = f.path();
                if p.extension().is_none_or(|e| e != "jsonl") {
                    continue;
                }
                let Ok(m) = f.metadata().and_then(|m| m.modified()) else { continue };
                if newest.as_ref().is_none_or(|(n, _)| m > *n) {
                    newest = Some((m, p));
                }
            }
        }
    }
    let Some((_, p)) = newest else { return (vec![], vec![]) };
    let Ok(text) = fs::read_to_string(p) else { return (vec![], vec![]) };
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        if v["type"] == "system" && v["subtype"] == "init" {
            let names = |k: &str| -> Vec<String> {
                v[k].as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default()
            };
            return (names("tools"), names("skills"));
        }
    }
    (vec![], vec![])
}

/// Every tool name that appeared in any run log's init event on this machine. A role's init list
/// leaves out what is turned off for it, so the union over all runs is the set of real tools.
pub fn known_tools_all(runs_root: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(tasks) = fs::read_dir(runs_root) else { return out };
    for t in tasks.flatten() {
        let Ok(files) = fs::read_dir(t.path()) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else { continue };
            for l in text.lines().filter(|l| l.contains("\"init\"")) {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
                if v["type"] == "system" && v["subtype"] == "init" {
                    for x in v["tools"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                        if !out.iter().any(|o| o == x) {
                            out.push(x.to_string());
                        }
                    }
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn front(lines: &[&str]) -> Front {
        Front::from_lines(lines.iter().map(|s| s.to_string()).collect())
    }
    fn cfg_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn parses_lists() {
        assert_eq!(parse_list("WebFetch, WebSearch,,WebFetch"), vec!["WebFetch", "WebSearch"]);
        assert_eq!(parse_list("[\"A\", 'B']"), vec!["A", "B"]);
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn defaults_are_all_on() {
        let r = resolve_with(&front(&[]), "lead", &cfg_of(&[]));
        assert_eq!(r, RoleOff { tools: vec![], skills_on: true });
    }

    #[test]
    fn config_is_default_project_overrides_even_empty() {
        let cfg = cfg_of(&[("worker_tools_off", "WebFetch"), ("worker_skills", "off")]);
        let r = resolve_with(&front(&[]), "worker", &cfg);
        assert_eq!(r.tools, vec!["WebFetch"]);
        assert!(!r.skills_on);
        let r = resolve_with(&front(&["worker_tools_off:", "worker_skills: on"]), "worker", &cfg);
        assert!(r.tools.is_empty());
        assert!(r.skills_on);
        let r = resolve_with(&front(&["worker_tools_off: NotebookEdit"]), "worker", &cfg);
        assert_eq!(r.tools, vec!["NotebookEdit"]);
    }

    #[test]
    fn reviewer_falls_back_to_worker() {
        let f = front(&["worker_tools_off: WebFetch"]);
        assert_eq!(resolve_with(&f, "reviewer", &cfg_of(&[])).tools, vec!["WebFetch"]);
        let f = front(&["worker_tools_off: WebFetch", "reviewer_tools_off: WebSearch"]);
        assert_eq!(resolve_with(&f, "reviewer", &cfg_of(&[])).tools, vec!["WebSearch"]);
        let f = front(&["worker_tools_off: WebFetch", "reviewer_tools_off:"]);
        assert!(resolve_with(&f, "reviewer", &cfg_of(&[])).tools.is_empty());
    }

    #[test]
    fn lead_protects_essentials() {
        let off = RoleOff { tools: vec!["Bash".into(), "WebFetch".into(), "Agent".into()], skills_on: false };
        let (ok, bad) = lead_effective(&off);
        assert_eq!(ok, vec!["WebFetch"]);
        assert_eq!(bad, vec!["Bash", "Agent"]);
        assert_eq!(lead_args(&off), vec!["--disallowedTools", "WebFetch", "--disable-slash-commands"]);
        assert!(lead_args(&RoleOff { tools: vec!["Bash".into()], skills_on: true }).is_empty());
    }

    #[test]
    fn line_only_when_something_off() {
        assert!(turned_off_line(&RoleOff { tools: vec![], skills_on: true }, "lead", false).is_none());
        assert!(turned_off_line(&RoleOff { tools: vec!["Bash".into()], skills_on: true }, "lead", false).is_none());
        let off = RoleOff { tools: vec!["WebFetch".into(), "WebSearch".into()], skills_on: false };
        let l = turned_off_line(&off, "lead", false).unwrap();
        assert!(l.starts_with("Turned off: skills: all; tools: WebFetch, WebSearch."));
        assert!(l.contains("Needs input"));
        let b = turned_off_line(&RoleOff { tools: vec![], skills_on: true }, "lead", true).unwrap();
        assert!(b.starts_with("Turned off: browser (Claude in Chrome)."), "{b}");
        assert!(b.contains("Turn on browser: chrome"));
        let l = turned_off_line(&off, "worker", false).unwrap();
        assert!(l.contains("needs <tool>: <why>"));
    }
}
