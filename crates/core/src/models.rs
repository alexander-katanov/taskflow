//! The model versions claude reported for a task's runs, and how an id reads.
//!
//! A version only ever comes from claude's own events: tf has no table of aliases. The ids are kept
//! as reported in `runs/<T-N>/models.json` (written by the run); everything that shows one formats
//! it with [`display`].

use crate::cache::Stamp;
use crate::store;
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const FILE: &str = "models.json";

/// `claude-sonnet-5-6` → `Sonnet 5.6`, date suffix dropped, a `[1m]`-like suffix kept. Aliases and
/// ids of any other shape are returned unchanged.
pub fn display(id: &str) -> String {
    pretty(id).unwrap_or_else(|| id.to_string())
}

fn pretty(id: &str) -> Option<String> {
    let (base, suffix) = split_suffix(id);
    let mut parts: Vec<&str> = base.strip_prefix("claude-")?.split('-').collect();
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| n.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if parts.last().is_some_and(|p| digits(p, 8..=8)) {
        parts.pop();
    }
    let (family, version) = parts.split_first()?;
    let ok = !family.is_empty()
        && family.bytes().all(|b| b.is_ascii_lowercase())
        && (1..=2).contains(&version.len())
        && version.iter().all(|v| digits(v, 1..=2));
    if !ok {
        return None;
    }
    let (first, rest) = family.split_at(1);
    let tail = if suffix.is_empty() { String::new() } else { format!(" {suffix}") };
    Some(format!("{}{rest} {}{tail}", first.to_ascii_uppercase(), version.join(".")))
}

/// `name[1m]` → `("name", "[1m]")`.
fn split_suffix(id: &str) -> (&str, &str) {
    match id.find('[') {
        Some(i) if id.ends_with(']') => id.split_at(i),
        _ => (id, ""),
    }
}

/// The newly reported `id`, with the `[…]` suffix of an earlier report of the same model: claude
/// names it in `init` (or the Agent result) but not in every message.
pub fn keep_suffix(earlier: Option<&str>, id: &str) -> String {
    let earlier = earlier.unwrap_or("");
    let suffix = split_suffix(earlier).1;
    if !suffix.is_empty() && split_suffix(id).1.is_empty() && same_model(earlier, id) {
        format!("{id}{suffix}")
    } else {
        id.to_string()
    }
}

/// Whether two reports name one model: the same id but for a date or `[…]` suffix, or `earlier`
/// is a family alias (`opus`) of `id`. `claude-opus-5-1` is not `claude-opus-5`.
pub fn same_model(earlier: &str, id: &str) -> bool {
    let undated = |s: &str| {
        let base = split_suffix(s).0;
        match base.rsplit_once('-') {
            Some((head, d)) if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) => head.to_string(),
            _ => base.to_string(),
        }
    };
    let (a, b) = (undated(earlier), undated(id));
    a == b || (!a.contains('-') && b.split('-').any(|p| p == a))
}

/// The last review of a task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reviewer {
    /// the subtask it reviewed, when the call named one
    pub on: Option<String>,
    /// the reported id; the requested alias until one is reported
    pub model: String,
}

/// `runs/<T-N>/models.json`: what ran, by the latest run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Models {
    pub lead: Option<String>,
    /// subtask id → its worker
    pub workers: BTreeMap<String, String>,
    pub reviewer: Option<Reviewer>,
}

impl Models {
    /// The file in a task's runs dir; empty when it is missing or unreadable.
    pub fn load(dir: &Path) -> Models {
        fs::read_to_string(dir.join(FILE)).ok().map(|t| Models::parse(&t)).unwrap_or_default()
    }

    /// Lenient: whatever is not as expected is left out.
    pub fn parse(text: &str) -> Models {
        let v: Value = serde_json::from_str(text).unwrap_or_default();
        let text_of = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
        Models {
            lead: text_of(v.get("lead")),
            workers: v
                .get("workers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, m)| Some((k.clone(), text_of(Some(m))?)))
                .collect(),
            reviewer: v.get("reviewer").and_then(|r| Some(Reviewer { model: text_of(r.get("model"))?, on: text_of(r.get("on")) })),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let workers: Map<String, Value> = self.workers.iter().map(|(k, m)| (k.clone(), json!(m))).collect();
        let reviewer = self.reviewer.as_ref().map(|r| json!({"on": r.on, "model": r.model}));
        let v = json!({"lead": self.lead, "workers": workers, "reviewer": reviewer});
        store::write_atomic(&dir.join(FILE), &format!("{v}\n"))
    }

    /// `lead Sonnet 5.6 / medium (auto)` from the card's `lead_using`; None before a first run.
    pub fn lead_label(&self, lead_using: Option<&str>, auto: bool) -> Option<String> {
        let using = lead_using.filter(|u| !u.is_empty())?;
        let (alias, effort) = using.split_once('/').unwrap_or((using, ""));
        let model = self.lead.as_deref().map_or_else(|| alias.to_string(), display);
        let effort = if effort.is_empty() { String::new() } else { format!(" / {effort}") };
        Some(format!("lead {model}{effort}{}", if auto { " (auto)" } else { "" }))
    }

    /// The version that worked on a subtask, else its alias.
    pub fn worker(&self, subtask: &str, alias: &str) -> String {
        self.workers.get(subtask).map_or_else(|| alias.to_string(), |m| display(m))
    }

    /// `Sonnet 5.6 (T-1.1)`
    pub fn reviewer_label(&self) -> Option<String> {
        let r = self.reviewer.as_ref()?;
        let on = r.on.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
        Some(format!("{}{on}", display(&r.model)))
    }
}

/// The last file read, for a reader that asks again and again (the TUI's card view): read again
/// only when its metadata changed.
#[derive(Default)]
pub struct ModelsCache {
    last: Option<(PathBuf, Stamp, Models)>,
    reads: u64,
}

impl ModelsCache {
    pub fn get(&mut self, dir: &Path) -> Models {
        let path = dir.join(FILE);
        let Ok(meta) = fs::metadata(&path) else {
            self.last = None;
            return Models::default();
        };
        let stamp = Stamp::of(&meta);
        if let Some((p, s, m)) = &self.last {
            if *p == path && *s == stamp {
                return m.clone();
            }
        }
        self.reads += 1;
        let m = Models::load(dir);
        self.last = Some((path, stamp, m.clone()));
        m
    }

    /// How many times a file was read so far.
    pub fn reads(&self) -> u64 {
        self.reads
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_read_as_names() {
        for (id, want) in [
            ("claude-sonnet-5-6", "Sonnet 5.6"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-opus-5", "Opus 5"),
            ("claude-sonnet-4-20250514", "Sonnet 4"),
            ("claude-opus-5-1[1m]", "Opus 5.1 [1m]"),
            ("sonnet", "sonnet"),
            ("opus[1m]", "opus[1m]"),
            ("claude-3-5-sonnet-20241022", "claude-3-5-sonnet-20241022"),
            ("us.anthropic.claude-sonnet-5-6-v1:0", "us.anthropic.claude-sonnet-5-6-v1:0"),
            ("claude-sonnet-latest", "claude-sonnet-latest"),
            ("other-model", "other-model"),
            ("", ""),
        ] {
            assert_eq!(display(id), want, "{id}");
        }
    }

    #[test]
    fn suffix_stays_on_the_same_model_only() {
        assert_eq!(keep_suffix(Some("claude-opus-5[1m]"), "claude-opus-5"), "claude-opus-5[1m]");
        assert_eq!(keep_suffix(Some("opus[1m]"), "claude-opus-5"), "claude-opus-5[1m]");
        assert_eq!(keep_suffix(Some("claude-opus-5[1m]"), "claude-sonnet-5-6"), "claude-sonnet-5-6");
        assert_eq!(keep_suffix(None, "claude-opus-5"), "claude-opus-5");
        assert_eq!(keep_suffix(Some("claude-opus-5[1m]"), "claude-opus-5-1"), "claude-opus-5-1");
        assert!(same_model("claude-haiku-4-5", "claude-haiku-4-5-20251001"));
        assert!(!same_model("claude-opus-5-1", "claude-opus-5"));
    }

    #[test]
    fn file_roundtrip_broken_files_and_labels() {
        let dir = std::env::temp_dir().join(format!("tf-models-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cache = ModelsCache::default();
        assert_eq!(cache.get(&dir), Models::default());
        let m = Models {
            lead: Some("claude-opus-5".into()),
            workers: [("T-1.1".to_string(), "claude-sonnet-5-6".to_string())].into(),
            reviewer: Some(Reviewer { on: Some("T-1.1".into()), model: "claude-haiku-4-5-20251001".into() }),
        };
        m.save(&dir).unwrap();
        assert_eq!(cache.get(&dir), m);
        assert_eq!(cache.get(&dir), m);
        assert_eq!(cache.reads(), 1, "an unchanged file is not read again");
        assert_eq!(m.lead_label(Some("opus/medium"), true).unwrap(), "lead Opus 5 / medium (auto)");
        assert_eq!(Models::default().lead_label(Some("opus/medium"), false).unwrap(), "lead opus / medium");
        assert_eq!(m.lead_label(Some(""), false), None);
        assert_eq!((m.worker("T-1.1", "sonnet"), m.worker("T-1.2", "sonnet")), ("Sonnet 5.6".into(), "sonnet".into()));
        assert_eq!(m.reviewer_label().unwrap(), "Haiku 4.5 (T-1.1)");
        for broken in ["", "{", "[1]", r#"{"lead":3,"workers":"x","reviewer":{}}"#] {
            fs::write(dir.join(FILE), broken).unwrap();
            assert_eq!(cache.get(&dir), Models::default(), "{broken}");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
