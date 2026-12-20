//! `tf need-chrome`: a lead on an account without Chrome hands its task to a Chrome account.
//! Not the same claude session: the next run is a new lead on a `chrome: true` account, and its
//! prompt carries the `## Hand-off` section the lead wrote. The `handoff: chrome` flag on the card
//! marks the pending hand-off; `run` clears it when the new lead starts.

use crate::accounts::Account;
use anyhow::{bail, Result};
use tf_core::store::normalize_id;
use tf_core::{Card, Tracker};

pub const SECTION: &str = "Hand-off";

/// Is a hand-off to a Chrome account waiting for its new run?
pub fn pending(card: &Card) -> bool {
    card.front.get("handoff").as_deref() == Some("chrome")
}

/// The lead's request. `accs` are the configured accounts. Returns a one-line report.
pub fn need_chrome(t: &mut Tracker, id: &str, why: &str, who: &str, accs: &[Account]) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.parent().is_some() {
        bail!("{id}: only a task can move to a Chrome account, not a subtask");
    }
    let acc = c.front.get("lead_account").unwrap_or_default();
    let on_chrome = c.front.get("lead_browser").as_deref() == Some("chrome") || accs.iter().any(|a| a.name == acc && a.can_chrome());
    if on_chrome {
        bail!("{id}: already on a Chrome account ({acc}). If the browser is off for this task, ask the human: tf ask {id} \"Turn on browser: chrome for this task: <why>, sites: <list>\"");
    }
    if !accs.iter().any(|a| a.can_chrome()) {
        bail!("{id}: no Chrome account is configured (accounts with `chrome: true`); tf ask {id} to tell the human");
    }
    if why.trim().is_empty() {
        bail!("{id}: say why the browser is needed and which sites");
    }
    if c.section(SECTION).unwrap_or_default().trim().is_empty() {
        bail!("{id}: write the hand-off first: tf section {id} {SECTION} \"done so far, branch and commits, what is left, what the browser is for\"");
    }
    let allowed = crate::browser::effective(c, &t.project.card);
    let from = if acc.is_empty() { "this account".to_string() } else { acc };
    let c = t.get_mut(&id)?;
    c.front.set_raw("needs", "chrome");
    c.front.set_raw("handoff", "chrome");
    c.front.set("handoff_why", &why.split_whitespace().collect::<Vec<_>>().join(" "));
    crate::ops::hist(c, who, &format!("needs Chrome, handing over from {from}: {why}"));
    if allowed {
        t.save(&id)?;
        return Ok(format!("{id}: next run is a new lead on a Chrome account; stop now"));
    }
    c.append("Questions", &format!("- [{} {who}] Turn on browser: chrome for this task: {why}", tf_core::store::now_short()));
    t.save(&id)?;
    if t.get(&id)?.status() != "needs_input" {
        crate::ops::change_status(t, &id, "needs_input", who, Some("question"), true)?;
    }
    Ok(format!("{id} → Needs input (the browser is not allowed yet); stop now"))
}

/// The new lead's first message after a hand-off.
pub fn prompt(card: &Card, id: &str, n: usize, base: &str) -> String {
    let h = card.section(SECTION).unwrap_or_default();
    let hist = card.section("History").unwrap_or_default();
    let tail: Vec<&str> = hist.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(15)..].join("\n");
    format!(
        "{base}\n\nHAND-OFF: this is a NEW lead session on an account with Claude in Chrome. The previous lead (no Chrome on its account) \
         handed task {id} over. Continue its work, do not start over. Its Hand-off:\n{}\n\nLast History lines:\n{tail}\n\n\
         The card's History and the task branch (named in the Hand-off) have the rest: `tf show {id}`, then switch to that branch \
         and read `git log` before you change anything. Run #{n}.",
        h.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn acc(n: &str, chrome: bool) -> Account {
        Account { name: n.into(), config_dir: format!("/{n}"), chrome, ..Default::default() }
    }

    fn tracker(name: &str, front: &str, handoff: &str, project: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-handoff-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        std::fs::write(
            dir.join("tasks/T-1.md"),
            format!("---\nid: T-1\ntitle: x\nstatus: in_progress\n{front}---\n\n## {SECTION}\n{handoff}\n\n## Questions\n\n## History\n"),
        )
        .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), &format!("---\nname: x\n{project}---\n")).unwrap();
        Tracker::load(tf_core::store::Project { name: "x".into(), dir, path: None, card: pc }).unwrap()
    }

    #[test]
    fn allowed_browser_marks_a_new_run_and_stays_in_progress() {
        let mut t = tracker("ok", "lead_account: tok\nbrowser: chrome\n", "branch t-1, left: read the site", "");
        let accs = [acc("tok", false), acc("main", true)];
        need_chrome(&mut t, "T-1", "read the dashboard", "lead", &accs).unwrap();
        let c = t.get("T-1").unwrap();
        assert!(pending(c) && c.front.get("needs").as_deref() == Some("chrome") && c.status() == "in_progress");
        assert!(c.section("History").unwrap().contains("needs Chrome, handing over from tok: read the dashboard"));
        assert!(crate::browser::needs_chrome(c, &t.project.card));
        let p = prompt(c, "T-1", 2, "Task: T-1");
        assert!(p.contains("branch t-1, left: read the site") && p.contains("NEW lead session"), "{p}");
    }

    #[test]
    fn browser_not_allowed_goes_to_needs_input() {
        let mut t = tracker("no", "lead_account: tok\n", "branch t-1", "");
        let accs = [acc("tok", false), acc("main", true)];
        need_chrome(&mut t, "T-1", "read the dashboard", "lead", &accs).unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "needs_input");
        assert!(c.section("Questions").unwrap().contains("Turn on browser: chrome"));
        assert!(pending(c));
    }

    #[test]
    fn refused_on_chrome_account_without_hand_off_or_chrome_account() {
        let accs = [acc("tok", false), acc("main", true)];
        let mut t = tracker("on", "lead_account: main\n", "x", "");
        let e = need_chrome(&mut t, "T-1", "w", "lead", &accs).unwrap_err().to_string();
        assert!(e.contains("already on a Chrome account"), "{e}");
        assert!(!pending(t.get("T-1").unwrap()));
        let mut t = tracker("empty", "lead_account: tok\n", "", "");
        assert!(need_chrome(&mut t, "T-1", "w", "lead", &accs).unwrap_err().to_string().contains("hand-off first"));
        let mut t = tracker("none", "lead_account: tok\n", "x", "");
        assert!(need_chrome(&mut t, "T-1", "w", "lead", &[acc("tok", false)]).unwrap_err().to_string().contains("no Chrome account"));
    }
}
