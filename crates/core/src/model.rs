//! Statuses and transitions.

pub const TASK_STATUSES: &[&str] =
    &["backlog", "todo", "in_progress", "needs_input", "impediment", "review", "done", "failed", "cancelled"];
pub const SUB_STATUSES: &[&str] = &["todo", "doing", "done", "failed", "cancelled"];

/// Statuses where a task waits for the human.
pub const ATTENTION: &[&str] = &["needs_input", "impediment", "review"];

pub fn label(status: &str) -> &'static str {
    match status {
        "backlog" => "Backlog",
        "todo" => "ToDo",
        "in_progress" => "In Progress",
        "needs_input" => "Needs input",
        "impediment" => "Impediment",
        "review" => "Review",
        "done" => "Done",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        "doing" => "Doing",
        _ => "?",
    }
}

pub fn icon(status: &str) -> &'static str {
    match status {
        "needs_input" => "?",
        "impediment" => "⚠",
        "review" => "◆",
        "done" => "✓",
        "failed" => "✗",
        "cancelled" => "✕",
        "in_progress" | "doing" => "▶",
        "todo" => "·",
        "backlog" => "○",
        _ => " ",
    }
}

/// Allowed task (not subtask) transitions. `--force` in the CLI bypasses the check.
pub fn task_transition_ok(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("backlog", "todo")
            | ("todo", "backlog")
            | ("todo", "in_progress")
            | ("in_progress", "needs_input")
            | ("in_progress", "impediment")
            | ("in_progress", "review")
            | ("in_progress", "todo")
            | ("in_progress", "backlog")
            | ("needs_input", "backlog")
            | ("impediment", "backlog")
            | ("needs_input", "in_progress")
            | ("needs_input", "todo")
            | ("impediment", "in_progress")
            | ("impediment", "todo")
            | ("review", "done")
            | ("review", "failed")
            // close without doing it (tf close); not from In Progress: pause the lead first
            | ("backlog", "cancelled")
            | ("todo", "cancelled")
            | ("needs_input", "cancelled")
            | ("impediment", "cancelled")
            | ("review", "cancelled")
            | ("cancelled", "todo")
            | ("cancelled", "backlog")
            | ("review", "todo")
            // reopen a closed task (tf reopen)
            | ("done", "review")
            | ("done", "todo")
            | ("done", "backlog")
            | ("failed", "review")
            | ("failed", "todo")
            | ("failed", "backlog")
    )
}

/// Moves the dispatcher / lead runs make by themselves: the table above, plus "stuck → Impediment"
/// from any open status (a failed run, a dead lead), which `tf mv` only allows with `--force`.
pub fn auto_transition_ok(from: &str, to: &str) -> bool {
    task_transition_ok(from, to) || (to == "impediment" && matches!(from, "todo" | "in_progress" | "needs_input" | "review"))
}

pub fn is_sub_id(id: &str) -> bool {
    id.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_moves() {
        assert!(auto_transition_ok("todo", "in_progress"));
        assert!(auto_transition_ok("in_progress", "backlog"));
        assert!(auto_transition_ok("todo", "impediment"));
        assert!(!auto_transition_ok("done", "impediment"));
        assert!(!auto_transition_ok("backlog", "in_progress"));
    }

    #[test]
    fn pause_transitions() {
        for from in ["todo", "in_progress", "needs_input", "impediment"] {
            assert!(task_transition_ok(from, "backlog"), "{from}");
        }
        assert!(!task_transition_ok("review", "backlog"));
    }

    #[test]
    fn closed_tasks_can_be_reopened() {
        for from in ["done", "failed"] {
            for to in ["review", "todo", "backlog"] {
                assert!(task_transition_ok(from, to), "{from} → {to}");
            }
            assert!(!task_transition_ok(from, "in_progress"), "{from}");
        }
        for to in ["todo", "backlog"] {
            assert!(task_transition_ok("cancelled", to));
        }
        assert!(!task_transition_ok("cancelled", "review"));
    }

    #[test]
    fn cancel_from_everywhere_but_in_progress() {
        for from in ["backlog", "todo", "needs_input", "impediment", "review"] {
            assert!(task_transition_ok(from, "cancelled"), "{from}");
        }
        assert!(!task_transition_ok("in_progress", "cancelled"));
    }
}
