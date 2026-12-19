//! The lead's browser (Claude in Chrome): the `browser` setting and the machine-wide lock.
//! The user's Chrome is shared, so only one lead with `browser: chrome` runs at a time.

use std::path::PathBuf;
use tf_core::{store, Card, Tracker};

/// Does this task get the browser? The task's `browser` wins over the project's; default off.
pub fn effective(task: &Card, project: &Card) -> bool {
    let pick = |c: &Card| c.front.get("browser").map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    pick(task).or_else(|| pick(project)).as_deref() == Some("chrome")
}

/// Must this task run on a chrome account? `needs: chrome` (task, else project) or the browser itself.
pub fn needs_chrome(task: &Card, project: &Card) -> bool {
    let pick = |c: &Card| c.front.get("needs").map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    pick(task).or_else(|| pick(project)).as_deref() == Some("chrome") || effective(task, project)
}

pub fn lock_path() -> PathBuf {
    store::home().join("browser.lock")
}

/// The lock's owner name for a task: unique across projects.
pub fn owner(t: &Tracker, id: &str) -> String {
    format!("{}/{id}", t.project.name)
}

/// Who holds the browser right now (a live process only): `project/T-N`.
pub fn holder() -> Option<String> {
    crate::run::lock_holder(&lock_path()).map(|(o, _)| o)
}

/// `Some(holder)` when this task needs the browser and another run has it: it has to wait.
pub fn waiting_for(t: &Tracker, c: &Card) -> Option<String> {
    if !effective(c, &t.project.card) {
        return None;
    }
    holder().filter(|h| *h != owner(t, &c.id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(browser: &str) -> Card {
        let b = if browser.is_empty() { String::new() } else { format!("browser: {browser}\n") };
        Card::parse(PathBuf::new(), &format!("---\nid: T-1\n{b}---\n\n## Description\n")).unwrap()
    }

    #[test]
    fn task_wins_over_project_and_default_is_off() {
        assert!(!effective(&card(""), &card("")));
        assert!(effective(&card(""), &card("chrome")));
        assert!(!effective(&card("off"), &card("chrome")));
        assert!(effective(&card("chrome"), &card("off")));
        assert!(!effective(&card("bogus"), &card("")));
    }

    #[test]
    fn needs_chrome_from_task_project_or_browser() {
        let n = |v: &str| Card::parse(PathBuf::new(), &format!("---\nid: T-1\nneeds: {v}\n---\n\n## Description\n")).unwrap();
        assert!(!needs_chrome(&card(""), &card("")));
        assert!(needs_chrome(&n("chrome"), &card("")));
        assert!(needs_chrome(&card(""), &n("chrome")));
        assert!(needs_chrome(&card("chrome"), &card("")));
        assert!(!needs_chrome(&n("other"), &card("")));
    }

    #[test]
    fn second_taker_waits_until_release_and_stale_lock_is_taken_over() {
        let p = std::env::temp_dir().join(format!("tf-browser-lock-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let a = crate::run::try_lock(&p, "proj/T-1").expect("first takes it");
        // same process holds it as proj/T-1: another owner is refused
        assert!(crate::run::try_lock(&p, "proj/T-2").is_none());
        assert_eq!(crate::run::lock_holder(&p).unwrap().0, "proj/T-1");
        drop(a);
        assert!(crate::run::try_lock(&p, "proj/T-2").is_some());
        // a dead pid's lock is taken over
        std::fs::write(&p, "proj/T-9 2147483000\n").unwrap();
        assert!(crate::run::lock_holder(&p).is_none());
        assert!(crate::run::try_lock(&p, "proj/T-3").is_some());
        let _ = std::fs::remove_file(&p);
    }
}
