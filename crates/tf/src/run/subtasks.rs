//! The subtask agents (worker, reviewer) the lead gets: their prompts.

use super::*;

pub(super) const WORKER: &str = include_str!("../../../../prompts/WORKER.md");
pub(super) const REVIEWER: &str = include_str!("../../../../prompts/REVIEWER.md");

/// A prompt from `$TASKFLOW_HOME/prompts/<name>` overrides the built-in one.
pub(super) fn prompt(name: &str, builtin: &str) -> String {
    let p = store::home().join("prompts").join(name);
    fs::read_to_string(p).unwrap_or_else(|_| builtin.to_string())
}

/// effort: low … max; empty or "default" leaves claude's own default
pub(super) fn effort(v: Option<String>) -> Option<String> {
    v.filter(|e| !e.is_empty() && e != "default")
}

/// The `--agents` definition of the worker and the reviewer for the lead.
pub(super) fn agents_json(
    pf: &tf_core::Card,
    worker_off: &crate::tools::RoleOff,
    reviewer_off: &crate::tools::RoleOff,
    worker_effort: &Option<String>,
) -> Value {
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
            "prompt": agent_prompt("WORKER.md", WORKER, worker_off),
        },
        "tf-reviewer": {
            "description": "Independently checks one taskflow subtask's result against its Acceptance; does not fix anything.",
            "prompt": agent_prompt("REVIEWER.md", REVIEWER, reviewer_off),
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
    if let Some(m) = effort(pf.front.get("worker_model")) {
        agents["tf-worker"]["model"] = json!(m);
        agents["tf-reviewer"]["model"] = json!(m);
    }
    // reviewer_model / reviewer_effort override worker_* for the reviewer; unset or "worker" = follow worker
    if let Some(m) = effort(pf.front.get("reviewer_model")).filter(|m| m != "worker") {
        agents["tf-reviewer"]["model"] = json!(m);
    }
    if let Some(e) = worker_effort {
        agents["tf-worker"]["effort"] = json!(e);
        agents["tf-reviewer"]["effort"] = json!(e);
    }
    if let Some(e) = effort(pf.front.get("reviewer_effort")).filter(|e| e != "worker") {
        agents["tf-reviewer"]["effort"] = json!(e);
    }
    agents
}
