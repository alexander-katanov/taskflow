//! Escalation ladder: every send-back (tf reject, ToDo from Review / Needs input / Impediment)
//! moves the task's lead one step up `model:effort`. Config: `escalate` (ladder, or `off`),
//! `models_unavailable` (steps with these models are skipped) and `escalate_max_rounds`, in
//! PROJECT.md (wins when present) or `~/.taskflow/config.yml`.
use crate::{auto, ops, stats};
use anyhow::Result;
use tf_core::front::Front;
use tf_core::{Card, Tracker};

pub const DEFAULT_LADDER: &str = "sonnet:low, sonnet:high, opus:medium, opus:high";
pub const DEFAULT_MAX_ROUNDS: u32 = 4;
const MODEL_RANK: &[&str] = &["haiku", "sonnet", "opus", "fable"];
const EFFORT_RANK: &[&str] = &["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub model: String,
    pub effort: String,
}

impl Step {
    pub fn label(&self) -> String {
        format!("{}:{}", self.model, self.effort)
    }
    fn rank(&self) -> (usize, usize) {
        (MODEL_RANK.iter().position(|m| *m == self.model).unwrap_or(0), EFFORT_RANK.iter().position(|e| *e == self.effort).unwrap_or(1))
    }
}

/// `sonnet:low, opus:high` → steps; unknown models / efforts and malformed entries are dropped.
/// `off` (or empty) → None.
pub fn parse_ladder(s: &str) -> Option<Vec<Step>> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("off") {
        return None;
    }
    let steps: Vec<Step> = s
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .filter_map(|e| {
            let (m, f) = e.trim().trim_matches(|c| c == '"' || c == '\'').split_once(':')?;
            let (m, f) = (m.trim().to_lowercase(), f.trim().to_lowercase());
            (MODEL_RANK.contains(&m.as_str()) && EFFORT_RANK.contains(&f.as_str())).then_some(Step { model: m, effort: f })
        })
        .collect();
    (!steps.is_empty()).then_some(steps)
}

/// The next step above `cur` (model, effort): the first ladder step, available, strictly higher.
/// At or above the top: None (the task stays where it is; a hand-set higher model is the floor).
pub fn step_up(ladder: &[Step], unavailable: &[String], cur: &Step) -> Option<Step> {
    ladder.iter().filter(|s| !unavailable.contains(&s.model)).find(|s| s.rank() > cur.rank()).cloned()
}

fn setting(project: &Front, key: &str) -> Option<String> {
    if project.lines().iter().any(|l| l.starts_with(&format!("{key}:"))) {
        return Some(project.get(key).unwrap_or_default());
    }
    stats::config_get(key)
}

fn max_rounds(project: &Front) -> u32 {
    setting(project, "escalate_max_rounds").and_then(|v| v.trim().parse().ok()).unwrap_or(DEFAULT_MAX_ROUNDS)
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// ladder off, or not applicable
    None,
    /// back to ToDo, running at this step (changed or not)
    Step(Step),
    /// too many send-backs: the card goes to Needs input
    NeedsHuman(u32),
}

/// What the card runs at now: its model and effort, the matrix included.
fn current(project: &Front, card: &Card) -> Step {
    let p = auto::pick(project, &card.front, None);
    Step { model: p.model, effort: p.effort.filter(|e| e != "default").unwrap_or_else(|| "medium".into()) }
}

/// Counts one send-back for task `id` (already moved to ToDo) and steps its model/effort up.
/// Called by `ops::reject`; the PR watcher can call it too. Writes History.
pub fn on_send_back(t: &mut Tracker, id: &str, who: &str) -> Result<Outcome> {
    let project = t.project.card.front.clone();
    let ladder = match setting(&project, "escalate").or_else(|| Some(DEFAULT_LADDER.into())).and_then(|s| parse_ladder(&s)) {
        Some(l) => l,
        None => return Ok(Outcome::None),
    };
    let unavailable = crate::tools::parse_list(&setting(&project, "models_unavailable").unwrap_or_default());
    let c = t.get_mut(id)?;
    let round = c.front.get("send_backs").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) + 1;
    if round > max_rounds(&project) {
        c.front.set_raw("send_backs", "0");
        let n = round - 1;
        ops::hist(c, who, &format!("{n} rounds, needs a human"));
        c.append("Questions", &format!("- [{} lead] {n} rounds, needs a human", tf_core::store::now_short()));
        t.save(id)?;
        return Ok(Outcome::NeedsHuman(n));
    }
    c.front.set_raw("send_backs", &round.to_string());
    let cur = current(&project, c);
    let next = step_up(&ladder, &unavailable, &cur);
    let out = match next {
        Some(n) => {
            c.front.set("lead_model", &n.model);
            c.front.set("lead_effort", &n.effort);
            c.front.set_raw("lead_model_pinned", "yes");
            c.front.set_raw("lead_effort_pinned", "yes");
            ops::hist(c, who, &format!("round {}: {} → {}", round + 1, cur.label(), n.label()));
            n
        }
        None => {
            ops::hist(c, who, &format!("round {}: stays at {} (top of the ladder)", round + 1, cur.label()));
            cur
        }
    };
    t.save(id)?;
    Ok(Outcome::Step(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn st(m: &str, e: &str) -> Step {
        Step { model: m.into(), effort: e.into() }
    }
    fn ladder() -> Vec<Step> {
        parse_ladder(DEFAULT_LADDER).unwrap()
    }
    #[test]
    fn parses_ladder() {
        let l = parse_ladder("sonnet:low, bogus:high, opus:nope, fable:high, x").unwrap();
        assert_eq!(l, vec![st("sonnet", "low"), st("fable", "high")]);
        assert_eq!(parse_ladder("off"), None);
        assert_eq!(parse_ladder(""), None);
        assert_eq!(ladder().len(), 4);
    }
    #[test]
    fn steps_up() {
        assert_eq!(step_up(&ladder(), &[], &st("sonnet", "low")), Some(st("sonnet", "high")));
        assert_eq!(step_up(&ladder(), &[], &st("sonnet", "high")), Some(st("opus", "medium")));
        assert_eq!(step_up(&ladder(), &[], &st("sonnet", "medium")), Some(st("sonnet", "high")));
    }
    #[test]
    fn skips_unavailable() {
        let u = vec!["opus".to_string()];
        assert_eq!(step_up(&ladder(), &u, &st("sonnet", "high")), None);
        let l = parse_ladder("sonnet:low, opus:high, fable:high").unwrap();
        assert_eq!(step_up(&l, &u, &st("sonnet", "low")), Some(st("fable", "high")));
    }
    #[test]
    fn floor_and_top() {
        // a model set by hand above the ladder stays; below it starts from the first step above
        assert_eq!(step_up(&ladder(), &[], &st("fable", "high")), None);
        assert_eq!(step_up(&ladder(), &[], &st("opus", "high")), None);
        assert_eq!(step_up(&ladder(), &[], &st("opus", "low")), Some(st("opus", "medium")));
        assert_eq!(step_up(&ladder(), &[], &st("haiku", "low")), Some(st("sonnet", "low")));
    }

    use std::path::PathBuf;
    fn tracker(name: &str, card: &str, project: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-esc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        std::fs::write(
            dir.join("tasks/T-1.md"),
            format!("---\nid: T-1\ntitle: \"t\"\nstatus: review\noutcome: success\n{card}---\n\n## Questions\n\n## History\n"),
        )
        .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), &format!("---\nname: x\n{project}---\n")).unwrap();
        Tracker::load(tf_core::store::Project { name: "x".into(), dir, path: None, card: pc }).unwrap()
    }
    #[test]
    fn reject_steps_up_and_logs() {
        let mut t = tracker("up", "lead_model: sonnet\nlead_effort: low\n", "escalate: sonnet:low, sonnet:high, opus:medium\n");
        ops::reject(&mut t, "T-1", "fix", "you").unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!((c.front.get("lead_model").as_deref(), c.front.get("lead_effort").as_deref()), (Some("sonnet"), Some("high")));
        assert!(c.section("History").unwrap().contains("round 2: sonnet:low → sonnet:high"));
        assert_eq!(c.status(), "todo");
    }
    #[test]
    fn reject_skips_unavailable_and_keeps_floor() {
        let mut t = tracker(
            "skip",
            "lead_model: sonnet\nlead_effort: high\n",
            "escalate: sonnet:low, sonnet:high, opus:medium\nmodels_unavailable: opus\n",
        );
        ops::reject(&mut t, "T-1", "fix", "you").unwrap();
        assert_eq!(t.get("T-1").unwrap().front.get("lead_model").as_deref(), Some("sonnet"), "no step above");
        let mut t =
            tracker("floor", "lead_model: fable\nlead_effort: high\nlead_model_pinned: yes\n", "escalate: sonnet:low, opus:medium\n");
        ops::reject(&mut t, "T-1", "fix", "you").unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.front.get("lead_model").as_deref(), Some("fable"));
        assert!(c.section("History").unwrap().contains("stays at fable:high"));
    }
    #[test]
    fn too_many_rounds_needs_human() {
        let mut t = tracker(
            "max",
            "lead_model: sonnet\nlead_effort: low\n",
            "escalate: sonnet:low, sonnet:high, opus:medium\nescalate_max_rounds: 2\n",
        );
        for _ in 0..2 {
            ops::reject(&mut t, "T-1", "fix", "you").unwrap();
            t.get_mut("T-1").unwrap().front.set_raw("status", "review");
        }
        let m = ops::reject(&mut t, "T-1", "fix", "you").unwrap();
        assert!(m.contains("2 rounds, needs a human"), "{m}");
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "needs_input");
        assert!(c.section("Questions").unwrap().contains("2 rounds, needs a human"));
    }
    #[test]
    fn off_changes_nothing() {
        let mut t = tracker("off", "lead_model: sonnet\nlead_effort: low\n", "escalate: off\n");
        assert_eq!(ops::reject(&mut t, "T-1", "fix", "you").unwrap(), "T-1 → ToDo");
        assert_eq!(t.get("T-1").unwrap().front.get("lead_effort").as_deref(), Some("low"));
    }
}
