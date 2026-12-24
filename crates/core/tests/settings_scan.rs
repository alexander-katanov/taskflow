//! Every key the sources read from PROJECT.md or config.yml is in the settings table.

use std::path::Path;

/// Keys of task cards, not settings.
const CARD_ONLY: &[&str] = &[
    "id",
    "title",
    "status",
    "parent",
    "blocked_by",
    "risk",
    "outcome",
    "found_in",
    "base",
    "model",
    "attempts",
    "created",
    "created_by",
    "delivery",
    "delivered",
    "unarchived",
    "handoff",
    "handoff_why",
    "lead_account",
    "lead_browser",
    "lead_model_pinned",
    "lead_effort_pinned",
    "lead_session",
    "lead_using",
    "lead_using_auto",
    "model_switch",
    "prep",
    "send_backs",
];

/// Calls whose first string literal is a key.
const CALLS: &[&str] = &[
    "front.get(\"",
    "front.get_list(\"",
    "project.get(\"",
    "f.get(\"",
    "config_get(\"",
    "cfg_get(cfg, \"",
    "config_value(config, \"",
    "config_value(&text, \"",
    "setting(&project, \"",
    "setting(project, \"",
];
const NESTED: &[&str] = &["get_nested(\"", "get_nested_list(\""];

fn scan(dir: &Path, found: &mut Vec<(String, String)>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            scan(&p, found);
            continue;
        }
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        // test code and the Front parser's own examples
        if !name.ends_with(".rs") || name.contains("test") || name == "front.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let text = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
        for call in CALLS {
            for part in text.split(call).skip(1) {
                found.push((part.split('"').next().unwrap().to_string(), name.clone()));
            }
        }
        for call in NESTED {
            for part in text.split(call).skip(1) {
                let q: Vec<&str> = part.splitn(4, '"').collect();
                found.push((format!("{}.{}", q[0], q[2]), name.clone()));
            }
        }
    }
}

#[test]
fn every_key_read_is_in_the_table() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    scan(&crates.join("core/src"), &mut found);
    scan(&crates.join("tf/src"), &mut found);
    for k in ["main_cmd", "copy_files", "stats_repo", "delivery.after_accept"] {
        assert!(found.iter().any(|(f, _)| f == k), "the scan no longer sees {k}");
    }
    let missing: Vec<_> = found.iter().filter(|(k, _)| tf_core::settings::find(k).is_none() && !CARD_ONLY.contains(&k.as_str())).collect();
    assert!(missing.is_empty(), "add to core/src/settings.rs (or CARD_ONLY for card keys): {missing:?}");
}
