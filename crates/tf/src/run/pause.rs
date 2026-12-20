#![allow(unused_imports)]
use super::*;

pub(super) fn runs_dir(t: &Tracker, id: &str) -> PathBuf {
    t.project.runs_dir().join(id)
}

pub(super) fn pid_path(t: &Tracker, id: &str) -> PathBuf {
    runs_dir(t, id).join("lead.pid")
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // signal 0: existence check only; EPERM still means the process exists
    let r = unsafe { libc::kill(pid as i32, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Pid of the task's lead if one is running right now (stale pid files are ignored).
pub fn running_lead(t: &Tracker, id: &str) -> Option<u32> {
    let pid: u32 = fs::read_to_string(pid_path(t, id)).ok()?.trim().parse().ok()?;
    pid_alive(pid).then_some(pid)
}

pub(super) fn pause_path(t: &Tracker, id: &str) -> PathBuf {
    runs_dir(t, id).join("pause")
}

pub fn pause_requested(t: &Tracker, id: &str) -> bool {
    pause_path(t, id).exists()
}

/// A pause request with no live run behind it. It is real (the task goes to Backlog, History
/// "paused while waiting to start") when it is newer than the last state of the previous run;
/// older than that it is a leftover of a killed run and is just dropped. Returns true when paused.
pub fn settle_pause(t: &mut Tracker, id: &str) -> Result<bool> {
    let pp = pause_path(t, id);
    let Ok(meta) = fs::metadata(&pp) else { return Ok(false) };
    if crate::phase::run_alive(t, id) || running_lead(t, id).is_some() {
        return Ok(false);
    }
    let asked = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let last = crate::phase::read(t, id).map(|p| p.updated);
    let _ = fs::remove_file(&pp);
    if !last.is_some_and(|l| asked >= l) {
        return Ok(false);
    }
    let mut t2 = Tracker::load(t.project.clone())?;
    let c = t2.get_mut(id)?;
    if !matches!(c.status().as_str(), "todo" | "in_progress") {
        return Ok(false);
    }
    crate::ops::set_status_auto(c, "backlog");
    c.front.set_raw("prep", "");
    c.append("History", &format!("- {} tf: paused while waiting to start; status Backlog, resume: ToDo", now_short()));
    t2.save(id)?;
    crate::phase::clear(t, id);
    Ok(true)
}

/// Asks the running lead to stop at the next safe point (see `SafePoints`).
pub fn request_pause(t: &Tracker, id: &str) -> Result<()> {
    fs::create_dir_all(runs_dir(t, id))?;
    fs::write(pause_path(t, id), format!("{}\n", now_short()))?;
    Ok(())
}

/// A pause request made while the run was still preparing: the lead must not start. Consumes the
/// request; the task goes to Backlog (if it is ToDo / In Progress) with a History line.
pub(super) fn paused_during_prep(t: &mut Tracker, id: &str) -> Result<bool> {
    if !pause_path(t, id).exists() {
        return Ok(false);
    }
    paused_during_prep_forced(t, id)
}

pub(super) fn paused_during_prep_forced(t: &mut Tracker, id: &str) -> Result<bool> {
    let _ = fs::remove_file(pause_path(t, id));
    let mut t2 = Tracker::load(t.project.clone())?;
    let c = t2.get_mut(id)?;
    c.front.set_raw("prep", "");
    if matches!(c.status().as_str(), "todo" | "in_progress") {
        crate::ops::set_status_auto(c, "backlog");
    }
    c.append("History", &format!("- {} tf: paused before the lead started (during preparation)", now_short()));
    t2.save(id)?;
    println!("\n{id}: paused before the lead started, Backlog");
    Ok(true)
}

/// After a pause stop the task goes to Backlog only if it is still In Progress; a lead that already
/// handed off (needs_input / impediment / review) keeps that status.
pub(super) fn pause_applies(status: &str) -> bool {
    status == "in_progress"
}

#[cfg(test)]
mod pause_prep_tests {
    use super::*;

    pub(super) fn setup() -> (Tracker, String) {
        let dir = std::env::temp_dir().join(format!("tf-pauseprep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tasks")).unwrap();
        let card = tf_core::Card::parse(dir.join("PROJECT.md"), "---\nname: p\n---\n").unwrap();
        let project = Project { name: "p".into(), dir: dir.clone(), path: None, card };
        fs::write(dir.join("tasks/T-1.md"), "---\nid: T-1\ntitle: x\nstatus: in_progress\nprep: preparing\n---\n\n## History\n").unwrap();
        (Tracker::load(project).unwrap(), "T-1".into())
    }

    #[test]
    pub(super) fn pause_during_preparation_goes_to_backlog() {
        let (mut t, id) = setup();
        assert!(!paused_during_prep(&mut t, &id).unwrap(), "no request, no pause");
        request_pause(&t, &id).unwrap();
        assert!(paused_during_prep(&mut t, &id).unwrap());
        let t2 = Tracker::load(t.project.clone()).unwrap();
        let c = t2.get(&id).unwrap();
        assert_eq!(c.status(), "backlog");
        assert!(c.front.get("prep").unwrap_or_default().is_empty());
        assert!(!pause_requested(&t2, &id), "request consumed");
    }
}
