//! The delivery phase (`delivery.after_accept`) of an accepted task.

use super::*;

/// The `after_accept` steps for a task: none if the task says `delivery: none`.
pub fn after_accept_steps(t: &Tracker, id: &str) -> Vec<String> {
    let Ok(c) = t.get(id) else { return vec![] };
    if c.front.get("delivery").as_deref() == Some("none") {
        return vec![];
    }
    t.project.card.front.get_nested_list("delivery", "after_accept")
}

/// What the lead is told in the delivery phase.
pub(super) fn delivery_prompt(t: &Tracker, id: &str) -> String {
    format!(
        "\n\nPHASE: DELIVERY. The human accepted this task, so it is Done. Your only job now is to run \
             these delivery.after_accept steps from PROJECT.md, in order: {steps}. They are commands or skills \
             from this project's environment. Record each result with `tf note {id} …`. When all steps \
             succeed, run `tf set {id} delivered=yes`. If a step fails, stop, run `tf set {id} delivered=failed`, \
             and write the exact error and the likely fix with `tf note`. Don't change the code or the status.",
        steps = after_accept_steps(t, id).join(", ")
    )
}
