//! claude's background tasks: the `task_started` / `task_notification` stream-json events and the
//! stderr line it prints when it stops them.

use serde_json::Value;

pub(super) enum TaskEvent<'a> {
    /// A subagent of the lead started, or was continued with `SendMessage` (same `task_id`).
    Started { task_id: &'a str, tool_use_id: &'a str, kind: &'a str, description: &'a str, backgrounded: bool },
    /// Any task ended (shell tasks too): callers look up the ids they know.
    Ended { task_id: &'a str, status: &'a str, duration_ms: Option<u64> },
}

pub(super) fn parse(v: &Value) -> Option<TaskEvent<'_>> {
    if v.get("type")?.as_str()? != "system" {
        return None;
    }
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    match text("subtype")? {
        "task_started" if text("task_type") == Some("local_agent") && !flag("owned_by_subagent") => Some(TaskEvent::Started {
            task_id: text("task_id")?,
            tool_use_id: text("tool_use_id")?,
            kind: text("subagent_type").unwrap_or("agent").trim_start_matches("tf-"),
            description: text("description").unwrap_or(""),
            backgrounded: flag("is_backgrounded"),
        }),
        "task_notification" => Some(TaskEvent::Ended {
            task_id: text("task_id")?,
            status: text("status").unwrap_or("completed"),
            duration_ms: v.pointer("/usage/duration_ms").and_then(Value::as_u64),
        }),
        _ => None,
    }
}

/// `(limit, list)` of claude's "Background tasks still running … stopping them" stderr line.
pub(super) fn stopped_line(line: &str) -> Option<(&str, &str)> {
    let rest = line.split_once("Background tasks still running ")?.1;
    let (limit, rest) = rest.split_once(" after the last turn (")?;
    Some((limit, &rest[..rest.rfind("); stopping them")?]))
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    }
    fn agent(id: &str) -> Value {
        call(id, "Agent", json!({"subagent_type":"tf-worker","description":"T-2.1 build parser","prompt":"do T-2.1"}))
    }
    fn send(id: &str, to: &str) -> Value {
        call(id, "SendMessage", json!({"to":to,"message":"fix T-2.1"}))
    }
    fn started(task: &str, id: &str, bg: bool) -> Value {
        json!({"type":"system","subtype":"task_started","task_id":task,"tool_use_id":id,"task_type":"local_agent",
               "is_backgrounded":bg,"subagent_type":"tf-worker","description":"T-2.1 build parser","spawn_depth":1})
    }
    fn notified(task: &str, id: &str, status: &str, ms: Option<u64>) -> Value {
        let mut v = json!({"type":"system","subtype":"task_notification","task_id":task,"tool_use_id":id,"status":status});
        if let Some(ms) = ms {
            v["usage"] = json!({"duration_ms":ms,"tool_uses":8,"total_tokens":1});
        }
        v
    }
    fn done(id: &str) -> Value {
        json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":id}]}})
    }
    fn turn(parent: &str) -> Value {
        json!({"type":"assistant","parent_tool_use_id":parent,"message":{"content":[{"type":"text","text":"x"}]}})
    }
    fn lead_text() -> Value {
        json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"ok"}]}})
    }
    /// A fresh foreground worker that has finished.
    fn fresh(task: &str, id: &str) -> Vec<Value> {
        vec![agent(id), started(task, id, false), turn(id), notified(task, id, "completed", Some(60000)), done(id)]
    }
    fn continued(task: &str, id: &str) -> Vec<Value> {
        vec![send(id, task), started(task, id, true), done(id)]
    }

    #[test]
    fn continued_worker_is_recorded_when_its_notification_arrives() {
        let mut f = Formatter { effort: "high".into(), default_model: "sonnet".into(), ..Formatter::default() };
        for e in fresh("ab1", "a1").into_iter().chain(fresh("ab2", "a2")) {
            f.event(&e);
        }
        let l = f.history_lines();
        assert!(l.iter().filter(|x| x.contains("worker(sonnet, high) T-2.1 finished (1 turns,")).count() == 2, "{l:?}");

        let mut log = vec![];
        for e in continued("ab1", "m1").into_iter().chain(continued("ab2", "m2")) {
            log.extend(f.event(&e));
        }
        assert!(!log.iter().any(|x| x.1.starts_with('←')), "{log:?}");
        assert!(!f.history_lines().iter().any(|x| x.contains("continued T-2.1 finished")));
        // events of a continued agent carry the original Agent call's id
        f.event(&turn("a1"));
        f.event(&turn("a1"));
        let out = f.event(&notified("ab1", "m1", "completed", Some(24000)));
        assert_eq!(out, vec![("worker T-2.1".to_string(), "← finished".to_string())]);
        let out = f.event(&notified("ab2", "m2", "stopped", None));
        assert_eq!(out[0].1, "← stopped");
        let l = f.history_lines();
        assert!(l.iter().any(|x| x.ends_with("agent ab1 continued T-2.1 finished (2 turns, 0.4m)")), "{l:?}");
        assert!(l.iter().any(|x| x.ends_with("agent ab2 continued T-2.1 stopped (0.0m)")), "{l:?}");
        assert!(!l.iter().any(|x| x.contains("0 turns")), "{l:?}");
    }

    #[test]
    fn message_to_a_running_agent_and_a_refused_one() {
        let mut f = Formatter::default();
        f.event(&send("m1", "ab1"));
        let mut queued = done("m1");
        queued["tool_use_result"] = json!({"success":true,"message":"Message queued for delivery to ab1 at its next tool round."});
        f.event(&queued);
        assert!(f.history_lines().is_empty() && f.summary_line().is_none(), "queued only: no record of its own");
        f.event(&send("m2", "ab2"));
        let mut refused = done("m2");
        refused["tool_use_result"] = json!({"success":false});
        f.event(&refused);
        let l = f.history_lines();
        assert!(l.iter().any(|x| x.contains("agent ab2 continued T-2.1 failed (")), "{l:?}");
    }

    #[test]
    fn phase_line_waits_for_both_continued_workers() {
        let mut s = Steps::default();
        for e in continued("ab1", "m1").into_iter().chain(continued("ab2", "m2")) {
            s.event(&e);
        }
        s.event(&lead_text());
        let (detail, since) = s.current();
        assert_eq!(detail, "waiting for subagent worker ×2");
        let now = crate::phase::now();
        let ph = crate::phase::Phase {
            phase: crate::phase::RUNNING.into(),
            detail,
            since: now - 3000,
            pid: std::process::id(),
            updated: now,
            step_since: since,
        };
        let v = crate::phase::view_of(Some(ph), true, false, false, true, now + 5).unwrap();
        assert!(v.long.contains("waiting for subagent worker ×2") && !v.long.contains("no progress"), "{}", v.long);
        s.event(&notified("ab1", "m1", "completed", Some(1)));
        assert_eq!(s.current().0, "waiting for subagent worker");
        s.event(&agent("a3"));
        assert_eq!(s.current().0, "waiting for subagent worker ×2");
        s.event(&done("a3"));
        s.event(&notified("ab2", "m2", "stopped", None));
        assert_eq!(s.current().0, "thinking");
    }

    #[test]
    fn safe_only_after_every_continued_worker_reported() {
        let mut sp = SafePoints::default();
        for e in continued("ab1", "m1").into_iter().chain(continued("ab2", "m2")) {
            sp.event(&e);
        }
        sp.event(&lead_text());
        sp.event(&json!({"type":"result"}));
        sp.event(&json!({"type":"result"}));
        assert!(!sp.is_safe());
        sp.event(&notified("ab1", "m1", "completed", Some(1)));
        sp.event(&lead_text());
        assert!(!sp.is_safe(), "the second one still runs");
        sp.event(&notified("ab2", "m2", "completed", Some(1)));
        assert!(!sp.is_safe(), "its report is due");
        sp.event(&turn("a2"));
        assert!(!sp.is_safe());
        sp.event(&lead_text());
        assert!(sp.is_safe());
        // shell tasks and foreground workers do not hold the run
        sp.event(&notified("sh1", "b1", "completed", None));
        assert!(sp.is_safe());
    }

    #[test]
    fn stderr_line() {
        let l = "Background tasks still running 10m after the last turn (subagent \"a\", subagent \"b (x)\"); stopping them. Set CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS=0 to wait indefinitely.";
        assert_eq!(super::stopped_line(l), Some(("10m", "subagent \"a\", subagent \"b (x)\"")));
        assert_eq!(super::stopped_line("some other warning"), None);
    }
}
