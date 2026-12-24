//! Status changes and card edits shared by the CLI and the TUI.

use anyhow::{bail, Context, Result};
use tf_core::model::{self, SUB_STATUSES, TASK_STATUSES};
use tf_core::store::{normalize_id, now_short};
use tf_core::{Card, Tracker};

mod folder;
pub use folder::*;
mod memory;
pub use memory::*;

/// A status change made by tf itself (dispatcher, lead run): checked against the one table in core.
/// A move the table does not allow is a bug: it is not applied (and trips a debug assert).
pub fn set_status_auto(c: &mut tf_core::Card, to: &str) {
    let from = c.status();
    let ok = from == to || model::auto_transition_ok(&from, to);
    debug_assert!(ok, "{}: {from} -> {to} is not an allowed automatic move", c.id());
    if ok {
        c.front.set_raw("status", to);
    }
}

pub fn hist(c: &mut Card, who: &str, text: &str) {
    c.append("History", &format!("- {} {who}: {text}", now_short()));
}

/// Validates the transition (and blockers for → In Progress), sets the status, logs it in History.
pub fn change_status(t: &mut Tracker, id: &str, to: &str, who: &str, note: Option<&str>, force: bool) -> Result<String> {
    let _s = tf_core::trace::span("status.change").task(&normalize_id(id));
    let id = normalize_id(id);
    let c = t.get(&id)?;
    let from = c.status();
    let is_sub = c.parent().is_some();
    let allowed = if is_sub { SUB_STATUSES } else { TASK_STATUSES };
    if !allowed.contains(&to) {
        bail!("invalid status {to:?}; allowed: {}", allowed.join(", "));
    }
    if !is_sub && !force && to == "cancelled" && from == "in_progress" {
        bail!("{id}: a task in progress cannot be closed; pause it first (tf pause {id} / z), then close it");
    }
    if !is_sub && !force && from != to && !model::task_transition_ok(&from, to) {
        bail!("{id}: {} → {} is not allowed", model::label(&from), model::label(to));
    }
    if !is_sub && to == "in_progress" && !force {
        let ob = t.open_blockers(c);
        if !ob.is_empty() {
            let s: Vec<_> = ob.iter().map(|(b, s)| format!("{b} ({s})")).collect();
            bail!("{id}: open blockers: {}", s.join(", "));
        }
    }
    if !is_sub && !force && to == "review" && !matches!(c.front.get("outcome").as_deref(), Some("success" | "failed")) {
        bail!("{id}: cannot move to Review without an outcome; run `tf set {id} outcome=success` (or outcome=failed, with why in Summary) first, then `tf mv {id} review`");
    }
    let c = t.get_mut(&id)?;
    c.front.set_raw("status", to);
    if matches!(to, "done" | "failed" | "cancelled") {
        // closing again starts a new count
    } else if tf_core::archive::is_archived(c) {
        c.front.set_raw("archived", "");
        hist(c, who, "unarchived (task reopened)");
    }
    let mut line = format!("{} → {}", model::label(&from), model::label(to));
    if let Some(n) = note {
        line.push_str(": ");
        line.push_str(n);
    }
    hist(c, who, &line);
    t.save(&id)?;
    Ok(id)
}

/// Valid targets for `tf mv`, for the help text and errors.
pub const MV_TARGETS: &str = "backlog, todo, in_progress, needs_input, impediment, review, done, failed, cancelled (also: accept, reject, close, pause, reopen; case-insensitive, TUI names like \"In progress\" work)";

/// Normalises a status name: case-insensitive, spaces / hyphens as underscores ("In progress").
pub fn norm_status(s: &str) -> String {
    let n = s.trim().to_lowercase().replace([' ', '-'], "_");
    match n.as_str() {
        "inprogress" | "progress" => "in_progress".into(),
        "needsinput" | "needs" | "input" => "needs_input".into(),
        "canceled" | "close" | "closed" => "cancelled".into(),
        "accept" | "accepted" => "accept".into(),
        _ => n,
    }
}

/// Generic `tf mv`: maps the target to the dedicated transition (same rules and errors as
/// `tf todo / pause / accept / reject / close / reopen`); the rest goes through `change_status`.
/// `force` skips the checks and sets the status as is.
pub fn mv(t: &mut Tracker, id: &str, target: &str, who: &str, note: Option<&str>, force: bool) -> Result<String> {
    let to = norm_status(target);
    let nid = normalize_id(id);
    let c = t.get(&nid)?;
    let is_sub = c.parent().is_some();
    let from = c.status();
    let all: Vec<&str> = TASK_STATUSES.iter().chain(SUB_STATUSES.iter()).copied().collect();
    if !all.contains(&to.as_str()) && !matches!(to.as_str(), "accept" | "reject" | "pause" | "reopen") {
        bail!("unknown status {target:?}; valid: {MV_TARGETS}");
    }
    if force || is_sub {
        if matches!(to.as_str(), "accept" | "reject" | "pause" | "reopen") {
            bail!("{nid}: {to} is not a status; use `tf {to}`");
        }
        let id = change_status(t, &nid, &to, who, note, force)?;
        return Ok(format!("{id} → {}", model::label(&to)));
    }
    let closed = matches!(from.as_str(), "done" | "failed" | "cancelled");
    match to.as_str() {
        "cancelled" => close(t, &nid, note, who),
        "accept" => accept(t, &nid, who),
        "done" | "failed" if from == "review" => {
            let r = accept(t, &nid, who)?;
            if !r.ends_with(model::label(&to)) {
                bail!(
                    "{nid}: the outcome says {}; {to} does not match (tf accept {nid} follows the outcome)",
                    r.rsplit("→ ").next().unwrap_or("?")
                );
            }
            Ok(r)
        }
        "reject" => reject(t, &nid, note.unwrap_or("sent back"), who),
        "pause" => pause(t, &nid, who),
        "reopen" => reopen(t, &nid, if from == "cancelled" { "backlog" } else { "review" }, who, note),
        "backlog" if closed => reopen(t, &nid, "backlog", who, note),
        "backlog" if from != "backlog" => pause(t, &nid, who),
        "todo" if closed => reopen(t, &nid, "todo", who, note),
        "todo" if from == "backlog" => todo(t, &nid, who),
        "todo" if matches!(from.as_str(), "review" | "needs_input" | "impediment") => reject(t, &nid, note.unwrap_or("sent back"), who),
        "review" if closed => reopen(t, &nid, "review", who, note),
        _ => {
            let id = change_status(t, &nid, &to, who, note, false)?;
            Ok(format!("{id} → {}", model::label(&to)))
        }
    }
}

/// Archives every closed task of the project that was closed more than `archive_after` working
/// days ago (no-op when the setting is off). Returns the archived ids.
pub fn archive_old(t: &mut Tracker, who: &str) -> Result<Vec<String>> {
    let Some(after) = tf_core::archive::threshold(&t.project.card) else { return Ok(vec![]) };
    let today = tf_core::archive::today();
    let ids: Vec<String> = t.tasks().filter(|c| tf_core::archive::due(c, after, today)).map(|c| c.id()).collect();
    for id in &ids {
        let c = t.get_mut(id)?;
        c.front.set_raw("archived", &today.format("%Y-%m-%d").to_string());
        hist(c, who, "archived");
        t.save(id)?;
    }
    Ok(ids)
}

/// Archives old closed tasks in every project; errors are ignored (best effort, runs at startup).
pub fn archive_all(who: &str) {
    let _s = tf_core::trace::span("archive.scan");
    for p in tf_core::list_projects().unwrap_or_default() {
        if let Ok(mut t) = Tracker::load(p) {
            let _ = archive_old(&mut t, who);
        }
    }
}

/// Brings an archived task back into the lists. The archive clock restarts from today
/// (`unarchived:` in the card), so it is not archived again right away.
pub fn unarchive(t: &mut Tracker, id: &str, who: &str) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get_mut(&id)?;
    if !tf_core::archive::is_archived(c) {
        bail!("{id}: not archived");
    }
    c.front.set_raw("archived", "");
    c.front.set_raw("unarchived", &tf_core::archive::today().format("%Y-%m-%d").to_string());
    hist(c, who, "unarchived");
    t.save(&id)?;
    Ok(format!("{id} unarchived"))
}

/// → ToDo. Returns a one-line report (with open blockers, if any).
pub fn todo(t: &mut Tracker, id: &str, who: &str) -> Result<String> {
    let id = change_status(t, id, "todo", who, None, false)?;
    let ob = t.open_blockers(t.get(&id)?);
    Ok(if ob.is_empty() {
        let chrome = t.get(&id).map(|c| crate::browser::needs_chrome(c, &t.project.card)).unwrap_or(false);
        match crate::accounts::wait_reason(chrome) {
            Some(why) => format!("{id} → ToDo, queued: {why}"),
            None => format!("{id} → ToDo"),
        }
    } else {
        let s: Vec<_> = ob.iter().map(|(b, s)| format!("{b} ({s})")).collect();
        format!("{id} → ToDo, waiting for: {}", s.join(", "))
    })
}

/// Pause: with a running lead, asks it to stop at a safe point (the run loop then moves the task to
/// Backlog); without one, moves the task to Backlog right away. Files and lead_session are untouched.
pub fn pause(t: &mut Tracker, id: &str, who: &str) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.parent().is_some() {
        bail!("{id}: only tasks can be paused, not subtasks");
    }
    if crate::run::running_lead(t, &id).is_some() || crate::phase::run_alive(t, &id) {
        if crate::run::pause_requested(t, &id) {
            return Ok(format!("{id}: pause already requested"));
        }
        crate::run::request_pause(t, &id)?;
        hist(t.get_mut(&id)?, who, "pause requested; the lead stops at a safe point");
        t.save(&id)?;
        return Ok(format!("{id}: pause requested, the lead stops at a safe point"));
    }
    if c.status() == "backlog" {
        bail!("{id}: already in Backlog");
    }
    if matches!(c.status().as_str(), "done" | "failed" | "cancelled") {
        bail!("{id}: already closed; `tf reopen {id} --to backlog` brings it back");
    }
    // no run alive: a pause file left over from a killed run means nothing now
    let _ = std::fs::remove_file(crate::phase::pause_path(t, &id));
    change_status(t, &id, "backlog", who, Some("paused; resume: ToDo"), false)?;
    Ok(format!("{id} → Backlog (paused)"))
}

/// Adds an answer under Questions; Needs input → In Progress.
pub fn answer(t: &mut Tracker, id: &str, text: &str, who: &str) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get_mut(&id)?;
    c.append("Questions", &format!("  - [{} {who}] {}", now_short(), text.trim()));
    t.save(&id)?;
    if t.get(&id)?.status() == "needs_input" {
        change_status(t, &id, "in_progress", who, Some("answered"), false)?;
        Ok(format!("{id} → In Progress"))
    } else {
        hist(t.get_mut(&id)?, who, "answer/clarification added to Questions");
        t.save(&id)?;
        Ok(format!("{id}: recorded"))
    }
}

/// Review → Done or Failed. If the card has no outcome (it reached Review without one), `fallback`
/// ("success" / "failed") is recorded first; without a fallback the user is told what is missing.
pub fn accept_as(t: &mut Tracker, id: &str, who: &str, fallback: Option<&str>) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.status() == "review" && !matches!(c.front.get("outcome").as_deref(), Some("success" | "failed")) {
        match fallback {
            Some(o) => {
                let c = t.get_mut(&id)?;
                c.front.set_raw("outcome", o);
                hist(c, who, &format!("outcome was empty, set to {o} on accept"));
                t.save(&id)?;
            }
            None => bail!("{id}: no outcome (the lead didn't set it); accept as done or failed: tf set {id} outcome=success|failed"),
        }
    }
    accept(t, &id, who)
}

/// Review → Done or Failed, by the lead's outcome.
pub fn accept(t: &mut Tracker, id: &str, who: &str) -> Result<String> {
    let mut sp = tf_core::trace::span("accept").task(&normalize_id(id));
    let r = accept_inner(t, id, who);
    sp.result(&r);
    r
}

fn accept_inner(t: &mut Tracker, id: &str, who: &str) -> Result<String> {
    let c = t.get(id)?;
    if c.status() != "review" {
        bail!("{}: not in review (now {})", c.id(), model::label(&c.status()));
    }
    let to = match c.front.get("outcome").as_deref() {
        Some("success") => "done",
        Some("failed") => "failed",
        o => bail!("{}: outcome = {o:?}; the lead must set success or failed", c.id()),
    };
    let id = change_status(t, id, to, who, Some("accepted"), false)?;
    crate::run::cleanup_closed(t, &id);
    Ok(format!("{id} → {}", model::label(to)))
}

/// Review (or any lead state) → ToDo with comments; clears the outcome.
pub fn reject(t: &mut Tracker, id: &str, text: &str, who: &str) -> Result<String> {
    let _s = tf_core::trace::span("reject").task(&normalize_id(id));
    let id = normalize_id(id);
    let escalate = t.get(&id).is_ok_and(|c| c.parent().is_none() && matches!(c.status().as_str(), "review" | "needs_input" | "impediment"));
    let id = change_status(t, &id, "todo", who, Some(&format!("sent back: {text}")), false)?;
    t.get_mut(&id)?.front.set_raw("outcome", "");
    t.save(&id)?;
    if escalate {
        match crate::escalate::on_send_back(t, &id, who)? {
            crate::escalate::Outcome::NeedsHuman(n) => {
                change_status(t, &id, "needs_input", who, Some(&format!("{n} rounds, needs a human")), true)?;
                return Ok(format!("{id} → Needs input ({n} rounds, needs a human)"));
            }
            crate::escalate::Outcome::Step(s) => return Ok(format!("{id} → ToDo (next run: {})", s.label())),
            crate::escalate::Outcome::None => {}
        }
    }
    Ok(format!("{id} → ToDo"))
}

/// Closes a task without doing it: Backlog / ToDo / Needs input / Impediment / Review → Cancelled
/// (outcome cancelled). Not In Progress. Open subtasks are cancelled with it. Tasks blocked by it
/// are not unblocked (the board marks them); the message and History list them. The copy is
/// cleaned up as for Done; the branch stays, and so does an open PR.
pub fn close(t: &mut Tracker, id: &str, reason: Option<&str>, who: &str) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.parent().is_some() {
        bail!("{id}: only tasks can be closed, not subtasks");
    }
    let from = c.status();
    if from == "in_progress" {
        bail!("{id}: a task in progress cannot be closed; pause it first (tf pause {id} / z), then close it");
    }
    if matches!(from.as_str(), "done" | "failed" | "cancelled") {
        bail!("{id}: already closed ({})", model::label(&from));
    }
    if let Some(pid) = crate::run::running_lead(t, &id) {
        bail!("{id}: a lead is running (pid {pid}); pause it first, then close");
    }
    let open_subs: Vec<String> =
        t.subtree(&id).iter().filter(|s| !matches!(s.status().as_str(), "done" | "failed" | "cancelled")).map(|s| s.id()).collect();
    let dependents = dependents_of(t, &id);
    let has_pr = c.front.get("pr").is_some_and(|p| !p.is_empty()) || c.section("Summary").is_some_and(|s| s.contains("/pull/"));
    change_status(t, &id, "cancelled", who, None, false)?;
    for sid in &open_subs {
        let s = t.get_mut(sid)?;
        s.front.set_raw("status", "cancelled");
        hist(s, who, &format!("→ Cancelled (parent {id} closed)"));
        t.save(sid)?;
    }
    let c = t.get_mut(&id)?;
    c.front.set_raw("outcome", "cancelled");
    let why = reason.map(str::trim).filter(|r| !r.is_empty()).map(|r| format!(" — {r}")).unwrap_or_default();
    hist(c, who, &format!("closed: cancelled{why}"));
    if !open_subs.is_empty() {
        hist(c, who, &format!("subtasks cancelled with it: {}", open_subs.join(", ")));
    }
    if !dependents.is_empty() {
        hist(c, who, &format!("blocker cancelled, still blocked by it: {}", dependents.join(", ")));
    }
    if has_pr {
        hist(c, who, "note: the PR (if one is open) stays open; the branch is kept");
    }
    t.save(&id)?;
    crate::run::cleanup_closed(t, &id);
    let mut msg = format!("{id} → Cancelled");
    if !open_subs.is_empty() {
        msg.push_str(&format!("; subtasks cancelled: {}", open_subs.join(", ")));
    }
    if !dependents.is_empty() {
        msg.push_str(&format!("; still blocked by it (edit blocked_by or close them): {}", dependents.join(", ")));
    }
    Ok(msg)
}

/// Open tasks that list `id` in blocked_by.
pub fn dependents_of(t: &Tracker, id: &str) -> Vec<String> {
    t.tasks()
        .filter(|o| o.parent().is_none() && o.blocked_by().iter().any(|b| b == id))
        .filter(|o| !matches!(o.status().as_str(), "done" | "failed" | "cancelled"))
        .map(|o| o.id())
        .collect()
}

/// Done / Failed / Cancelled → Review (default; not for Cancelled), ToDo or Backlog. Review keeps the outcome (Review needs one);
/// ToDo and Backlog clear it so a new accept decides again. Summary and History stay. The message
/// says what is not undone: delivery steps, and tasks that started after this one was Done.
pub fn reopen(t: &mut Tracker, id: &str, to: &str, who: &str, note: Option<&str>) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.parent().is_some() {
        bail!("{id}: only tasks can be reopened, not subtasks");
    }
    let from = c.status();
    if !matches!(from.as_str(), "done" | "failed" | "cancelled") {
        bail!("{id}: only a Done, Failed or Cancelled task can be reopened (now {})", model::label(&from));
    }
    if from == "cancelled" && to == "review" {
        bail!("{id}: a Cancelled task has no result to review; reopen --to todo|backlog");
    }
    if !matches!(to, "review" | "todo" | "backlog") {
        bail!("{id}: reopen --to review|todo|backlog (not {to:?})");
    }
    let delivered = c.front.get("delivered").filter(|d| !d.is_empty());
    let started: Vec<String> = t
        .tasks()
        .filter(|o| o.parent().is_none() && o.blocked_by().contains(&id))
        .filter(|o| !matches!(o.status().as_str(), "backlog" | "todo"))
        .map(|o| format!("{} ({})", o.id(), o.status()))
        .collect();
    change_status(t, &id, to, who, Some(&format!("reopened {} → {}", model::label(&from), model::label(to))), false)?;
    let c = t.get_mut(&id)?;
    if to != "review" {
        c.front.set_raw("outcome", "");
    }
    if to == "todo" {
        let why = note.map(|n| format!(" Reason / what to do: {}", n.trim())).unwrap_or_default();
        hist(c, who, &format!(
            "note for the lead: this task was closed ({}) and has been reopened for more work; the earlier result, Summary and History are still on the card, outcome is cleared.{why}",
            model::label(&from)
        ));
    } else if let Some(n) = note {
        hist(c, who, &format!("reopen note: {}", n.trim()));
    }
    if delivered.is_some() {
        hist(c, who, "note: delivery steps already ran and are not undone");
    }
    if !started.is_empty() {
        hist(c, who, &format!("note: started after this was Done: {}", started.join(", ")));
    }
    t.save(&id)?;
    let mut msg = format!("{id} → {} (was {})", model::label(to), model::label(&from));
    if delivered.is_some() {
        msg.push_str("; delivery (after_accept) already ran and is not undone");
    }
    if !started.is_empty() {
        msg.push_str(&format!("; started after it was Done: {}", started.join(", ")));
    }
    Ok(msg)
}

/// "created by <who> (claude <short id>)" from the card's `created_by`; None on old cards.
pub fn created_by_label(c: &Card, known: &[KnownSession]) -> Option<String> {
    let v = c.front.get("created_by").filter(|s| !s.trim().is_empty())?;
    Some(label_of(&real_author(&v, known)))
}

/// "by <who> (claude <short id>)[ via T-N]": the author line at the top of the card; None on old cards.
pub fn author_line(c: &Card, known: &[KnownSession]) -> Option<String> {
    let l = created_by_label(c, known)?;
    Some(l.replacen("created by", "by", 1))
}

/// The session with this claude id; of several (an adopted conversation) the one called `name`.
pub fn session_by_id<'a>(known: &'a [KnownSession], id: &str, name: &str) -> Option<&'a KnownSession> {
    let mut with_id = known.iter().filter(|k| k.id == id);
    let first = with_id.next()?;
    if first.name == name {
        return Some(first);
    }
    Some(with_id.find(|k| k.name == name).unwrap_or(first))
}

/// `created_by` with `<project>/<name>` taken from the session that has its claude id (old cards
/// may name the ticket's project, or the session was renamed since); unchanged for an unknown id.
pub fn real_author(created_by: &str, known: &[KnownSession]) -> String {
    let Some((who, rest)) = created_by.split_once(" · claude ") else { return created_by.to_string() };
    let id = rest.split(" · ").next().unwrap_or("").trim();
    let name = who.split_once('/').map(|x| x.1).unwrap_or(who).trim();
    match session_by_id(known, id, name) {
        Some(k) => format!("{}/{} · claude {rest}", k.project, k.name),
        None => created_by.to_string(),
    }
}

/// A session tf knows: main or an extra of some project, with its claude conversation id.
#[derive(Clone, Debug, PartialEq)]
pub struct KnownSession {
    pub project: String,
    pub name: String,
    pub id: String,
}

/// What the author of a card points to.
#[derive(Debug, PartialEq)]
pub enum Author {
    /// a tf session (running or not): open it
    Session {
        project: String,
        name: String,
    },
    /// not a tf session, but claude can resume this conversation
    Resume(String),
    /// shell / tui: nothing to open
    Closed(String),
    NotFound,
}

/// Resolves a card's `created_by` (`<project>/<name> · claude <id>[ · via T-N]`) to a session:
/// by claude id first (survives renames), then by `<project>/<name>`.
pub fn resolve_author(created_by: &str, known: &[KnownSession]) -> Author {
    let head = created_by.split(" · via ").next().unwrap_or("");
    let (who, id) = match head.split_once(" · claude ") {
        Some((w, i)) => (w.trim(), Some(i.trim()).filter(|i| !i.is_empty())),
        None => (head.trim(), None),
    };
    let (project, name) = who.split_once('/').unwrap_or(("", who));
    if let Some(k) = id.and_then(|id| session_by_id(known, id, name)) {
        return Author::Session { project: k.project.clone(), name: k.name.clone() };
    }
    if let Some(k) = known.iter().find(|k| k.project == project && k.name == name) {
        return Author::Session { project: k.project.clone(), name: k.name.clone() };
    }
    if let Some(id) = id {
        return Author::Resume(id.to_string());
    }
    if name == "tui" || name == "shell" || name.starts_with("shell (") {
        return Author::Closed(name.split(' ').next().unwrap_or(name).to_string());
    }
    Author::NotFound
}

/// Only the id token is shortened; anything after it (` · via T-N`) is kept as ` via T-N`.
fn label_of(v: &str) -> String {
    match v.split_once(" · claude ") {
        Some((who, rest)) => {
            let (id, tail) = rest.split_once(" · ").map(|(a, b)| (a, format!(" {b}"))).unwrap_or((rest, String::new()));
            format!("created by {who} (claude {}){tail}", id.chars().take(8).collect::<String>())
        }
        None => format!("created by {}", v.replace(" · ", " ")),
    }
}

/// Why a project can't be removed right now: a task In Progress or a live lead. None = free to go.
pub fn remove_blocker(t: &Tracker) -> Option<String> {
    let busy: Vec<String> =
        t.tasks().filter(|c| c.status() == "in_progress" || crate::run::running_lead(t, &c.id()).is_some()).map(|c| c.id()).collect();
    (!busy.is_empty()).then(|| format!("project {} has work in progress ({}): pause or finish it first", t.project.name, busy.join(", ")))
}

/// Removes a project from tf: refuses while work is in progress, moves `projects/<name>` to
/// `removed/<name>-<time>` (nothing is deleted, the project's own repo folder is never touched),
/// then stops its sessions and terminals. Returns where the data went.
pub fn remove_project(name: &str) -> Result<std::path::PathBuf> {
    let p = tf_core::find_any_project(name)?;
    if let Some(why) = remove_blocker(&Tracker::load(p.clone())?) {
        bail!("{why}");
    }
    // move first: a failed move stops nothing (and can still be reported), and once moved nobody
    // finds the project, so nothing starts in it or writes to it while its processes stop
    let dest = move_project(&p, &tf_core::store::home().join("removed"))
        .with_context(|| format!("project {name} was not removed: its data could not be moved to removed/"))?;
    crate::session::stop_project(&p.name);
    Ok(dest)
}

/// Archives a project: same refusal as remove, marks PROJECT.md, then stops its sessions and
/// terminals (their saved records stay). Nothing is moved.
pub fn archive_project(name: &str) -> Result<()> {
    let p = tf_core::find_project(Some(name))?;
    if let Some(why) = remove_blocker(&Tracker::load(p.clone())?) {
        bail!("{why}");
    }
    // mark first: run from a terminal of this project, stopping it takes the caller down too
    tf_core::store::archive_project(&p, &tf_core::archive::today().format("%Y-%m-%d").to_string())?;
    crate::session::stop_project(&p.name);
    Ok(())
}

pub fn restore_project(name: &str) -> Result<()> {
    let p = tf_core::find_any_project(name)?;
    if p.archived().is_none() {
        bail!("project {name} is not archived");
    }
    tf_core::store::restore_project(&p)
}

/// Moves the project's tf folder into `root` as `<name>-<time>`; returns the new place.
fn move_project(p: &tf_core::Project, root: &std::path::Path) -> Result<std::path::PathBuf> {
    std::fs::create_dir_all(root)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut dest = root.join(format!("{}-{stamp}", p.name));
    let mut n = 1;
    while dest.exists() {
        n += 1;
        dest = root.join(format!("{}-{stamp}-{n}", p.name));
    }
    std::fs::rename(&p.dir, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod remove_tests {
    use super::*;
    use std::fs;

    fn project(tag: &str, status: &str) -> (std::path::PathBuf, tf_core::Project) {
        let base = std::env::temp_dir().join(format!("tf-remove-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dir = base.join("projects/x");
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(dir.join("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        fs::write(dir.join("tasks/T-1.md"), format!("---\nid: T-1\ntitle: \"t\"\nstatus: {status}\n---\n\n## History\n")).unwrap();
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("code.rs"), "fn main() {}").unwrap();
        let card = Card::parse(dir.join("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        (base, tf_core::Project { name: "x".into(), dir, path: None, card })
    }

    #[test]
    fn refuses_with_task_in_progress() {
        let (base, p) = project("busy", "in_progress");
        let msg = remove_blocker(&Tracker::load(p.clone()).unwrap()).unwrap();
        assert!(msg.contains("T-1"), "{msg}");
        assert!(p.dir.exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn moves_data_and_keeps_repo() {
        let (base, p) = project("ok", "done");
        assert!(remove_blocker(&Tracker::load(p.clone()).unwrap()).is_none());
        let dest = move_project(&p, &base.join("removed")).unwrap();
        assert!(!p.dir.exists());
        assert!(dest.join("tasks/T-1.md").exists() && dest.starts_with(base.join("removed")));
        assert!(base.join("repo/code.rs").exists());
        // the same name can be added again, clean
        fs::create_dir_all(&p.dir).unwrap();
        assert!(!p.dir.join("tasks").exists());
        let dest2 = move_project(&tf_core::Project { dir: p.dir.clone(), ..p.clone() }, &base.join("removed")).unwrap();
        assert_ne!(dest, dest2);
        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod author_tests {
    use super::*;
    fn k(p: &str, n: &str, id: &str) -> KnownSession {
        KnownSession { project: p.into(), name: n.into(), id: id.into() }
    }
    fn sess(p: &str, n: &str) -> Author {
        Author::Session { project: p.into(), name: n.into() }
    }

    #[test]
    fn wrong_project_is_corrected_by_id() {
        let known = [k("shop", "ideas", "i1"), k("p", "old", "i2"), k("p", "new", "i2")];
        assert_eq!(real_author("infra/ideas · claude i1 · via T-1", &known), "shop/ideas · claude i1 · via T-1");
        assert_eq!(resolve_author("infra/ideas · claude i1", &known), sess("shop", "ideas"));
        // an id two sessions had: the one with the stored name, for the label and the click alike
        assert_eq!(real_author("q/new · claude i2", &known), "p/new · claude i2");
        assert_eq!(resolve_author("q/new · claude i2", &known), sess("p", "new"));
        assert_eq!(real_author("infra/ideas · claude zz", &known), "infra/ideas · claude zz");
        assert_eq!(real_author("p/shell (ttys001)", &known), "p/shell (ttys001)");
    }

    #[test]
    fn resolves() {
        let known = [k("p", "main", "m1"), k("p", "s2", "i2"), k("q", "s2", "i3")];
        assert_eq!(resolve_author("p/s2 · claude i2", &known), sess("p", "s2"));
        // renamed: the id still finds it
        assert_eq!(resolve_author("p/old · claude i2 · via T-1", &known), sess("p", "s2"));
        // other project
        assert_eq!(resolve_author("q/s2 · claude i3", &known), sess("q", "s2"));
        // by name when the id is unknown or absent
        assert_eq!(resolve_author("p/s2 · claude zz", &known), sess("p", "s2"));
        assert_eq!(resolve_author("p/main", &known), sess("p", "main"));
        // not a tf session
        assert_eq!(resolve_author("p/T-6 · claude abc", &known), Author::Resume("abc".into()));
        assert_eq!(resolve_author("p/gone", &known), Author::NotFound);
        assert_eq!(resolve_author("p/shell (ttys001)", &known), Author::Closed("shell".into()));
        assert_eq!(resolve_author("p/tui", &known), Author::Closed("tui".into()));
    }

    #[test]
    fn line() {
        assert_eq!(
            super::label_of("p/s · claude 450f8b00-1 · via T-1").replacen("created by", "by", 1),
            "by p/s (claude 450f8b00) via T-1"
        );
    }
}

#[cfg(test)]
mod label_tests {
    #[test]
    fn keeps_via() {
        assert_eq!(super::label_of("p/s1 · claude aaa · via T-1"), "created by p/s1 (claude aaa) via T-1");
        assert_eq!(
            super::label_of("p/s1 · claude 450f8b00-1111-2222-3333-444455556666 · via T-1"),
            "created by p/s1 (claude 450f8b00) via T-1"
        );
        assert_eq!(super::label_of("p/s1 · claude 450f8b00-1111"), "created by p/s1 (claude 450f8b00)");
        assert_eq!(super::label_of("p/shell (ttys001)"), "created by p/shell (ttys001)");
    }
}

#[cfg(test)]
mod reopen_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tracker(name: &str, status: &str, outcome: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-reopen-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(dir.join("tasks/T-1.md"), format!("---\nid: T-1\ntitle: \"t\"\nstatus: {status}\noutcome: {outcome}\ndelivered: pr\n---\n\n## Summary\nkeep me\n\n## History\n")).unwrap();
        fs::write(dir.join("tasks/T-2.md"), "---\nid: T-2\ntitle: \"u\"\nstatus: in_progress\nblocked_by: [T-1]\n---\n\n## History\n")
            .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        let project = tf_core::store::Project { name: "x".into(), dir, path: None, card: pc };
        Tracker::load(project).unwrap()
    }

    #[test]
    fn review_keeps_outcome_todo_and_backlog_clear_it() {
        let mut t = tracker("r", "done", "success");
        let m = reopen(&mut t, "T-1", "review", "you", None).unwrap();
        assert!(m.contains("delivery") && m.contains("T-2"), "{m}");
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "review");
        assert_eq!(c.front.get("outcome").as_deref(), Some("success"));
        assert!(c.section("Summary").unwrap().contains("keep me"));
        assert!(c.section("History").unwrap().contains("reopened Done → Review"));
        for to in ["todo", "backlog"] {
            let mut t = tracker(to, "failed", "failed");
            reopen(&mut t, "T-1", to, "you", None).unwrap();
            let c = t.get("T-1").unwrap();
            assert_eq!(c.status(), to);
            assert!(c.front.get("outcome").unwrap_or_default().is_empty());
        }
    }

    #[test]
    fn reopen_to_todo_leaves_a_note_for_the_lead() {
        let mut t = tracker("n", "done", "success");
        reopen(&mut t, "T-1", "todo", "you", Some("also handle X")).unwrap();
        let h = t.get("T-1").unwrap().section("History").unwrap();
        assert!(h.contains("note for the lead") && h.contains("also handle X"), "{h}");
    }

    #[test]
    fn close_cancels_subtasks_and_flags_dependents() {
        let t = tracker("cl", "todo", "");
        fs::write(t.project.dir.join("tasks/T-1.1.md"), "---\nid: T-1.1\ntitle: \"s\"\nstatus: todo\nparent: T-1\n---\n\n## History\n")
            .unwrap();
        let mut t = Tracker::load(tf_core::store::Project {
            name: "x".into(),
            dir: t.project.dir.clone(),
            path: None,
            card: t.project.card.clone(),
        })
        .unwrap();
        let m = close(&mut t, "T-1", Some("not needed"), "you").unwrap();
        assert!(m.contains("T-1.1") && m.contains("T-2"), "{m}");
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "cancelled");
        assert_eq!(c.front.get("outcome").as_deref(), Some("cancelled"));
        assert!(c.section("History").unwrap().contains("closed: cancelled — not needed"));
        assert_eq!(t.get("T-1.1").unwrap().status(), "cancelled");
        // the dependent stays blocked
        assert_eq!(t.open_blockers(t.get("T-2").unwrap()).len(), 1);
        assert!(close(&mut t, "T-1", None, "you").is_err());
        reopen(&mut t, "T-1", "todo", "you", None).unwrap();
        assert!(reopen(&mut tracker("rv", "cancelled", "cancelled"), "T-1", "review", "you", None).is_err());
    }

    #[test]
    fn mv_maps_to_the_dedicated_transitions() {
        assert_eq!(norm_status("In progress"), "in_progress");
        assert_eq!(norm_status("ToDo"), "todo");
        assert_eq!(norm_status("Needs input"), "needs_input");
        let mut t = tracker("mv1", "done", "success");
        mv(&mut t, "T-1", "Review", "you", None, false).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "review");
        let e = mv(&mut t, "T-1", "failed", "you", None, false).unwrap_err().to_string();
        assert!(e.contains("outcome"), "{e}");
        mv(&mut t, "T-1", "DONE", "you", None, false).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "done");
        mv(&mut t, "T-1", "backlog", "you", None, false).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "backlog");
        mv(&mut t, "T-1", "ToDo", "you", None, false).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "todo");
        mv(&mut t, "T-1", "close", "you", Some("nah"), false).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "cancelled");
        assert!(mv(&mut t, "T-1", "nonsense", "you", None, false).unwrap_err().to_string().contains("valid:"));
        let mut t = tracker("mv2", "in_progress", "");
        assert!(mv(&mut t, "T-1", "cancelled", "you", None, false).unwrap_err().to_string().contains("pause"));
        let mut t = tracker("mv3", "review", "success");
        mv(&mut t, "T-1", "todo", "you", Some("redo"), false).unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "todo");
        assert!(c.section("History").unwrap().contains("sent back: redo"));
    }

    #[test]
    fn in_progress_cannot_be_closed() {
        let mut t = tracker("ip", "in_progress", "");
        let e = close(&mut t, "T-1", None, "you").unwrap_err().to_string();
        assert!(e.contains("pause"), "{e}");
        assert!(change_status(&mut t, "T-1", "cancelled", "you", None, false).is_err());
    }

    #[test]
    fn only_closed_tasks_and_valid_targets() {
        let mut t = tracker("bad", "review", "success");
        assert!(reopen(&mut t, "T-1", "review", "you", None).is_err());
        let mut t = tracker("bad2", "done", "success");
        assert!(reopen(&mut t, "T-1", "in_progress", "you", None).is_err());
        assert_eq!(t.get("T-1").unwrap().status(), "done");
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn card(id: &str, status: &str, outcome: &str, parent: Option<&str>) -> String {
        let p = parent.map(|p| format!("parent: {p}\n")).unwrap_or_default();
        format!("---\nid: {id}\ntitle: \"t\"\nstatus: {status}\n{p}outcome: {outcome}\n---\n\n## History\n")
    }

    fn tracker(name: &str, status: &str, outcome: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-outcome-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(dir.join("tasks/T-1.md"), card("T-1", status, outcome, None)).unwrap();
        fs::write(dir.join("tasks/T-1.1.md"), card("T-1.1", "todo", "", Some("T-1"))).unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        let project = tf_core::store::Project { name: "x".into(), dir, path: None, card: pc };
        Tracker::load(project).unwrap()
    }

    #[test]
    fn review_move_needs_outcome() {
        let mut t = tracker("mv", "in_progress", "");
        let e = change_status(&mut t, "T-1", "review", "lead", None, false).unwrap_err().to_string();
        assert!(e.contains("tf set T-1 outcome=success"), "{e}");
        assert_eq!(t.get("T-1").unwrap().status(), "in_progress");
        // --force is not affected; with an outcome the move works
        t.get_mut("T-1").unwrap().front.set_raw("outcome", "success");
        change_status(&mut t, "T-1", "review", "lead", None, false).unwrap();
        let mut t = tracker("mvf", "in_progress", "");
        change_status(&mut t, "T-1", "review", "main", None, true).unwrap();
    }

    #[test]
    fn accept_without_outcome_is_explained_or_decided_by_user() {
        let mut t = tracker("acc", "review", "");
        let e = accept(&mut t, "T-1", "you").unwrap_err().to_string();
        assert!(e.contains("outcome"), "{e}");
        let e = accept_as(&mut t, "T-1", "you", None).unwrap_err().to_string();
        assert!(e.contains("no outcome") && e.contains("tf set T-1 outcome="), "{e}");
        accept_as(&mut t, "T-1", "you", Some("failed")).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "failed");
        assert_eq!(t.get("T-1").unwrap().front.get("outcome").as_deref(), Some("failed"));
        let mut t = tracker("acc2", "review", "");
        accept_as(&mut t, "T-1", "you", Some("success")).unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "done");
    }
}

#[cfg(test)]
mod pause_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tracker(name: &str, status: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-pause-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(
            dir.join("tasks/T-1.md"),
            format!("---\nid: T-1\ntitle: \"t\"\nstatus: {status}\nlead_session: abc\n---\n\n## History\n"),
        )
        .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        let project = tf_core::store::Project { name: "x".into(), dir, path: None, card: pc };
        Tracker::load(project).unwrap()
    }

    #[test]
    fn pause_without_lead_goes_to_backlog() {
        for st in ["todo", "in_progress", "needs_input", "impediment"] {
            let mut t = tracker(st, st);
            pause(&mut t, "T-1", "you").unwrap();
            let c = t.get("T-1").unwrap();
            assert_eq!(c.status(), "backlog", "{st}");
            assert_eq!(c.front.get("lead_session").as_deref(), Some("abc"));
            assert!(c.section("History").unwrap().contains("paused"));
        }
        for st in ["backlog", "review", "done"] {
            let mut t = tracker(st, st);
            assert!(pause(&mut t, "T-1", "you").is_err(), "{st}");
        }
    }

    #[test]
    fn pause_with_lead_writes_marker() {
        let mut t = tracker("lead", "in_progress");
        let dir = t.project.runs_dir().join("T-1");
        fs::create_dir_all(&dir).unwrap();
        // this test process stands in for a running lead
        fs::write(dir.join("lead.pid"), format!("{}\n", std::process::id())).unwrap();
        let r = pause(&mut t, "T-1", "you").unwrap();
        assert!(r.contains("requested"), "{r}");
        assert_eq!(t.get("T-1").unwrap().status(), "in_progress");
        assert!(dir.join("pause").exists());
        assert!(pause(&mut t, "T-1", "you").unwrap().contains("already"));
    }

    #[test]
    fn pause_during_preparation_writes_marker_and_stale_file_is_dropped() {
        // a run process that is preparing (no lead pid yet) counts as a live run
        let mut t = tracker("prep", "in_progress");
        crate::phase::write(&t, "T-1", crate::phase::PREPARING, "git fetch 1/2", std::process::id(), 0);
        assert!(pause(&mut t, "T-1", "you").unwrap().contains("requested"));
        assert!(crate::run::pause_requested(&t, "T-1"));
        // the run died: pause now moves to Backlog and drops the leftover file
        let mut t = tracker("stale", "in_progress");
        crate::run::request_pause(&t, "T-1").unwrap();
        pause(&mut t, "T-1", "you").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "backlog");
        assert!(!crate::run::pause_requested(&t, "T-1"));
    }

    #[test]
    fn settle_pause_applies_new_request_and_drops_old_one() {
        let mut t = tracker("settle", "in_progress");
        // previous run ended long ago: a newer pause request applies at once
        let p = crate::phase::state_path(&t, "T-1");
        crate::phase::write_at(&p, crate::phase::FINISHED, "", 0, 0, 1000);
        crate::run::request_pause(&t, "T-1").unwrap();
        assert!(crate::run::settle_pause(&mut t, "T-1").unwrap());
        let t2 = Tracker::load(t.project.clone()).unwrap();
        let c = t2.get("T-1").unwrap();
        assert_eq!(c.status(), "backlog");
        assert!(c.section("History").unwrap().contains("paused while waiting to start"));
        assert!(!crate::run::pause_requested(&t2, "T-1"));

        // a request older than the last state (leftover of a killed run) is dropped, no pause
        let mut t = tracker("settle2", "in_progress");
        crate::run::request_pause(&t, "T-1").unwrap();
        let p = crate::phase::state_path(&t, "T-1");
        crate::phase::write_at(&p, crate::phase::FINISHED, "", 0, 0, crate::phase::now() + 100);
        assert!(!crate::run::settle_pause(&mut t, "T-1").unwrap());
        assert_eq!(Tracker::load(t.project.clone()).unwrap().get("T-1").unwrap().status(), "in_progress");
        assert!(!crate::run::pause_requested(&t, "T-1"));

        // no state at all: leftover, dropped
        let mut t = tracker("settle3", "in_progress");
        crate::run::request_pause(&t, "T-1").unwrap();
        assert!(!crate::run::settle_pause(&mut t, "T-1").unwrap());
        assert!(!crate::run::pause_requested(&t, "T-1"));
    }
}

pub const MODELS: &[&str] = &["opus", "sonnet", "haiku", "fable"];
pub const EFFORTS: &[&str] = &["default", "low", "medium", "high", "xhigh", "max"];

/// A base branch name as stored on the card: no `origin/` prefix, no spaces; "" = unset.
pub fn clean_base(b: &str) -> Result<String> {
    let b = b.trim();
    let b = b.strip_prefix("origin/").unwrap_or(b);
    if b.chars().any(|c| c.is_whitespace() || c == '~' || c == '^' || c == ':') || b.starts_with('-') || b.contains("..") {
        bail!("{b:?} is not a valid branch name");
    }
    Ok(b.to_string())
}

/// What `edit_task` may change. `None` leaves the field alone.
#[derive(Default, Clone)]
pub struct TaskEdit {
    pub title: Option<String>,
    pub desc: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Base branch ("" = back to the repo's default branch).
    pub base: Option<String>,
    /// Browser for the lead: "off" | "chrome" ("" = back to the project's setting). Never set by a lead.
    pub browser: Option<String>,
    /// Repos of the project the task works in (empty = all). Only in Backlog / ToDo: copies are made at the start.
    pub repos: Option<Vec<String>>,
    /// The description the editor was opened with: if the card's differs now, the save is refused.
    pub expect_desc: Option<String>,
}

/// Edits a task's title, description, lead model and lead effort; every other section stays as it is.
/// While its lead runs only the title may change (reloaded under a lock); the rest is refused. Model and effort only change in Backlog / ToDo (a later run would
/// not pick them up for a lead that has already worked). One History line lists what changed.
pub fn edit_task(t: &mut Tracker, id: &str, e: &TaskEdit, who: &str) -> Result<String> {
    let id = normalize_id(id);
    let c = t.get(&id)?;
    if c.parent().is_some() {
        bail!("{id}: only tasks can be edited, not subtasks");
    }
    // the lead itself may record the base it found in the description while it runs
    let only_base_by_lead = who == "lead"
        && e.base.is_some()
        && e.title.is_none()
        && e.desc.is_none()
        && e.model.is_none()
        && e.effort.is_none()
        && e.browser.is_none()
        && e.repos.is_none();
    // metadata that cannot conflict with what a lead writes: title only
    let only_title = e.title.is_some()
        && e.desc.is_none()
        && e.model.is_none()
        && e.effort.is_none()
        && e.base.is_none()
        && e.browser.is_none()
        && e.repos.is_none();
    if let Some(pid) = crate::run::running_lead(t, &id).filter(|_| !only_base_by_lead && !only_title) {
        bail!("{id}: a lead is running (pid {pid}); only the title can be edited meanwhile (wait for it to stop for the rest)");
    }
    if only_title && crate::run::running_lead(t, &id).is_some() {
        let x = e.title.as_deref().unwrap_or("").trim().to_string();
        if x.is_empty() {
            bail!("the title cannot be empty");
        }
        if t.get(&id)?.title() == x {
            return Ok(format!("{id}: nothing changed"));
        }
        t.update_locked(&id, |c| {
            if c.title() != x {
                c.front.set("title", &x);
                hist(c, who, "edited title");
            }
        })?;
        return Ok(format!("{id}: edited title"));
    }
    if e.browser.is_some() && who == "lead" {
        bail!("only the human can give a task a browser; ask with tf ask");
    }
    if let Some(b) = &e.browser {
        if !matches!(b.as_str(), "" | "off" | "chrome") {
            bail!("unknown browser {b:?}; allowed: off, chrome (\"\" = the project's setting)");
        }
    }
    let status = c.status();
    if (e.model.is_some() || e.effort.is_some() || e.repos.is_some()) && !matches!(status.as_str(), "backlog" | "todo") {
        bail!("{id} is {}: model, effort and repos can be changed only in Backlog or ToDo", model::label(&status));
    }
    if let Some(m) = &e.model {
        if !MODELS.contains(&m.as_str()) {
            bail!("unknown model {m:?}; allowed: {}", MODELS.join(", "));
        }
    }
    if let Some(f) = &e.effort {
        if !EFFORTS.contains(&f.as_str()) {
            bail!("unknown effort {f:?}; allowed: {}", EFFORTS.join(", "));
        }
    }
    if matches!(&e.title, Some(x) if x.trim().is_empty()) {
        bail!("the title cannot be empty");
    }
    let cur_desc = c.section("Description").unwrap_or_default();
    if let Some(exp) = &e.expect_desc {
        if exp.trim() != cur_desc.trim() {
            bail!("{id}: the description changed while you were editing; nothing saved (open the editor again)");
        }
    }
    let mut changed: Vec<String> = vec![];
    let c = t.get_mut(&id)?;
    if let Some(x) = e.title.as_deref().map(str::trim) {
        if c.title() != x {
            c.front.set("title", x);
            changed.push("title".into());
        }
    }
    if let Some(d) = e.desc.as_deref().map(str::trim) {
        if d != cur_desc.trim() {
            c.set_section("Description", d);
            changed.push("description".into());
        }
    }
    if let Some(m) = &e.model {
        if c.front.get("lead_model").as_deref() != Some(m) {
            c.front.set("lead_model", m);
            c.front.set_raw("lead_model_pinned", "yes");
            changed.push(format!("model → {m}"));
        } else if c.front.get("lead_model_pinned").as_deref() != Some("yes") {
            c.front.set_raw("lead_model_pinned", "yes");
            changed.push(format!("model {m} pinned"));
        }
    }
    if let Some(f) = &e.effort {
        if c.front.get("lead_effort").unwrap_or_else(|| "default".into()) != *f {
            c.front.set("lead_effort", f);
            c.front.set_raw("lead_effort_pinned", "yes");
            changed.push(format!("effort → {f}"));
        } else if c.front.get("lead_effort_pinned").as_deref() != Some("yes") {
            c.front.set_raw("lead_effort_pinned", "yes");
            changed.push(format!("effort {f} pinned"));
        }
    }
    if let Some(b) = &e.base {
        let b = clean_base(b)?;
        if c.front.get("base").unwrap_or_default() != b {
            c.front.set("base", &b);
            changed.push(if b.is_empty() { "base → default branch".into() } else { format!("base → {b}") });
        }
    }
    if let Some(b) = &e.browser {
        if c.front.get("browser").unwrap_or_default() != *b {
            c.front.set("browser", b);
            changed.push(if b.is_empty() { "browser → project setting".into() } else { format!("browser → {b}") });
        }
    }
    if let Some(r) = &e.repos {
        if c.front.get_list("repos") != *r {
            c.front.set_list("repos", r);
            changed.push(if r.is_empty() { "repos → all".into() } else { format!("repos → {}", r.join(", ")) });
        }
    }
    if changed.is_empty() {
        return Ok(format!("{id}: nothing changed"));
    }
    let line = format!("edited {}", changed.join(" / "));
    hist(c, who, &line);
    t.save(&id)?;
    Ok(format!("{id}: {line}"))
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tracker(name: &str, status: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-edit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(
            dir.join("tasks/T-1.md"),
            format!("---\nid: T-1\ntitle: \"t\"\nstatus: {status}\nlead_model: sonnet\n---\n\n## Description\nold\n\n## Acceptance\n- [ ] a\n\n## Plan\nthe plan\n\n## History\n- x\n"),
        )
        .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        let project = tf_core::store::Project { name: "x".into(), dir, path: None, card: pc };
        Tracker::load(project).unwrap()
    }

    fn reload(t: &Tracker) -> Tracker {
        Tracker::load(t.project.clone()).unwrap()
    }

    #[test]
    fn round_trip_keeps_other_sections() {
        let mut t = tracker("rt", "todo");
        let e = TaskEdit {
            title: Some("new title".into()),
            desc: Some("new\nmulti line".into()),
            model: Some("opus".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        edit_task(&mut t, "t-1", &e, "you").unwrap();
        let t = reload(&t);
        let c = t.get("T-1").unwrap();
        assert_eq!(c.title(), "new title");
        assert_eq!(c.section("Description").unwrap(), "new\nmulti line");
        assert_eq!(c.front.get("lead_model").as_deref(), Some("opus"));
        assert_eq!(c.front.get("lead_effort").as_deref(), Some("high"));
        assert_eq!(c.section("Acceptance").unwrap(), "- [ ] a");
        assert_eq!(c.section("Plan").unwrap(), "the plan");
        let h = c.section("History").unwrap();
        assert!(h.starts_with("- x"));
        assert!(h.contains("you: edited title / description / model → opus / effort → high"), "{h}");
    }

    #[test]
    fn description_only_in_any_status_but_model_only_early() {
        let mut t = tracker("st", "in_progress");
        let d = TaskEdit { desc: Some("better".into()), ..Default::default() };
        edit_task(&mut t, "T-1", &d, "you").unwrap();
        assert_eq!(t.get("T-1").unwrap().section("Description").unwrap(), "better");
        let m = TaskEdit { model: Some("opus".into()), ..Default::default() };
        assert!(edit_task(&mut t, "T-1", &m, "you").is_err());
        let f = TaskEdit { effort: Some("low".into()), ..Default::default() };
        assert!(edit_task(&mut t, "T-1", &f, "you").is_err());
    }

    #[test]
    fn base_is_edited_in_any_status_and_cleaned() {
        let mut t = tracker("base", "review");
        let e = TaskEdit { base: Some("origin/release/1.2".into()), ..Default::default() };
        edit_task(&mut t, "T-1", &e, "you").unwrap();
        let t = reload(&t);
        assert_eq!(t.get("T-1").unwrap().front.get("base").as_deref(), Some("release/1.2"));
        assert!(t.get("T-1").unwrap().section("History").unwrap().contains("edited base → release/1.2"));
        assert!(clean_base("a b").is_err() && clean_base("-x").is_err());
        assert_eq!(clean_base("").unwrap(), "");
    }

    #[test]
    fn browser_is_set_by_the_human_only() {
        let mut t = tracker("browser", "in_progress");
        let e = TaskEdit { browser: Some("chrome".into()), ..Default::default() };
        assert!(edit_task(&mut t, "T-1", &e, "lead").is_err());
        edit_task(&mut t, "T-1", &e, "you").unwrap();
        assert_eq!(reload(&t).get("T-1").unwrap().front.get("browser").as_deref(), Some("chrome"));
        assert!(edit_task(&mut t, "T-1", &TaskEdit { browser: Some("firefox".into()), ..Default::default() }, "you").is_err());
    }

    #[test]
    fn new_card_records_the_filing_session() {
        let mut t = tracker("createdby", "backlog");
        let id = t
            .create(tf_core::store::NewTask {
                title: "n".into(),
                author: "main(portability)".into(),
                created_by: "x/portability · claude 3f2a9c1de5".into(),
                ..Default::default()
            })
            .unwrap();
        let c = t.get(&id).unwrap();
        assert_eq!(c.front.get("created_by").as_deref(), Some("x/portability · claude 3f2a9c1de5"));
        assert!(c.section("History").unwrap().contains("main(portability): created"));
        assert_eq!(created_by_label(c, &[]).unwrap(), "created by x/portability (claude 3f2a9c1d)");
        let id = t.create(tf_core::store::NewTask { title: "n".into(), author: "main".into(), ..Default::default() }).unwrap();
        assert!(t.get(&id).unwrap().front.get("created_by").is_none());
        assert!(created_by_label(t.get(&id).unwrap(), &[]).is_none());
    }

    #[test]
    fn repos_are_set_before_the_lead_starts() {
        let mut t = tracker("repos", "backlog");
        let e = TaskEdit { repos: Some(vec!["a".into(), "b".into()]), ..Default::default() };
        edit_task(&mut t, "T-1", &e, "you").unwrap();
        assert_eq!(reload(&t).get("T-1").unwrap().front.get_list("repos"), vec!["a", "b"]);
        edit_task(&mut t, "T-1", &TaskEdit { repos: Some(vec![]), ..Default::default() }, "you").unwrap();
        assert!(reload(&t).get("T-1").unwrap().front.get_list("repos").is_empty());
        // tf new --repos
        let id = t
            .create(tf_core::store::NewTask { title: "x".into(), repos: vec!["a".into()], author: "you".into(), ..Default::default() })
            .unwrap();
        assert_eq!(reload(&t).get(&id).unwrap().front.get_list("repos"), vec!["a"]);
        let mut t = tracker("repos2", "in_progress");
        assert!(edit_task(&mut t, "T-1", &e, "you").is_err());
    }

    #[test]
    fn rejects_bad_values_and_noop() {
        let mut t = tracker("bad", "backlog");
        assert!(edit_task(&mut t, "T-1", &TaskEdit { model: Some("gpt".into()), ..Default::default() }, "you").is_err());
        assert!(edit_task(&mut t, "T-1", &TaskEdit { effort: Some("huge".into()), ..Default::default() }, "you").is_err());
        assert!(edit_task(&mut t, "T-1", &TaskEdit { title: Some("  ".into()), ..Default::default() }, "you").is_err());
        let r = edit_task(&mut t, "T-1", &TaskEdit { desc: Some("old".into()), model: Some("sonnet".into()), ..Default::default() }, "you")
            .unwrap();
        // the same model is not a change, but it pins it (auto model selection leaves it alone)
        assert!(r.contains("model sonnet pinned"));
        let r = edit_task(&mut t, "T-1", &TaskEdit { desc: Some("old".into()), model: Some("sonnet".into()), ..Default::default() }, "you")
            .unwrap();
        assert!(r.contains("nothing changed"));
    }

    #[test]
    fn refused_while_lead_runs() {
        let mut t = tracker("run", "in_progress");
        let dir = t.project.runs_dir().join("T-1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("lead.pid"), format!("{}\n", std::process::id())).unwrap();
        let e = TaskEdit { desc: Some("x".into()), ..Default::default() };
        let err = edit_task(&mut t, "T-1", &e, "you").unwrap_err().to_string();
        assert!(err.contains("lead is running"), "{err}");
        assert_eq!(t.get("T-1").unwrap().section("Description").unwrap(), "old");
    }

    #[test]
    fn title_is_edited_while_lead_runs_and_keeps_its_writes() {
        let mut t = tracker("runtitle", "in_progress");
        let dir = t.project.runs_dir().join("T-1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("lead.pid"), format!("{}\n", std::process::id())).unwrap();
        // the lead writes the card after this tracker loaded it
        let mut other = Tracker::load(t.project.clone()).unwrap();
        other.get_mut("T-1").unwrap().set_section("Plan", "lead's new plan");
        other.save("T-1").unwrap();
        let e = TaskEdit { title: Some("new title".into()), ..Default::default() };
        edit_task(&mut t, "T-1", &e, "you").unwrap();
        let t2 = Tracker::load(t.project.clone()).unwrap();
        let c = t2.get("T-1").unwrap();
        assert_eq!(c.title(), "new title");
        assert_eq!(c.section("Plan").unwrap(), "lead's new plan");
        assert!(c.section("History").unwrap().contains("you: edited title"));
        // title with something else is still refused
        let e = TaskEdit { title: Some("x".into()), model: Some("opus".into()), ..Default::default() };
        assert!(edit_task(&mut t, "T-1", &e, "you").unwrap_err().to_string().contains("lead is running"));
        let e = TaskEdit { title: Some("x".into()), desc: Some("d".into()), ..Default::default() };
        assert!(edit_task(&mut t, "T-1", &e, "you").is_err());
        assert!(edit_task(&mut t, "T-1", &TaskEdit { title: Some(" ".into()), ..Default::default() }, "you").is_err());
    }

    #[test]
    fn stale_description_is_refused() {
        let mut t = tracker("stale", "todo");
        let e = TaskEdit { desc: Some("mine".into()), expect_desc: Some("something else".into()), ..Default::default() };
        let err = edit_task(&mut t, "T-1", &e, "you").unwrap_err().to_string();
        assert!(err.contains("changed while"), "{err}");
        let ok = TaskEdit { desc: Some("mine".into()), expect_desc: Some("old".into()), ..Default::default() };
        edit_task(&mut t, "T-1", &ok, "you").unwrap();
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tracker(name: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-archive-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(
            dir.join("tasks/T-1.md"),
            "---\nid: T-1\ntitle: \"old\"\nstatus: done\noutcome: success\n---\n\n## History\n- 01-05 10:00 you: Review → Done: accepted\n",
        )
        .unwrap();
        fs::write(dir.join("tasks/T-2.md"), "---\nid: T-2\ntitle: \"blocked\"\nstatus: todo\nblocked_by: [T-1]\n---\n\n## History\n")
            .unwrap();
        let pc = Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        let project = tf_core::store::Project { name: "x".into(), dir, path: None, card: pc };
        Tracker::load(project).unwrap()
    }

    #[test]
    fn archive_unarchive_and_reopen() {
        let mut t = tracker("a");
        assert_eq!(archive_old(&mut t, "tf").unwrap(), vec!["T-1"]);
        assert!(archive_old(&mut t, "tf").unwrap().is_empty());
        assert_eq!(t.listed().count(), 1);
        assert_eq!(t.archived().count(), 1);
        // still known: blockers count as done, ids are not reused, the file is on disk and reloads archived
        assert!(t.open_blockers(t.get("T-2").unwrap()).is_empty());
        assert!(t.get("T-1").unwrap().section("History").unwrap().lines().last().unwrap().ends_with("tf: archived"));
        let t2 = Tracker::load(t.project.clone()).unwrap();
        assert_eq!(t2.archived().count(), 1);
        unarchive(&mut t, "T-1", "you").unwrap();
        assert_eq!(t.listed().count(), 2);
        assert!(unarchive(&mut t, "T-1", "you").is_err());
        assert!(archive_old(&mut t, "tf").unwrap().is_empty(), "the clock restarts after unarchive");
        // reopening an archived task unarchives it
        let mut t = tracker("b");
        archive_old(&mut t, "tf").unwrap();
        reopen(&mut t, "T-1", "todo", "you", None).unwrap();
        assert_eq!(t.archived().count(), 0);
        assert!(t.get("T-1").unwrap().section("History").unwrap().contains("unarchived"));
        // setting off disables
        let mut t = tracker("c");
        t.project.card.front.set_raw("archive_after", "off");
        assert!(archive_old(&mut t, "tf").unwrap().is_empty());
    }
}
