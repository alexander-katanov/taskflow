//! Auto model + effort selection for leads: the project's matrix `risk → model / effort`
//! (PROJECT.md `lead_model_auto: on`, keys `auto_<risk>_model` / `auto_<risk>_effort`).
use tf_core::front::Front;

pub const RISKS: &[&str] = &["low", "medium", "high"];
/// Model choices of a matrix cell: `default` means the project's `lead_model`.
pub const CELL_MODELS: &[&str] = &["default", "haiku", "sonnet", "opus"];

/// Built-in value of a matrix cell, for the keys `auto_<risk>_model` / `auto_<risk>_effort`.
pub fn cell_default(key: &str) -> Option<&'static str> {
    Some(match key {
        "auto_low_model" | "auto_medium_model" => "sonnet",
        "auto_high_model" => "opus",
        "auto_low_effort" => "low",
        "auto_medium_effort" | "auto_high_effort" => "medium",
        _ => return None,
    })
}

pub fn is_on(project: &Front) -> bool {
    project.get("lead_model_auto").as_deref() == Some("on")
}

fn real(v: Option<String>) -> Option<String> {
    v.filter(|e| !e.is_empty() && e != "default")
}

/// What a lead run uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub model: String,
    pub effort: Option<String>,
    /// model or effort came from the matrix
    pub auto: bool,
}

impl Pick {
    /// `opus / medium (auto)`
    pub fn label(&self) -> String {
        format!("{} / {}{}", self.model, self.effort.as_deref().unwrap_or("default"), if self.auto { " (auto)" } else { "" })
    }
    /// `opus/medium`, as stored in `lead_using`
    pub fn key(&self) -> String {
        format!("{}/{}", self.model, self.effort.as_deref().unwrap_or("default"))
    }
}

/// Picks the lead's model and effort. Order: `cli_model` (tf run --model) / explicit model or effort
/// pinned on the task (`lead_*_pinned`) / the matrix row of the task's risk (auto on) / the task's
/// lead_model and lead_effort (a copy of the project's at creation) / the project's.
pub fn pick(project: &Front, card: &Front, cli_model: Option<&str>) -> Pick {
    let base_model = real(card.get("lead_model")).or_else(|| real(project.get("lead_model"))).unwrap_or_else(|| "opus".into());
    let base_effort = real(card.get("lead_effort")).or_else(|| real(project.get("lead_effort")));
    let risk = card.get("risk").unwrap_or_default();
    let row = (is_on(project) && RISKS.contains(&risk.as_str())).then_some(risk);
    let cell = |part: &str| {
        let key = format!("auto_{}_{part}", row.as_deref()?);
        real(Some(project.get(&key).filter(|v| !v.is_empty()).or_else(|| cell_default(&key).map(String::from))?))
    };
    let pinned = |k: &str| card.get(k).as_deref() == Some("yes");
    let mut auto = false;
    let model = match cli_model {
        Some(m) => m.to_string(),
        None if pinned("lead_model_pinned") => base_model,
        None => match cell("model") {
            Some(m) => {
                auto = true;
                m
            }
            None => base_model,
        },
    };
    let effort = if pinned("lead_effort_pinned") {
        base_effort
    } else {
        match cell("effort") {
            Some(e) => {
                auto = true;
                Some(e)
            }
            None => base_effort,
        }
    };
    Pick { model, effort, auto }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn f(s: &str) -> Front {
        Front::from_lines(s.lines().map(String::from).collect())
    }
    #[test]
    fn off_changes_nothing() {
        let p = f("lead_model: opus\nlead_effort: high");
        let c = f("lead_model: sonnet\nrisk: high");
        let k = pick(&p, &c, None);
        assert_eq!((k.model.as_str(), k.effort.as_deref(), k.auto), ("sonnet", Some("high"), false));
    }
    #[test]
    fn matrix_by_risk() {
        let p = f("lead_model: sonnet\nlead_effort: medium\nlead_model_auto: on");
        let hi = pick(&p, &f("lead_model: sonnet\nrisk: high"), None);
        assert_eq!(hi.label(), "opus / medium (auto)");
        let lo = pick(&p, &f("lead_model: sonnet\nrisk: low"), None);
        assert_eq!(lo.label(), "sonnet / low (auto)");
        let un = pick(&p, &f("lead_model: sonnet\nrisk:"), None);
        assert_eq!(un.label(), "sonnet / medium");
    }
    #[test]
    fn pins_override_only_their_part() {
        let p = f("lead_model_auto: on\nlead_model: sonnet\nauto_high_effort: max");
        let c = f("lead_model: haiku\nlead_model_pinned: yes\nrisk: high");
        let k = pick(&p, &c, None);
        assert_eq!((k.model.as_str(), k.effort.as_deref()), ("haiku", Some("max")));
        let c = f("lead_model: sonnet\nlead_effort: low\nlead_effort_pinned: yes\nrisk: high");
        let k = pick(&p, &c, None);
        assert_eq!((k.model.as_str(), k.effort.as_deref()), ("opus", Some("low")));
        assert_eq!(pick(&p, &c, Some("haiku")).model, "haiku");
    }
}
