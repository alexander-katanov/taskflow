//! Tool usage stats by role: which tools each role (lead, tf-worker, other subagents, delivery)
//! calls and which it never does, read from the run logs (`runs/<T-N>/*.jsonl`). One record per
//! (run, role) goes to `projects/<p>/stats/tools.jsonl`. Records hold counts and tool names only:
//! never command text, paths, prompts or file contents. `tf stats push` copies them into a clone of
//! a (private) stats repo set in `~/.taskflow/config.yml`.

use crate::adapters::{Git, Procs, RealGit, RealProcs};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use tf_core::models;
use tf_core::store::home;
use tf_core::{Project, Tracker};

/// What a record needs to know that the log itself does not say.
pub struct Ctx {
    pub project: String,
    pub task: String,
    /// `<T-N>/<file stem>`, unique per run log.
    pub run_id: String,
    pub run_no: u64,
    pub deliver: bool,
    pub lead_effort: String,
    pub worker_effort: String,
    pub worker_model: String,
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn tool_name(n: &str) -> String {
    if n == "Task" {
        "Agent".into()
    } else {
        n.to_string()
    }
}

/// The records of one run log (none if it has no `init` event).
pub fn parse_log(text: &str, c: &Ctx, machine: &str) -> Vec<Value> {
    let events: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let mut avail = BTreeSet::new();
    let mut lead_model = String::new();
    let mut time = String::new();
    let mut inited = false;
    // Agent tool_use id → (subagent_type, model)
    let mut agents: HashMap<String, (String, String)> = HashMap::new();
    for v in &events {
        if str_of(v, "type") == Some("system") && str_of(v, "subtype") == Some("init") && !inited {
            inited = true;
            avail = v.get("tools").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(tool_name).collect();
            lead_model = str_of(v, "model").unwrap_or("").to_string();
            time = str_of(v, "written_at").unwrap_or("").chars().take(19).collect();
        }
        for b in blocks(v) {
            if matches!(str_of(b, "name"), Some("Agent" | "Task")) {
                let i = b.get("input");
                let ty = i.and_then(|i| str_of(i, "subagent_type")).unwrap_or("general-purpose");
                let m = i.and_then(|i| str_of(i, "model")).unwrap_or("");
                if let Some(id) = str_of(b, "id") {
                    agents.insert(id.to_string(), (ty.to_string(), m.to_string()));
                }
            }
        }
    }
    if !inited {
        return vec![];
    }
    if time.is_empty() {
        time = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    }
    let lead_role = if c.deliver { "delivery" } else { "lead" };
    let mut counts: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut models: HashMap<String, String> = HashMap::new();
    counts.entry(lead_role.into()).or_default();
    for (ty, m) in agents.values() {
        counts.entry(ty.clone()).or_default();
        if !m.is_empty() {
            models.entry(ty.clone()).or_insert_with(|| m.clone());
        }
    }
    // the models each role's messages name, last one last
    let mut reported: HashMap<String, Vec<String>> = HashMap::new();
    for v in &events {
        let role = match str_of(v, "parent_tool_use_id") {
            None => lead_role.to_string(),
            Some(p) => agents
                .get(p)
                .map(|a| a.0.clone())
                .or_else(|| str_of(v, "subagent_type").map(String::from))
                .unwrap_or_else(|| "subagent".into()),
        };
        if let Some(m) = v.pointer("/message/model").and_then(Value::as_str).filter(|m| !m.is_empty() && !m.starts_with('<')) {
            if str_of(v, "type") == Some("assistant") {
                let seen = reported.entry(role.clone()).or_default();
                let earlier = seen.iter().position(|s| models::same_model(s, m)).map(|i| seen.remove(i));
                let init = (role == lead_role).then_some(lead_model.as_str());
                seen.push(models::keep_suffix(earlier.as_deref().or(init), m));
                counts.entry(role.clone()).or_default();
            }
        }
        for b in blocks(v) {
            if let Some(n) = str_of(b, "name") {
                *counts.entry(role.clone()).or_default().entry(tool_name(n)).or_insert(0) += 1;
            }
        }
    }
    let requested = requests(&events, &agents, lead_role);
    for r in requested.keys() {
        counts.entry(r.clone()).or_default();
    }
    counts
        .into_iter()
        .map(|(role, tools)| {
            let lead = role == lead_role;
            let worker = role == "tf-worker" || role == "tf-reviewer";
            let ran = reported.remove(&role).unwrap_or_default();
            let model = if let Some(m) = ran.last() {
                m.clone()
            } else if lead {
                lead_model.clone()
            } else if let Some(m) = models.get(&role) {
                m.clone()
            } else if worker && !c.worker_model.is_empty() {
                c.worker_model.clone()
            } else {
                lead_model.clone()
            };
            let effort = if lead {
                c.lead_effort.clone()
            } else if worker {
                c.worker_effort.clone()
            } else {
                String::new()
            };
            let unused: Vec<&String> = avail.iter().filter(|t| !tools.contains_key(*t)).collect();
            let mut rec = json!({
                "time": time, "machine": machine, "project": c.project, "task": c.task,
                "run": c.run_id, "run_no": c.run_no, "role": role, "model": model, "effort": effort,
                "tools": tools, "unused": unused,
            });
            // several in one run (a switch, two workers on different models): all of them
            if ran.len() > 1 {
                rec["models"] = json!(ran);
            }
            // Optional (absent in older records): tools/skills this role asked to have turned on.
            if let Some(r) = requested.get(&role) {
                rec["requested"] = json!(r);
            }
            rec
        })
        .collect()
}

/// Names in `Turn on <name> for <role>` phrases of `text` (name, role).
fn turn_on_phrases(text: &str) -> Vec<(String, String)> {
    let word = |s: &str| -> String {
        s.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == ':' || c == '/')).trim_end_matches(':').to_string()
    };
    let mut out = vec![];
    for part in text.split("Turn on ").skip(1) {
        let mut it = part.split_whitespace();
        let (Some(name), Some("for"), Some(role)) = (it.next(), it.next(), it.next()) else { continue };
        let (name, role) = (word(name), word(role));
        if !name.is_empty() && !role.is_empty() {
            out.push((name, role));
        }
    }
    out
}

/// Names in `needs <tool>:` phrases of `text`.
fn needs_phrases(text: &str) -> Vec<String> {
    let mut out = vec![];
    for part in text.split("needs ").skip(1) {
        let Some((name, _)) = part.split_once(':') else { continue };
        let name = name.trim_matches(|c: char| c == '`' || c == '"' || c == '\'' || c == '*');
        if !name.is_empty() && !name.contains(char::is_whitespace) {
            out.push(name.to_string());
        }
    }
    out
}

fn result_text(b: &Value) -> String {
    match b.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(|x| str_of(x, "text")).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Requests to turn on a tool/skill, per role: (1) the lead's `tf ask` Bash call saying
/// `Turn on <name> for <role>` (counted for that role), (2) a worker/reviewer Agent result saying
/// `needs <tool>:` (counted for that subagent). Only the tool/skill name is kept.
fn requests(events: &[Value], agents: &HashMap<String, (String, String)>, lead_role: &str) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut out: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut add = |role: &str, name: String| *out.entry(role.to_string()).or_default().entry(name).or_insert(0) += 1;
    for v in events {
        if str_of(v, "parent_tool_use_id").is_none() {
            for b in blocks(v) {
                let cmd = b.pointer("/input/command").and_then(Value::as_str).unwrap_or("");
                if str_of(b, "name") == Some("Bash") && cmd.contains("tf ask") {
                    for (name, role) in turn_on_phrases(cmd) {
                        let role = match role.as_str() {
                            "worker" => "tf-worker".to_string(),
                            "reviewer" => "tf-reviewer".to_string(),
                            "lead" => lead_role.to_string(),
                            r => r.to_string(),
                        };
                        add(&role, name);
                    }
                }
            }
        }
        if str_of(v, "type") == Some("user") {
            for b in v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                if str_of(b, "type") != Some("tool_result") {
                    continue;
                }
                let Some((ty, _)) = str_of(b, "tool_use_id").and_then(|id| agents.get(id)) else { continue };
                if ty == "tf-worker" || ty == "tf-reviewer" {
                    for name in needs_phrases(&result_text(b)) {
                        add(ty, name);
                    }
                }
            }
        }
    }
    out
}

/// `tool_use` blocks of an assistant event.
fn blocks(v: &Value) -> impl Iterator<Item = &Value> {
    let it = if str_of(v, "type") == Some("assistant") { v.pointer("/message/content").and_then(Value::as_array) } else { None };
    it.into_iter().flatten().filter(|b| str_of(b, "type") == Some("tool_use"))
}

// ---- config and machine ----

pub fn config_path() -> PathBuf {
    home().join("config.yml")
}

/// A `key: value` of `~/.taskflow/config.yml` (comments and quotes allowed).
pub fn config_get(key: &str) -> Option<String> {
    tf_core::settings::config_value(&fs::read_to_string(config_path()).ok()?, key)
}

pub fn machine() -> String {
    let name = config_get("machine").or_else(|| {
        let o = RealProcs.output_with("hostname".as_ref(), &mut |_| {}).ok()?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
    });
    let clean: String = name
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '-' })
        .collect();
    if clean.is_empty() {
        "unknown".into()
    } else {
        clean
    }
}

// ---- storing ----

fn stats_file(p: &Project) -> PathBuf {
    p.dir.join("stats").join("tools.jsonl")
}

fn key_of(v: &Value) -> (String, String) {
    (str_of(v, "run").unwrap_or("").to_string(), str_of(v, "role").unwrap_or("").to_string())
}

fn read_records(path: &Path) -> Vec<Value> {
    fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn write_records(path: &Path, recs: &[Value]) -> Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let mut s = String::new();
    for r in recs {
        s.push_str(&r.to_string());
        s.push('\n');
    }
    tf_core::store::write_atomic(path, &s)
}

fn ctx_for(t: &Tracker, task: &str, log: &Path, deliver: bool) -> Ctx {
    let f = &t.project.card.front;
    let eff = |k: &str| f.get(k).filter(|e| !e.is_empty()).unwrap_or_else(|| "default".into());
    let stem = log.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let run_no = stem.rsplit("-run").next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let lead_effort = t
        .get(task)
        .ok()
        .and_then(|c| c.front.get("lead_effort"))
        .filter(|e| !e.is_empty() && e != "default")
        .unwrap_or_else(|| eff("lead_effort"));
    Ctx {
        project: t.project.name.clone(),
        task: task.to_string(),
        run_id: format!("{task}/{stem}"),
        run_no,
        deliver,
        lead_effort,
        worker_effort: eff("worker_effort"),
        worker_model: f.get("worker_model").unwrap_or_default(),
    }
}

fn is_delivery(t: &Tracker, task: &str, run_no: u64) -> bool {
    t.get(task).ok().and_then(|c| c.section("History")).is_some_and(|h| h.contains(&format!("delivery run #{run_no} started")))
}

/// After a run: append its records to the project's stats (best effort; never fails the run).
pub fn record_run(t: &Tracker, task: &str, log: &Path, deliver: bool) {
    let _ = (|| -> Result<()> {
        let text = fs::read_to_string(log)?;
        let ctx = ctx_for(t, task, log, deliver);
        let new = parse_log(&text, &ctx, &machine());
        let path = stats_file(&t.project);
        let mut recs = read_records(&path);
        let have: BTreeSet<_> = recs.iter().map(key_of).collect();
        let before = recs.len();
        recs.extend(new.into_iter().filter(|r| !have.contains(&key_of(r))));
        if recs.len() > before {
            write_records(&path, &recs)?;
        }
        Ok(())
    })();
}

/// Rebuild a project's stats from all its run logs. Returns the number of records.
pub fn rebuild(p: &Project) -> Result<usize> {
    let t = Tracker::load(p.clone())?;
    let machine = machine();
    let mut recs = vec![];
    let mut tasks: Vec<PathBuf> =
        fs::read_dir(p.runs_dir()).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
    tasks.sort();
    for dir in tasks {
        let task = dir.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let mut logs: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
            .unwrap_or_default();
        logs.sort();
        for log in logs {
            let Ok(text) = fs::read_to_string(&log) else { continue };
            let run_no =
                log.file_stem().and_then(|s| s.to_str()).and_then(|s| s.rsplit("-run").next()).and_then(|n| n.parse().ok()).unwrap_or(0);
            let ctx = ctx_for(&t, &task, &log, is_delivery(&t, &task, run_no));
            recs.extend(parse_log(&text, &ctx, &machine));
        }
    }
    write_records(&stats_file(p), &recs)?;
    Ok(recs.len())
}

/// Tool calls and turn-on requests per role (`lead`, `tf-worker`, ...) in the last `days` days, from
/// the project's stored stats (rebuilt from the run logs when there are none). The bool: any records.
/// Counts per role, then per tool.
pub type RoleCounts = BTreeMap<String, BTreeMap<String, u64>>;

pub fn usage(p: &Project, days: i64) -> (RoleCounts, RoleCounts, bool) {
    if !stats_file(p).exists() {
        let _ = rebuild(p);
    }
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let recs: Vec<Value> =
        read_records(&stats_file(p)).into_iter().filter(|r| str_of(r, "time").unwrap_or("") >= cutoff.as_str()).collect();
    let (mut calls, mut req): (RoleCounts, RoleCounts) = Default::default();
    for r in &recs {
        let role = str_of(r, "role").unwrap_or("").to_string();
        for (key, out) in [("tools", &mut calls), ("requested", &mut req)] {
            for (k, n) in r.get(key).and_then(Value::as_object).into_iter().flatten() {
                *out.entry(role.clone()).or_default().entry(k.clone()).or_insert(0) += n.as_u64().unwrap_or(0);
            }
        }
    }
    (calls, req, !recs.is_empty())
}

// ---- tf stats tools ----

pub fn tools(projects: Vec<Project>, since: Option<&str>, do_rebuild: bool) -> Result<()> {
    let mut recs = vec![];
    for p in &projects {
        if do_rebuild || !stats_file(p).exists() {
            let n = rebuild(p)?;
            if do_rebuild {
                eprintln!("{}: rebuilt {n} records from run logs", p.name);
            }
        }
        recs.extend(read_records(&stats_file(p)));
    }
    if let Some(s) = since {
        recs.retain(|r| str_of(r, "time").unwrap_or("") >= s);
    }
    print!("{}", render(&recs));
    Ok(())
}

pub fn render(recs: &[Value]) -> String {
    if recs.is_empty() {
        return "no tool stats yet (no runs with logs in this period)\n".into();
    }
    let mut roles: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for r in recs {
        roles.entry(str_of(r, "role").unwrap_or("?")).or_default().push(r);
    }
    let mut out = String::new();
    for (role, rs) in roles {
        let mut calls: BTreeMap<String, u64> = BTreeMap::new();
        let mut avail: BTreeSet<String> = BTreeSet::new();
        let mut ran: BTreeSet<String> = BTreeSet::new();
        let mut asked: BTreeMap<String, u64> = BTreeMap::new();
        for r in &rs {
            if let Some(o) = r.get("requested").and_then(Value::as_object) {
                for (k, n) in o {
                    *asked.entry(k.clone()).or_insert(0) += n.as_u64().unwrap_or(0);
                }
            }
            if let Some(o) = r.get("tools").and_then(Value::as_object) {
                for (k, n) in o {
                    *calls.entry(k.clone()).or_insert(0) += n.as_u64().unwrap_or(0);
                    avail.insert(k.clone());
                }
            }
            for u in r.get("unused").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                avail.insert(u.to_string());
            }
            let several = r.get("models").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
            let one = str_of(r, "model").filter(|m| !m.is_empty());
            ran.extend(several.chain(one).map(models::display));
        }
        out.push_str(&format!("{role}  ({} runs; {})\n", rs.len(), ran.into_iter().collect::<Vec<_>>().join(", ")));
        let mut v: Vec<_> = calls.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let show_req = !asked.is_empty();
        if show_req {
            out.push_str(&format!("  {:<28} {:>6} {:>9}\n", "", "calls", "requested"));
        }
        for (t, n) in v {
            if show_req {
                out.push_str(&format!("  {t:<28} {n:>6} {:>9}\n", asked.remove(t).unwrap_or(0)));
            } else {
                out.push_str(&format!("  {t:<28} {n:>6}\n"));
            }
        }
        // requested but never called (e.g. turned off)
        for (t, n) in &asked {
            out.push_str(&format!("  {t:<28} {:>6} {n:>9}\n", 0));
        }
        let never: Vec<&String> = avail.iter().filter(|t| !calls.contains_key(*t)).collect();
        if never.is_empty() {
            out.push_str("  never used: none\n");
        } else {
            out.push_str(&format!("  never used ({}): {}\n", never.len(), never.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
        out.push('\n');
    }
    out.push_str("not covered: the interactive main session (it leaves no run log)\n");
    out
}

// ---- tf stats push ----

#[track_caller]
fn git(g: &dyn Git, dir: &Path, args: &[&str]) -> Result<String> {
    g.run(dir, args, std::time::Duration::from_secs(300))
}

/// Merge `local` into `existing` by (run, role); returns the merged lines, oldest first.
pub fn merge(existing: Vec<Value>, local: Vec<Value>) -> Vec<Value> {
    let mut have: BTreeSet<_> = existing.iter().map(key_of).collect();
    let mut all = existing;
    for r in local {
        if have.insert(key_of(&r)) {
            all.push(r);
        }
    }
    all.sort_by(|a, b| str_of(a, "time").cmp(&str_of(b, "time")).then(key_of(a).cmp(&key_of(b))));
    all
}

/// The local clone of the stats repo, cloned or brought up to date.
pub fn sync_repo(repo: &Path, url: &str) -> Result<()> {
    if !repo.join(".git").exists() {
        let _c = tf_core::trace::command("git", &["clone"], repo);
        let o = RealProcs
            .output_with("git".as_ref(), &mut |c| {
                c.args(["clone", url]).arg(repo);
            })
            .context("failed to run git")?;
        if !o.status.success() {
            bail!("git clone {url}: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
    } else if git(&RealGit, repo, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
        git(&RealGit, repo, &["pull", "--rebase", "-q"])?;
    }
    Ok(())
}

/// Stage everything, commit and push; false when there was nothing to commit.
pub fn commit_push(repo: &Path, msg: &str) -> Result<bool> {
    let g = &RealGit;
    git(g, repo, &["add", "-A"])?;
    if git(g, repo, &["status", "--porcelain"])?.is_empty() {
        return Ok(false);
    }
    git(g, repo, &["commit", "-q", "-m", msg])?;
    git(g, repo, &["push", "-q", "-u", "origin", "HEAD"])?;
    Ok(true)
}

pub fn push(projects: Vec<Project>) -> Result<()> {
    let _s = tf_core::trace::span("stats.push");
    let Some(url) = config_get("stats_repo") else {
        println!("stats_repo is not set in {}: nothing pushed (add a line `stats_repo: <git url>`)", config_path().display());
        return Ok(());
    };
    let repo = home().join("stats-repo");
    sync_repo(&repo, &url)?;
    let machine = machine();
    let mut added = 0;
    for p in &projects {
        if !stats_file(p).exists() {
            rebuild(p)?;
        }
        let local = read_records(&stats_file(p));
        if local.is_empty() {
            continue;
        }
        let dest = repo.join(&machine).join(format!("{}.jsonl", p.name));
        let existing = read_records(&dest);
        let before = existing.len();
        let merged = merge(existing, local);
        added += merged.len() - before;
        if merged.len() > before {
            write_records(&dest, &merged)?;
        }
    }
    if !commit_push(&repo, &format!("stats: {machine}, {added} new records"))? {
        println!("stats already up to date in {url} ({added} new records)");
        return Ok(());
    }
    println!("pushed {added} new records to {url} as {machine}/<project>.jsonl");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(deliver: bool) -> Ctx {
        Ctx {
            project: "p".into(),
            task: "T-1".into(),
            run_id: "T-1/x-run1".into(),
            run_no: 1,
            deliver,
            lead_effort: "medium".into(),
            worker_effort: "low".into(),
            worker_model: "haiku".into(),
        }
    }

    const LOG: &str = r#"{"type":"system","subtype":"init","model":"m-lead","written_at":"2026-12-03T23:32:24.776Z","tools":["Bash","Read","Task","Edit"]}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"subagent_type":"tf-worker","prompt":"SECRET prompt"}}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"echo SECRET /Users/x"}}]}}
{"type":"assistant","parent_tool_use_id":"a1","message":{"content":[{"type":"tool_use","id":"c1","name":"Read","input":{"file_path":"/Users/x/f"}},{"type":"tool_use","id":"c2","name":"Read","input":{}}]}}
{"type":"user","message":{"content":[]}}
"#;

    #[test]
    fn models_come_from_the_messages_and_read_as_names() {
        let log = r#"{"type":"system","subtype":"init","model":"claude-opus-5[1m]","tools":["Bash"]}
{"type":"assistant","message":{"model":"claude-opus-5","content":[{"type":"tool_use","id":"w","name":"Agent","input":{"subagent_type":"tf-worker","model":"sonnet"}}]}}
{"type":"assistant","parent_tool_use_id":"w","message":{"model":"claude-sonnet-5-6","content":[]}}
{"type":"assistant","parent_tool_use_id":"w","message":{"model":"claude-haiku-4-5-20251001","content":[]}}
"#;
        let r = parse_log(log, &ctx(false), "m");
        let of = |role: &str| r.iter().find(|x| x["role"] == role).unwrap().clone();
        assert_eq!(of("lead")["model"], "claude-opus-5[1m]");
        assert_eq!(of("tf-worker")["model"], "claude-haiku-4-5-20251001");
        let out = render(&r);
        assert!(out.contains("lead  (1 runs; Opus 5 [1m])"), "{out}");
        assert!(out.contains("tf-worker  (1 runs; Haiku 4.5, Sonnet 5.6)"), "{out}");
    }

    #[test]
    fn roles_counts_and_unused() {
        let r = parse_log(LOG, &ctx(false), "mac");
        assert_eq!(r.len(), 2);
        let lead = r.iter().find(|r| r["role"] == "lead").unwrap();
        assert_eq!(lead["tools"], json!({"Agent": 1, "Bash": 1}));
        assert_eq!(lead["unused"], json!(["Edit", "Read"]));
        assert_eq!(lead["model"], "m-lead");
        assert_eq!(lead["effort"], "medium");
        assert_eq!(lead["time"], "2026-12-03T23:32:24");
        let w = r.iter().find(|r| r["role"] == "tf-worker").unwrap();
        assert_eq!(w["tools"], json!({"Read": 2}));
        assert_eq!(w["unused"], json!(["Agent", "Bash", "Edit"]));
        assert_eq!(w["model"], "haiku");
        assert_eq!(w["effort"], "low");
    }

    #[test]
    fn no_command_text_or_paths() {
        let s = parse_log(LOG, &ctx(false), "mac").iter().map(|v| v.to_string()).collect::<String>();
        assert!(!s.contains("SECRET") && !s.contains("/Users") && !s.contains("echo"));
    }

    #[test]
    fn delivery_role_and_no_init() {
        assert!(parse_log(LOG, &ctx(true), "m").iter().any(|r| r["role"] == "delivery"));
        assert!(parse_log("{\"type\":\"assistant\"}\n", &ctx(false), "m").is_empty());
    }

    #[test]
    fn merge_dedups_by_run_and_role() {
        let r = parse_log(LOG, &ctx(false), "mac");
        let once = merge(vec![], r.clone());
        let twice = merge(once.clone(), r);
        assert_eq!(once.len(), 2);
        assert_eq!(twice, once);
    }

    #[test]
    fn render_lists_never_used() {
        let out = render(&parse_log(LOG, &ctx(false), "mac"));
        assert!(out.contains("tf-worker") && out.contains("never used (3): Agent, Bash, Edit"));
    }

    const REQ_LOG: &str = r#"{"type":"system","subtype":"init","model":"m","tools":["Bash","Task"]}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"subagent_type":"tf-worker","prompt":"p"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a1","content":[{"type":"text","text":"stopped. needs WebSearch: look up docs"}]}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"tf ask T-1 \"Turn on WebFetch for lead: need the page\""}}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b2","name":"Bash","input":{"command":"tf ask T-1 \"Turn on WebSearch for worker: why\""}}]}}
"#;

    #[test]
    fn requests_counted_and_rendered() {
        let r = parse_log(REQ_LOG, &ctx(false), "mac");
        let lead = r.iter().find(|r| r["role"] == "lead").unwrap();
        assert_eq!(lead["requested"], json!({"WebFetch": 1}));
        let w = r.iter().find(|r| r["role"] == "tf-worker").unwrap();
        assert_eq!(w["requested"], json!({"WebSearch": 2}));
        assert!(!parse_log(LOG, &ctx(false), "mac")[0].as_object().unwrap().contains_key("requested"));
        let out = render(&r);
        assert!(out.contains("requested") && out.contains("WebSearch") && out.contains("WebFetch"));
        assert!(!out.contains("why") && !out.contains("need the page"));
    }
}
