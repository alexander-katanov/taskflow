#![allow(unused_imports)]
use super::*;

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
    use crate::adapters::ClaudeRunner;
    // TF_EXE: tests run inside the test binary, which is not `tf`
    let exe = match std::env::var_os("TF_EXE") {
        Some(e) => PathBuf::from(e),
        None => std::env::current_exe()?,
    };
    fs::create_dir_all(runs_dir(t, id))?;
    let err = fs::File::create(runs_dir(t, id).join("spawn.err"))?;
    let args = ["-p".to_string(), t.project.name.clone(), "run".into(), id.to_string(), "-q".into()];
    crate::adapters::RealClaude.spawn_detached(exe, &args, err)
}

/// Turns stream-json events into one-line, human-readable entries with the actor (lead or which subagent).
#[derive(Default)]
pub(super) struct Formatter {
    pub(super) agents: HashMap<String, String>,
    pub(super) stats: Option<String>,
    pub(super) inits: usize,
    pub(super) turns: i64,
    pub(super) cost: f64,
    pub(super) ms: f64,
    /// What the session had cost before this run (a continued session reports its whole total).
    pub(super) base_cost: f64,
    /// Project's worker_effort / worker_model when the run started ("default" when unset).
    pub(super) effort: String,
    pub(super) default_model: String,
    /// Subagent calls of this run, in start order.
    pub(super) subs: Vec<SubCall>,
    /// The run's account, from its `_tf_account` line (written only with 2+ accounts): actors get `@<name>`.
    pub(super) acct: Option<String>,
}

/// Key of the first log line of a run with 2+ accounts: the account the run got.
pub const ACCOUNT_KEY: &str = "_tf_account";

/// One subagent call (Agent tool_use of the lead) and how it went.
pub(super) struct SubCall {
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
    pub(super) fn label(&self, effort: &str) -> String {
        if self.kind == "continued" {
            return format!("agent {} continued", self.model);
        }
        format!("{}({}, {effort})", self.kind, self.model)
    }
}

/// Subagent lines in History per run; the rest is folded into "and N more".
pub(super) const MAX_SUB_LINES: usize = 12;

pub(super) fn one_line(s: &str, max: usize) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s
    }
}

/// First `T-<n>.<m>…` in the text (a subtask id).
pub(super) fn find_sub_id(s: &str) -> Option<String> {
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

pub(super) fn tool_summary(name: &str, input: &Value) -> String {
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
    pub(super) fn history_lines(&self) -> Vec<String> {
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
    pub(super) fn summary_line(&self) -> Option<String> {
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

    pub(super) fn actor(&self, v: &Value) -> String {
        match v.get("parent_tool_use_id").and_then(Value::as_str) {
            Some(p) => self.with_acct(self.agents.get(p).map_or("sub", String::as_str)),
            None => self.with_acct("lead"),
        }
    }

    /// `worker(haiku) T-1.2` → `worker(haiku)@tok T-1.2` when the run recorded its account.
    fn with_acct(&self, who: &str) -> String {
        match &self.acct {
            Some(a) => match who.split_once(' ') {
                Some((kind, rest)) => format!("{kind}@{a} {rest}"),
                None => format!("{who}@{a}"),
            },
            None => who.to_string(),
        }
    }

    /// One `(actor, text)` per readable entry.
    pub(super) fn event(&mut self, v: &Value) -> Vec<(String, String)> {
        let mut out = vec![];
        if let Some(a) = v.get(ACCOUNT_KEY).and_then(Value::as_str).filter(|a| !a.is_empty()) {
            self.acct = Some(a.to_string());
            return out;
        }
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
                                    if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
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
                            } else if name == "SendMessage" && v.get("parent_tool_use_id").is_none_or(Value::is_null) {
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
                            Some(Value::Array(a)) => {
                                a.iter().filter_map(|x| x.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(" ")
                            }
                            _ => String::new(),
                        };
                        out.push((actor.clone(), format!("✗ {}", one_line(&txt, 400))));
                    }
                    if let Some(tid) = c.get("tool_use_id").and_then(Value::as_str) {
                        if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                            if let Some(sc) = self.subs.iter_mut().find(|s| s.tool_id == tid && s.ended.is_none()) {
                                sc.ended = Some(now_short());
                                sc.secs = sc.t0.elapsed().as_secs_f64();
                                sc.failed = c.get("is_error").and_then(Value::as_bool) == Some(true);
                            }
                        }
                        if let Some(who) = self.agents.get(tid) {
                            if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                                out.push((self.with_acct(who), "← finished".into()));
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
mod subagent_history_tests {
    use super::*;

    pub(super) fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }
    pub(super) fn call(id: &str, ty: &str, model: &str, sub: &str) -> Value {
        let m = if model.is_empty() { String::new() } else { format!(r#","model":"{model}""#) };
        ev(&format!(
            r#"{{"type":"assistant","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"subagent_type":"{ty}","description":"d","prompt":"do {sub}"{m}}}}}]}}}}"#
        ))
    }
    pub(super) fn turn(parent: &str) -> Value {
        ev(&format!(r#"{{"type":"assistant","parent_tool_use_id":"{parent}","message":{{"content":[{{"type":"text","text":"x"}}]}}}}"#))
    }
    pub(super) fn done(id: &str, err: bool) -> Value {
        ev(&format!(
            r#"{{"type":"user","parent_tool_use_id":null,"message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","is_error":{err}}}]}}}}"#
        ))
    }
    pub(super) fn fmt() -> Formatter {
        Formatter { effort: "high".into(), default_model: "sonnet".into(), ..Formatter::default() }
    }

    #[test]
    pub(super) fn two_workers_one_reviewer_with_override() {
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
    pub(super) fn no_subagents_adds_nothing_and_lines_are_capped() {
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

    pub(super) fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    pub(super) fn busy_until_continued_worker_replies() {
        let mut sp = SafePoints::default();
        sp.event(&ev(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m1","name":"SendMessage","input":{"to":"a1"}}]}}"#,
        ));
        sp.event(&ev(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"m1"}]}}"#));
        assert!(!sp.is_safe());
        sp.event(&ev(r#"{"type":"result"}"#));
        assert!(!sp.is_safe());
        sp.event(&ev(r#"{"type":"result"}"#));
        assert!(sp.is_safe());
    }

    #[test]
    pub(super) fn continued_counted_apart() {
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
mod account_tests {
    use super::*;

    #[test]
    fn actors_carry_the_account_the_run_recorded() {
        let dir = std::env::temp_dir().join(format!("tf-logacct-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let body = |head: &str| {
            format!(
                "{head}{}\n{}\n{}\n{}\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"plan"}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"r1","name":"Agent","input":{"subagent_type":"tf-reviewer","description":"check T-1"}}]}}"#,
                r#"{"type":"assistant","parent_tool_use_id":"r1","message":{"content":[{"type":"text","text":"looks fine"}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r1"}]}}"#,
            )
        };
        let with = dir.join("a-run1.jsonl");
        fs::write(&with, body(&format!("{{\"_ts\":\"x\",\"{ACCOUNT_KEY}\":\"tok\"}}\n"))).unwrap();
        let actors: Vec<String> = run_entries(&with).into_iter().map(|e| e.1).collect();
        assert!(actors.contains(&"lead@tok".to_string()), "{actors:?}");
        assert!(actors.iter().any(|a| a.starts_with("reviewer@tok")), "{actors:?}");
        // no account line (0 or 1 account at that run): plain names
        let without = dir.join("b-run2.jsonl");
        fs::write(&without, body("")).unwrap();
        let actors: Vec<String> = run_entries(&without).into_iter().map(|e| e.1).collect();
        assert!(actors.iter().all(|a| !a.contains('@')), "{actors:?}");
        assert!(actors.contains(&"lead".to_string()));
    }
}
