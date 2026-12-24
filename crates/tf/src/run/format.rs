#![allow(unused_imports)]
use super::tasks::TaskEvent;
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
    /// Agent tool_use id → who that subagent is.
    pub(super) agents: HashMap<String, Agent>,
    /// The lead's latest reported model, and the `init` one (it carries a `[1m]` suffix).
    pub(super) lead_model: Option<String>,
    pub(super) lead_init: Option<String>,
    /// What ran, as reported: the run seeds it from `models.json` and writes it back.
    pub(super) ran: Models,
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

/// A subagent as the log names it.
pub(super) struct Agent {
    kind: String,
    /// the `model` of the Agent call (an alias), "" when it named none
    requested: String,
    sub_id: Option<String>,
    /// the id claude reported for it
    version: Option<String>,
    /// claude's agent id, for one met only by its events (first called in an earlier run)
    agent_id: Option<String>,
}

impl Agent {
    fn model(&self) -> Option<String> {
        match &self.version {
            Some(v) => Some(models::display(v)),
            None => (!self.requested.is_empty()).then(|| self.requested.clone()),
        }
    }
}

/// `kind(model)@account T-1.2`, each part only when known.
fn who(kind: &str, model: Option<&str>, acct: Option<&str>, sub_id: Option<&str>) -> String {
    let model = model.map(|m| format!("({m})")).unwrap_or_default();
    let acct = acct.map(|a| format!("@{a}")).unwrap_or_default();
    let sub = sub_id.map(|s| format!(" {s}")).unwrap_or_default();
    format!("{kind}{model}{acct}{sub}")
}

/// The model of an assistant message (claude writes `<synthetic>` for its own messages).
fn message_model(v: &Value) -> Option<&str> {
    v.pointer("/message/model").and_then(Value::as_str).filter(|m| !m.is_empty() && !m.starts_with('<'))
}

/// One subagent call (Agent tool_use of the lead) and how it went.
pub(super) struct SubCall {
    tool_id: String,
    kind: String,
    /// the requested alias; the agent id for a continued one
    model: String,
    /// the id claude reported
    version: Option<String>,
    sub_id: Option<String>,
    started: String,
    ended: Option<String>,
    t0: std::time::Instant,
    secs: f64,
    turns: usize,
    /// how it ended: finished / stopped / failed
    how: &'static str,
    /// claude's task id, from `task_started`
    task_id: Option<String>,
    background: bool,
    /// a continued call: the agent's type, as claude reports it
    agent_kind: Option<String>,
}

impl SubCall {
    /// Its `tool_result` comes at once; only a `task_notification` says it ended.
    fn outlives_its_call(&self) -> bool {
        self.background || self.kind == "continued"
    }

    fn end(&mut self, how: &'static str, secs: Option<f64>) {
        self.ended = Some(now_short());
        self.secs = secs.unwrap_or_else(|| self.t0.elapsed().as_secs_f64());
        self.how = how;
    }

    fn shown_model(&self) -> String {
        self.version.as_deref().map_or_else(|| self.model.clone(), models::display)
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
    /// The first call of the agent a continued one resumes.
    fn first_call(&self, s: &SubCall) -> Option<&SubCall> {
        let task = s.task_id.as_ref()?;
        self.subs.iter().find(|f| f.kind != "continued" && f.task_id.as_ref() == Some(task))
    }

    fn label(&self, s: &SubCall) -> String {
        let effort = &self.effort;
        if s.kind != "continued" {
            return format!("{}({}, {effort})", s.kind, s.shown_model());
        }
        let ran = s.version.as_deref().zip(self.kind_of(s));
        let ran = ran.map(|(v, kind)| format!("{kind}({}, {effort}) ", models::display(v))).unwrap_or_default();
        format!("{ran}agent {} continued", s.model)
    }

    /// The agent type of a call; a continued one's is its first call's, or what claude reports.
    fn kind_of<'a>(&'a self, s: &'a SubCall) -> Option<&'a str> {
        if s.kind != "continued" {
            return Some(&s.kind);
        }
        self.first_call(s).map(|f| f.kind.as_str()).or(s.agent_kind.as_deref())
    }

    /// Notes what call `i` runs on in `ran`: a worker's version per subtask, the last reviewer.
    fn record(&mut self, i: usize) {
        let s = &self.subs[i];
        let Some(kind) = self.kind_of(s).map(String::from) else { return };
        let first = if s.kind == "continued" { self.first_call(s) } else { Some(s) };
        let sub_id = s.sub_id.clone().or_else(|| first.and_then(|f| f.sub_id.clone()));
        // of parallel ones, the one started last stands, whichever reports last
        let superseded =
            self.subs[i + 1..].iter().any(|n| self.kind_of(n) == Some(kind.as_str()) && (kind != "worker" || n.sub_id == sub_id));
        if superseded {
            return;
        }
        match kind.as_str() {
            "worker" => {
                let Some(sub) = sub_id else { return };
                match &s.version {
                    Some(v) => self.ran.workers.insert(sub, v.clone()),
                    None => self.ran.workers.remove(&sub),
                };
            }
            "reviewer" => {
                // an alias tells nothing when the call named no model
                let asked = first.map(|f| f.model.clone()).filter(|m| m != "default");
                let model = s.version.clone().or(asked);
                self.ran.reviewer = model.map(|model| Reviewer { on: sub_id, model });
            }
            _ => {}
        }
    }

    /// claude reported `id` for the subagent whose first call is `parent`: its running call `i`.
    fn saw_version(&mut self, parent: &str, i: Option<usize>, id: &str) {
        if let Some(a) = self.agents.get_mut(parent) {
            a.version = Some(models::keep_suffix(a.version.as_deref(), id));
        }
        if let Some(i) = i {
            let id = models::keep_suffix(self.subs[i].version.as_deref(), id);
            if self.subs[i].version.as_ref() != Some(&id) {
                self.subs[i].version = Some(id);
                self.record(i);
            }
        }
    }

    /// Start/end lines for the subagents of this run, in time order, capped.
    pub(super) fn history_lines(&self) -> Vec<String> {
        let mut ev: Vec<(&str, usize, String)> = vec![]; // (time, order, text)
        for (i, s) in self.subs.iter().enumerate() {
            let l = self.label(s);
            let on = s.sub_id.as_ref().map(|x| format!(" {x}")).unwrap_or_default();
            let started_on = if on.is_empty() { String::new() } else { format!(" on{on}") };
            ev.push((&s.started, i * 2, format!("{l} started{started_on}")));
            if let Some(e) = &s.ended {
                // a backgrounded one may report no events of its own: no false "0 turns"
                let turns = if s.turns > 0 || !s.outlives_its_call() { format!("{} turns, ", s.turns) } else { String::new() };
                ev.push((e, i * 2 + 1, format!("{l}{on} {} ({turns}{:.1}m)", s.how, s.secs / 60.0)));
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
            let k = format!("{} {}/{}", s.kind, s.shown_model(), self.effort);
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
        let own = message_model(v);
        match v.get("parent_tool_use_id").and_then(Value::as_str) {
            Some(p) => match self.agents.get(p) {
                Some(a) => self.agent_actor(a),
                None => who("sub", own.map(models::display).as_deref(), self.acct.as_deref(), None),
            },
            None => who("lead", self.lead_model.as_deref().map(models::display).as_deref(), self.acct.as_deref(), None),
        }
    }

    fn agent_actor(&self, a: &Agent) -> String {
        who(&a.kind, a.model().as_deref(), self.acct.as_deref(), a.sub_id.as_deref())
    }

    fn task_event(&mut self, ev: TaskEvent) -> Option<(String, String)> {
        match ev {
            TaskEvent::Started { task_id, tool_use_id, kind, description, backgrounded } => {
                let i = self.subs.iter().position(|s| s.tool_id == tool_use_id)?;
                self.subs[i].task_id = Some(task_id.to_string());
                self.subs[i].background = backgrounded;
                // a continued agent is at work now: what was recorded for its subtask is old
                if self.subs[i].kind == "continued" {
                    self.subs[i].agent_kind = Some(kind.to_string());
                    // first called in an earlier run: its description still names the subtask
                    if self.subs[i].sub_id.is_none() && self.first_call(&self.subs[i]).is_none() {
                        self.subs[i].sub_id = find_sub_id(description);
                    }
                    self.record(i);
                }
                None
            }
            TaskEvent::Ended { task_id, status, duration_ms } => {
                let same = |s: &SubCall| s.task_id.as_deref() == Some(task_id);
                let i = self.subs.iter().rposition(|s| same(s) && s.background && s.ended.is_none())?;
                let how = match status {
                    "stopped" | "killed" => "stopped",
                    "failed" => "failed",
                    _ => "finished",
                };
                self.subs[i].end(how, duration_ms.map(|ms| ms as f64 / 1000.0));
                // a continued agent goes by the name of its first call
                let who = self.subs.iter().find(|s| same(s) && self.agents.contains_key(&s.tool_id));
                let who = who.and_then(|s| self.agents.get(&s.tool_id));
                let who = who.or_else(|| self.agents.values().find(|a| a.agent_id.as_deref() == Some(task_id)));
                let who = who.map(|a| self.agent_actor(a));
                Some((who.unwrap_or_else(|| self.label(&self.subs[i])), format!("← {how}")))
            }
        }
    }

    /// A turn of the subagent whose first call is `parent`: it counts for its latest running call.
    fn count_turn(&mut self, parent: &str) -> Option<usize> {
        let first = self.subs.iter().position(|s| s.tool_id == parent);
        let task = match first {
            Some(i) => self.subs[i].task_id.clone(),
            None => self.agents.get(parent).and_then(|a| a.agent_id.clone()),
        };
        let latest = task.and_then(|t| self.subs.iter().rposition(|s| s.task_id.as_ref() == Some(&t) && s.ended.is_none()));
        let i = latest.or(first)?;
        self.subs[i].turns += 1;
        Some(i)
    }

    /// An event of a subagent whose first call is not in this run (continued from an earlier one):
    /// it names the agent itself.
    fn meet(&mut self, v: &Value) {
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        let (Some(parent), Some(kind)) = (text("parent_tool_use_id"), text("subagent_type")) else { return };
        if self.agents.contains_key(parent) {
            return;
        }
        let agent_id = text("agent_id").map(String::from);
        let call = agent_id.as_ref().and_then(|t| self.subs.iter().rfind(|s| s.task_id.as_ref() == Some(t)));
        let agent = Agent {
            kind: kind.trim_start_matches("tf-").to_string(),
            requested: String::new(),
            sub_id: call.and_then(|s| s.sub_id.clone()),
            version: None,
            agent_id,
        };
        self.agents.insert(parent.to_string(), agent);
    }

    /// The lead reported `id` (`init`, or one of its messages).
    fn saw_lead(&mut self, id: &str) {
        let id = models::keep_suffix(self.lead_init.as_deref(), id);
        self.ran.lead = Some(id.clone());
        self.lead_model = Some(id);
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
                let model = v.get("model").and_then(Value::as_str).filter(|m| !m.is_empty());
                let before = self.lead_model.clone();
                if let Some(m) = model {
                    self.lead_init = Some(m.to_string());
                    self.saw_lead(m);
                }
                self.inits += 1;
                if self.inits > 1 {
                    // the lead's session continues, e.g. after background subagents finished
                    let switched = self.lead_model.as_deref().filter(|m| before.as_deref() != Some(*m));
                    let on = switched.map(|m| format!(" · {}", models::display(m))).unwrap_or_default();
                    out.push(("tf".into(), format!("lead continues{on}")));
                    return out;
                }
                out.push(("tf".into(), format!("session start · {}", models::display(model.unwrap_or("?")))));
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
            "system" => out.extend(super::tasks::parse(v).and_then(|e| self.task_event(e))),
            "assistant" => {
                self.meet(v);
                if let Some(p) = v.get("parent_tool_use_id").and_then(Value::as_str) {
                    let i = self.count_turn(p);
                    if let Some(m) = message_model(v) {
                        self.saw_version(p, i, m);
                    }
                } else if let Some(m) = message_model(v) {
                    self.saw_lead(m);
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
                                let sub_id = find_sub_id(prompt).or_else(|| find_sub_id(desc));
                                let called = who(short, (!m.is_empty()).then_some(m), None, sub_id.as_deref());
                                if let Some(id) = c.get("id").and_then(Value::as_str) {
                                    let agent = Agent {
                                        kind: short.to_string(),
                                        requested: m.to_string(),
                                        sub_id: sub_id.clone(),
                                        version: None,
                                        agent_id: None,
                                    };
                                    self.agents.insert(id.to_string(), agent);
                                    if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                                        self.subs.push(SubCall {
                                            tool_id: id.to_string(),
                                            kind: short.to_string(),
                                            model: if m.is_empty() { self.default_model.clone() } else { m.to_string() },
                                            version: None,
                                            sub_id,
                                            started: now_short(),
                                            ended: None,
                                            t0: std::time::Instant::now(),
                                            secs: 0.0,
                                            turns: 0,
                                            how: "",
                                            task_id: None,
                                            background: false,
                                            agent_kind: None,
                                        });
                                        self.record(self.subs.len() - 1);
                                    }
                                }
                                out.push((actor.clone(), format!("→ {called}: {}", one_line(desc, 300))));
                            } else if name == "SendMessage" && v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                                // continues an earlier subagent: counted apart from fresh spawns
                                if let Some(id) = c.get("id").and_then(Value::as_str) {
                                    let to = input.get("to").and_then(Value::as_str).unwrap_or("?");
                                    let msg = input.get("message").and_then(Value::as_str).unwrap_or("");
                                    self.subs.push(SubCall {
                                        tool_id: id.to_string(),
                                        kind: "continued".into(),
                                        model: to.to_string(),
                                        version: None,
                                        sub_id: find_sub_id(msg),
                                        started: now_short(),
                                        ended: None,
                                        t0: std::time::Instant::now(),
                                        secs: 0.0,
                                        turns: 0,
                                        how: "",
                                        task_id: None,
                                        background: false,
                                        agent_kind: None,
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
                self.meet(v);
                let actor = self.actor(v);
                // the Agent result names the model; a background one before any of its messages
                if let Some(m) = v.pointer("/tool_use_result/resolvedModel").and_then(Value::as_str).filter(|m| !m.is_empty()) {
                    let results = v.pointer("/message/content").and_then(Value::as_array).into_iter().flatten();
                    for tid in results.filter_map(|c| c.get("tool_use_id").and_then(Value::as_str)) {
                        let i = self.subs.iter().position(|s| s.tool_id == tid);
                        self.saw_version(tid, i, m);
                    }
                }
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
                        let failed = c.get("is_error").and_then(Value::as_bool) == Some(true)
                            || v.pointer("/tool_use_result/success").and_then(Value::as_bool) == Some(false);
                        // a SendMessage that resumed nothing (no `task_started` before its result) only queued a
                        // message for a running agent, whose own record already covers it
                        if v.pointer("/tool_use_result/success").and_then(Value::as_bool) == Some(true) {
                            self.subs.retain(|s| !(s.tool_id == tid && s.kind == "continued" && s.task_id.is_none()));
                        }
                        if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                            if let Some(sc) = self.subs.iter_mut().find(|s| s.tool_id == tid && s.ended.is_none()) {
                                if failed || !sc.outlives_its_call() {
                                    sc.end(if failed { "failed" } else { "finished" }, None);
                                }
                            }
                        }
                        let running = !failed && self.subs.iter().any(|s| s.tool_id == tid && s.outlives_its_call());
                        if let Some(who) = self.agents.get(tid).filter(|_| !running) {
                            if v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                                out.push((self.agent_actor(who), "← finished".into()));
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
mod version_tests {
    use super::*;
    use serde_json::json;

    fn init(model: &str) -> Value {
        json!({"type":"system","subtype":"init","model":model})
    }
    fn says(parent: Option<&str>, model: &str, content: Value) -> Value {
        json!({"type":"assistant","parent_tool_use_id":parent,"message":{"model":model,"content":[content]}})
    }
    fn text(parent: Option<&str>, model: &str) -> Value {
        says(parent, model, json!({"type":"text","text":"x"}))
    }
    fn agent(id: &str, ty: &str, model: &str, sub: &str) -> Value {
        says(
            None,
            "claude-opus-5",
            json!({"type":"tool_use","id":id,"name":"Agent","input":{"subagent_type":ty,"model":model,"prompt":sub}}),
        )
    }
    fn started(task: &str, id: &str) -> Value {
        json!({"type":"system","subtype":"task_started","task_id":task,"tool_use_id":id,"task_type":"local_agent"})
    }
    fn result(id: &str, resolved: Option<&str>) -> Value {
        let mut v = json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":id}]}});
        if let Some(m) = resolved {
            v["tool_use_result"] = json!({"resolvedModel":m,"agentId":"ag"});
        }
        v
    }
    fn actors(f: &mut Formatter, v: Value) -> Vec<String> {
        f.event(&v).into_iter().map(|e| e.0).collect()
    }
    fn fmt() -> Formatter {
        Formatter { effort: "low".into(), default_model: "sonnet".into(), ..Formatter::default() }
    }

    #[test]
    fn every_actor_history_and_record_carry_the_reported_version() {
        let mut f = fmt();
        assert_eq!(f.event(&init("claude-opus-5[1m]"))[0].1, "session start · Opus 5 [1m]");
        assert_eq!(actors(&mut f, agent("w", "tf-worker", "sonnet", "T-1.1")), ["lead(Opus 5 [1m])"]);
        assert!(f.ran.workers.is_empty());
        f.event(&started("ag", "w"));
        assert_eq!(actors(&mut f, text(Some("w"), "claude-sonnet-5-6")), ["worker(Sonnet 5.6) T-1.1"]);
        assert_eq!(actors(&mut f, result("w", None)), ["worker(Sonnet 5.6) T-1.1"]);
        f.event(&agent("r", "tf-reviewer", "haiku", "review T-1.1"));
        assert_eq!(f.ran.reviewer.as_ref().unwrap().model, "haiku", "the alias until a version is reported");
        assert_eq!(actors(&mut f, text(Some("r"), "claude-haiku-4-5-20251001")), ["reviewer(Haiku 4.5) T-1.1"]);
        f.event(&result("r", None));
        f.event(&agent("e", "Explore", "", "look"));
        assert_eq!(actors(&mut f, text(Some("e"), "<synthetic>")), ["Explore"]);
        assert_eq!(actors(&mut f, text(Some("e"), "other-model")), ["Explore(other-model)"]);
        f.event(&result("e", None));

        // continued with SendMessage: the events keep the first call's id, the version is the new one
        f.event(&says(
            None,
            "claude-sonnet-5-6",
            json!({"type":"tool_use","id":"m","name":"SendMessage","input":{"to":"ag","message":"do T-1.2"}}),
        ));
        f.ran.workers.insert("T-1.2".into(), "claude-old-1".into());
        let mut again = started("ag", "m");
        again["is_backgrounded"] = json!(true);
        f.event(&again);
        assert!(!f.ran.workers.contains_key("T-1.2"), "redone: the old version is gone");
        assert_eq!(actors(&mut f, text(Some("w"), "claude-sonnet-5-7")), ["worker(Sonnet 5.7) T-1.1"]);
        f.event(&json!({"type":"system","subtype":"task_notification","task_id":"ag","status":"completed"}));

        assert_eq!(f.ran.lead.as_deref(), Some("claude-sonnet-5-6"), "a model switch: the latest, no [1m] of another model");
        assert_eq!(f.ran.workers["T-1.1"], "claude-sonnet-5-6");
        assert_eq!(f.ran.workers["T-1.2"], "claude-sonnet-5-7");
        assert_eq!(f.ran.reviewer.as_ref().unwrap().model, "claude-haiku-4-5-20251001");

        let h = f.history_lines().join("\n");
        assert!(h.contains("worker(Sonnet 5.6, low) started on T-1.1") && h.contains("worker(Sonnet 5.6, low) T-1.1 finished"), "{h}");
        assert!(h.contains("reviewer(Haiku 4.5, low) T-1.1 finished"), "{h}");
        assert!(h.contains("worker(Sonnet 5.7, low) agent ag continued T-1.2 finished"), "{h}");
        let s = f.summary_line().unwrap();
        assert!(s.contains("(worker Sonnet 5.6/low ×1, reviewer Haiku 4.5/low ×1, Explore other-model/low ×1)"), "{s}");
    }

    #[test]
    fn resolved_model_account_and_new_init() {
        let mut f = fmt();
        f.event(&json!({ ACCOUNT_KEY: "tok" }));
        f.event(&init("claude-opus-5"));
        f.event(&agent("w", "tf-worker", "sonnet", "T-1.1"));
        // a background worker: its result names the model before any of its messages
        let mut bg = started("ag", "w");
        bg["is_backgrounded"] = json!(true);
        f.event(&bg);
        f.event(&result("w", Some("claude-sonnet-5-6")));
        assert_eq!(f.ran.workers["T-1.1"], "claude-sonnet-5-6");
        let done = json!({"type":"system","subtype":"task_notification","task_id":"ag","status":"completed"});
        assert_eq!(actors(&mut f, done), ["worker(Sonnet 5.6)@tok T-1.1"]);
        assert_eq!(f.event(&init("claude-sonnet-5-6"))[0].1, "lead continues · Sonnet 5.6");
        assert_eq!(actors(&mut f, text(None, "claude-sonnet-5-6")), ["lead(Sonnet 5.6)@tok"]);
    }

    #[test]
    fn an_agent_continued_from_an_earlier_run_is_named_by_its_events() {
        let mut f = fmt();
        f.ran.workers.insert("T-1.2".into(), "claude-old-1".into());
        f.ran.reviewer = Some(Reviewer { on: None, model: "claude-old-1".into() });
        let send = |id: &str, to: &str, msg: &str| {
            says(None, "claude-opus-5", json!({"type":"tool_use","id":id,"name":"SendMessage","input":{"to":to,"message":msg}}))
        };
        let started = |task: &str, id: &str, ty: &str, desc: &str| {
            let mut v = started(task, id);
            (v["subagent_type"], v["description"], v["is_backgrounded"]) = (json!(ty), json!(desc), json!(true));
            v
        };
        let event = |parent: &str, ty: &str, agent: &str, model: &str| {
            let mut v = text(Some(parent), model);
            (v["subagent_type"], v["agent_id"]) = (json!(ty), json!(agent));
            v
        };
        f.event(&send("m1", "a1", "go on"));
        f.event(&started("a1", "m1", "tf-worker", "T-1.2 parser"));
        assert!(f.ran.workers.is_empty(), "redone: no stale version");
        f.event(&send("m2", "a2", "finish the review"));
        f.event(&started("a2", "m2", "tf-reviewer", "Review T-1"));
        assert_eq!(f.ran.reviewer, None);
        assert_eq!(actors(&mut f, event("old1", "tf-worker", "a1", "claude-sonnet-5-6")), ["worker(Sonnet 5.6) T-1.2"]);
        assert_eq!(actors(&mut f, event("old2", "tf-reviewer", "a2", "claude-haiku-4-5")), ["reviewer(Haiku 4.5)"]);
        assert_eq!(f.ran.workers["T-1.2"], "claude-sonnet-5-6");
        assert_eq!(f.ran.reviewer.as_ref().unwrap().model, "claude-haiku-4-5");
        let done = json!({"type":"system","subtype":"task_notification","task_id":"a1","status":"completed"});
        assert_eq!(actors(&mut f, done), ["worker(Sonnet 5.6) T-1.2"]);
        let h = f.history_lines().join("\n");
        assert!(h.contains("worker(Sonnet 5.6, low) agent a1 continued T-1.2 finished (1 turns,"), "{h}");
        assert!(h.contains("reviewer(Haiku 4.5, low) agent a2 continued started"), "{h}");
    }

    #[test]
    fn the_reviewer_started_last_stands() {
        let mut f = fmt();
        f.event(&agent("r1", "tf-reviewer", "opus", "T-1.1"));
        f.event(&agent("r2", "tf-reviewer", "haiku", "T-1.2"));
        f.event(&text(Some("r2"), "claude-haiku-4-5"));
        f.event(&text(Some("r1"), "claude-opus-5"));
        assert_eq!(f.ran.reviewer, Some(Reviewer { on: Some("T-1.2".into()), model: "claude-haiku-4-5".into() }));
    }

    #[test]
    fn no_version_recorded_shows_none() {
        let mut f = fmt();
        assert_eq!(actors(&mut f, json!({"type":"assistant","message":{"content":[{"type":"text","text":"x"}]}})), ["lead"]);
        f.event(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"w","name":"Agent","input":{"subagent_type":"tf-worker","prompt":"T-1.1"}}]}}));
        f.event(&result("w", None));
        assert!(f.history_lines()[0].ends_with("worker(sonnet, low) started on T-1.1"));
        assert_eq!(f.ran, Models::default());
    }
}

#[cfg(test)]
mod send_message_tests {
    use super::*;

    pub(super) fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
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
