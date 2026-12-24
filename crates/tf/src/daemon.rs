//! `tf daemon`: the dispatcher. Watches every project's tracker and starts leads (`tf run`) when
//! tasks are ready, resumes them after an answer or a fixed impediment, restarts crashed ones, and
//! runs the delivery phase after accept. Installed as a launchd agent so it survives closed terminals.

use crate::adapters::{Procs, RealProcs};
use crate::dispatch_events::{self as events, Event};
use crate::run::{after_accept_steps, lead_limit, pid_alive, running_lead};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::Duration;
use tf_core::store::{self, now_short};
use tf_core::{list_projects, Tracker};

pub(crate) const LABEL: &str = "dev.taskflow.tfd";
const POLL: Duration = Duration::from_secs(3);
/// After this many lead runs in a row that end without a hand-off, the task goes to Impediment.
const MAX_NO_HANDOFF: u32 = 2;

fn pid_file() -> PathBuf {
    store::home().join("tfd.pid")
}
/// The build (`tf --version` string) the running dispatcher was started from.
fn build_file() -> PathBuf {
    store::home().join("tfd.build")
}
fn log_file() -> PathBuf {
    store::home().join("tfd.log")
}
fn plist_path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

/// Build recorded by the running dispatcher; None if it is not running or predates the record.
pub fn daemon_build() -> Option<String> {
    daemon_pid()?;
    fs::read_to_string(build_file()).ok().map(|s| s.trim().to_string())
}

/// Is a dispatcher running from another build than the installed tf? (A record-less one counts as older.)
pub fn daemon_outdated() -> bool {
    daemon_pid().is_some() && daemon_build().as_deref() != Some(crate::restart::installed_build().as_str())
}

pub fn daemon_pid() -> Option<u32> {
    let pid: u32 = fs::read_to_string(pid_file()).ok()?.trim().parse().ok()?;
    pid_alive(pid).then_some(pid)
}

fn log(msg: &str) {
    println!("{} {msg}", store::now_full());
}

pub(crate) fn log_line(msg: &str) {
    log(msg);
}

/// The projects the dispatcher starts runs in: the active ones.
fn dispatched(home: &std::path::Path) -> Result<Vec<tf_core::Project>> {
    store::list_projects_in(home)
}

/// What a project wants to run, in order: delivery after accept, resume in-progress tasks, start
/// ready ones.
fn run_queue(t: &Tracker) -> Vec<(String, Kind)> {
    let mut queue = vec![];
    for c in t.tasks() {
        let id = c.id();
        if c.status() == "done" && c.front.get("delivered").is_none() && !after_accept_steps(t, &id).is_empty() {
            queue.push((id, Kind::Delivery));
        }
    }
    for c in t.tasks() {
        if c.status() == "in_progress" && t.open_blockers(c).is_empty() {
            queue.push((c.id(), Kind::Lead));
        }
    }
    for c in t.ready() {
        queue.push((c.id(), Kind::Lead));
    }
    queue
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Lead,
    Delivery,
}

struct Job {
    child: Child,
    kind: Kind,
    /// started with the browser (holds the machine-wide browser lock while it runs)
    chrome: bool,
}

#[derive(Default)]
struct Dispatcher {
    /// (project, task id) → the `tf run` child we started
    jobs: HashMap<(String, String), Job>,
    /// consecutive lead runs that ended without a hand-off
    no_handoff: HashMap<(String, String), u32>,
    /// last decision logged per task, so the log has one line per change, not one per tick
    decided: HashMap<(String, String), String>,
    /// last time old closed tasks were archived (at start, then hourly)
    last_archive: Option<std::time::Instant>,
    /// what the status file says now (written only when it changes)
    status: events::Status,
    /// the usage limit last announced as an event (its end), so it is said once
    limit_said: Option<u64>,
    /// the same per account (several accounts): name -> end of the limit announced
    accounts_said: std::collections::HashMap<String, u64>,
    /// the PR watcher (tasks in Review with a PR on GitHub)
    pr: std::sync::Arc<std::sync::Mutex<crate::prwatch::Watcher>>,
    /// a PR poll is running on its own thread (gh can be slow: it must never hold the dispatch loop)
    pr_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Takes an exclusive lock on `tfd.lock` for the life of the process. False: another dispatcher holds it.
fn take_lock() -> Result<bool> {
    use std::os::unix::io::AsRawFd;
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(store::home().join("tfd.lock"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(false);
    }
    std::mem::forget(f); // keeps the lock until the process ends
    Ok(true)
}

/// config.yml may hold account tokens: a wider mode is taken away. Returns the line to log
/// (never any content); a failure does not stop the dispatcher.
fn tighten_config(home: &std::path::Path) -> Option<String> {
    match store::tighten_private(&home.join("config.yml")) {
        Ok(true) => Some("config.yml was readable by others: mode set to 0600".into()),
        Ok(false) => None,
        Err(e) => Some(format!("could not set config.yml to 0600: {e}")),
    }
}

pub fn run_forever() -> Result<()> {
    fs::create_dir_all(store::home())?;
    // Several `tf` calls can start a dispatcher at once. Only the one that gets the lock goes on;
    // the others exit silently (the check of the pid file alone is not atomic).
    if !take_lock()? {
        return Ok(());
    }
    // build first: whoever sees the new pid can rely on the build record
    fs::write(build_file(), format!("{}\n", env!("TF_VERSION")))?;
    fs::write(pid_file(), format!("{}\n", std::process::id()))?;
    log(&format!("tf daemon started (pid {}), home {}", std::process::id(), store::home().display()));
    if let Some(line) = tighten_config(&store::home()) {
        log(&line);
    }
    events::trim();
    events::emit(Event::new("system", format!("dispatcher started (build {}, pid {})", env!("TF_VERSION"), std::process::id())));
    let mut d = Dispatcher {
        status: events::Status {
            build: env!("TF_VERSION").into(),
            pid: std::process::id(),
            started: crate::phase::now(),
            next: String::new(),
        },
        ..Default::default()
    };
    loop {
        if d.last_archive.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(3600)) {
            d.last_archive = Some(std::time::Instant::now());
            crate::ops::archive_all("tf");
            events::trim();
        }
        if let Err(e) = d.tick() {
            log(&format!("error: {e:#}"));
            events::emit(Event::new("error", format!("error: {e:#}")));
        }
        d.publish_status();
        std::thread::sleep(POLL);
    }
}

impl Dispatcher {
    fn tick(&mut self) -> Result<()> {
        let _s = tf_core::trace::span("daemon.tick").min_ms(100);
        self.reap()?;
        // a backup restore is swapping files: no new leads, no backup, until its lock goes
        if crate::backup_auto::restore_in_progress() {
            return Ok(());
        }
        crate::update::spawn_check();
        crate::backup_auto::spawn_daily();
        self.say_limit();
        self.poll_prs();
        for p in dispatched(&store::home())? {
            let t = Tracker::load(p.clone())?;
            let name = p.name.clone();
            let max = lead_limit(&p);

            let busy = |id: &str, jobs: &HashMap<(String, String), Job>| {
                jobs.contains_key(&(name.clone(), id.to_string())) || running_lead(&t, id).is_some()
            };
            let mut live = t.tasks().filter(|c| busy(&c.id(), &self.jobs)).count();

            let mut waiting: Vec<String> = vec![];
            for (id, kind) in run_queue(&t) {
                if busy(&id, &self.jobs) {
                    continue;
                }
                // a pause request with no run behind it: apply it (or drop it if it is a leftover)
                if kind == Kind::Lead && crate::run::pause_requested(&t, &id) {
                    let mut tm = Tracker::load(p.clone())?;
                    if crate::run::settle_pause(&mut tm, &id)? {
                        self.decide(&name, &id, "paused while waiting to start: not started");
                        continue;
                    }
                }
                // the usage limit is account-wide: nothing starts in any project until the reset
                let chrome = t.get(&id).map(|c| crate::browser::needs_chrome(c, &t.project.card)).unwrap_or(false);
                if let Some(why) = crate::accounts::wait_reason(chrome) {
                    if kind == Kind::Lead {
                        // the interrupted task already says "waiting for usage limit"; the others queue
                        if crate::phase::read(&t, &id).is_none_or(|ph| ph.phase != crate::phase::LIMIT) {
                            self.queued(&t, &name, &id, &why);
                        }
                        waiting.push(id);
                    }
                    continue;
                }
                if live >= max {
                    if kind == Kind::Lead {
                        let who = t.tasks().map(|c| c.id()).filter(|i| i != &id && busy(i, &self.jobs)).collect::<Vec<_>>();
                        let why = if crate::run::in_place(&p) {
                            format!("workspace in_place: {} is running", who.join(", "))
                        } else {
                            format!("max_leads {live}/{max}")
                        };
                        self.queued(&t, &name, &id, &why);
                        waiting.push(id);
                    }
                    continue;
                }
                // one lead at a time may have the user's Chrome: the others wait, without starting
                let chrome = kind == Kind::Lead && t.get(&id).is_ok_and(|c| crate::browser::effective(c, &t.project.card));
                if chrome && (crate::browser::holder().is_some() || self.jobs.values().any(|j| j.chrome)) {
                    let h = crate::browser::holder().unwrap_or_else(|| "another run".into());
                    self.queued(&t, &name, &id, &format!("waiting for browser (held by {h})"));
                    waiting.push(id);
                    continue;
                }
                let key = (name.clone(), id.clone());
                if kind == Kind::Lead && self.no_handoff.get(&key).copied().unwrap_or(0) >= MAX_NO_HANDOFF {
                    self.no_handoff.remove(&key);
                    self.to_impediment(&t, &id)?;
                    continue;
                }
                self.spawn(&name, &id, kind, chrome)?;
                live += 1;
            }
            // a task that is no longer waiting must not keep a "queued" state
            for c in t.tasks() {
                let id = c.id();
                if !waiting.contains(&id)
                    && !self.jobs.contains_key(&(name.clone(), id.clone()))
                    && crate::phase::read(&t, &id).is_some_and(|p| p.phase == crate::phase::QUEUED || p.phase == crate::phase::LIMIT)
                {
                    crate::phase::clear(&t, &id);
                }
            }
        }
        Ok(())
    }

    /// Starts one PR watcher pass on its own thread, unless the last one is still running.
    fn poll_prs(&mut self) {
        use std::sync::atomic::Ordering;
        if self.pr_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (w, busy) = (self.pr.clone(), self.pr_busy.clone());
        std::thread::spawn(move || {
            if let Ok(mut w) = w.lock() {
                if let Err(e) = w.tick(&crate::prwatch::GhApi, crate::phase::now()) {
                    log(&format!("pr watch: {e:#}"));
                }
            }
            busy.store(false, Ordering::SeqCst);
        });
    }

    /// One event when a usage limit starts to hold ("rate limited until 17:00").
    fn say_limit(&mut self) {
        let (accs, strat) = crate::accounts::load();
        if accs.len() > 1 {
            let lim = crate::accounts::limited_set(&accs);
            for (i, a) in accs.iter().enumerate() {
                match crate::limit::active_for(&a.name) {
                    Some(l) if self.accounts_said.get(&a.name) != Some(&l.until) => {
                        self.accounts_said.insert(a.name.clone(), l.until);
                        let using = match crate::accounts::pick(strat, &accs, &lim, false, 0) {
                            crate::accounts::Pick::Use(j) if j != i => format!("using {}", accs[j].name),
                            _ => "no other account is free".to_string(),
                        };
                        events::emit(Event::new("limit", format!("limit on {} until {}, {using}", a.name, crate::limit::clock(l.until))));
                    }
                    None if self.accounts_said.remove(&a.name).is_some() => {
                        events::emit(Event::new("limit", format!("limit on {} is over", a.name)));
                    }
                    _ => {}
                }
            }
            return;
        }
        match crate::limit::active() {
            Some(l) if self.limit_said != Some(l.until) => {
                self.limit_said = Some(l.until);
                events::emit(Event::new("limit", format!("rate limited until {}: nothing starts before", crate::limit::clock(l.until))));
            }
            None if self.limit_said.is_some() => {
                self.limit_said = None;
                events::emit(Event::new("limit", "usage limit is over: starting leads again"));
            }
            _ => {}
        }
    }

    /// Writes the status file when what it says changed (uptime is derived from `started`).
    fn publish_status(&mut self) {
        let next = match self.last_archive {
            Some(t) => {
                let left = 3600u64.saturating_sub(t.elapsed().as_secs());
                format!("archive old tasks at {}", crate::limit::clock(crate::phase::now() + left))
            }
            None => String::new(),
        };
        let next = if crate::accounts::load().0.len() > 1 {
            match crate::accounts::wait_reason(false) {
                Some(why) => format!("leads can start again ({})", why.trim_start_matches("usage limit ")),
                None => next,
            }
        } else {
            match crate::limit::active() {
                Some(l) => format!("leads can start again at {}", crate::limit::clock(l.until)),
                None => next,
            }
        };
        if next != self.status.next || !std::path::Path::new(&events::status_path()).exists() {
            self.status.next = next;
            events::write_status(&self.status);
        }
    }

    /// The task is ready but cannot start: say why in its state file (the board shows it) and, when
    /// the reason changed, in the dispatcher log.
    fn queued(&mut self, t: &Tracker, project: &str, id: &str, why: &str) {
        let same =
            crate::phase::read(t, id).is_some_and(|p| p.phase == crate::phase::QUEUED && p.detail == why && p.pid == std::process::id());
        if !same {
            crate::phase::write(t, id, crate::phase::QUEUED, why, std::process::id(), 0);
        }
        self.decide(project, id, &format!("queued: {why}"));
    }

    /// One log line per decision about a ready task, only when it differs from the last one.
    fn decide(&mut self, project: &str, id: &str, what: &str) {
        let key = (project.to_string(), id.to_string());
        if self.decided.get(&key).map(String::as_str) != Some(what) {
            log(&format!("{project} {id}: {what}"));
            events::emit(Event::new(if what.starts_with("queued") { "queue" } else { "lead" }, format!("{id}: {what}")).task(project, id));
            self.decided.insert(key, what.to_string());
        }
    }

    fn spawn(&mut self, project: &str, id: &str, kind: Kind, chrome: bool) -> Result<()> {
        let exe = std::env::current_exe()?;
        let out = fs::OpenOptions::new().create(true).append(true).open(log_file())?;
        let (so, se) = (out.try_clone()?, out);
        let child = RealProcs
            .spawn_with(exe.as_os_str(), &mut |cmd| {
                cmd.args(["-p", project, "run", id, "-q"]);
                if kind == Kind::Delivery {
                    cmd.arg("--deliver");
                }
                cmd.stdin(Stdio::null()).stdout(so.try_clone().unwrap()).stderr(se.try_clone().unwrap());
            })
            .context("failed to start tf run")?;
        let what = if kind == Kind::Delivery { "delivery" } else { "lead" };
        log(&format!("{project} {id}: started {what} (pid {})", child.id()));
        events::emit(
            Event::new(if kind == Kind::Delivery { "delivery" } else { "lead" }, format!("started {what} for {id}")).task(project, id),
        );
        self.decided.remove(&(project.to_string(), id.to_string()));
        self.jobs.insert((project.to_string(), id.to_string()), Job { child, kind, chrome });
        Ok(())
    }

    /// Collect finished `tf run` children and count runs that ended without a hand-off.
    fn reap(&mut self) -> Result<()> {
        let mut done = vec![];
        for (key, job) in self.jobs.iter_mut() {
            if let Some(st) = job.child.try_wait()? {
                done.push((key.clone(), job.kind, st));
            }
        }
        for ((project, id), kind, st) in done {
            self.jobs.remove(&(project.clone(), id.clone()));
            let status =
                list_projects()?.into_iter().find(|p| p.name == project).and_then(|p| Tracker::load(p).ok()).and_then(|t| t.status_of(&id));
            let key = (project.clone(), id.clone());
            if counts_as_no_handoff(kind, status.as_deref(), crate::accounts::any_limited()) {
                *self.no_handoff.entry(key).or_insert(0) += 1;
            } else if !(kind == Kind::Lead && status.as_deref() == Some("in_progress")) {
                self.no_handoff.remove(&key);
            }
            let status = status.unwrap_or_default();
            log(&format!("{project} {id}: run finished ({st}), status {status}"));
            let what = if kind == Kind::Delivery { "delivery" } else { "lead" };
            let how = if st.success() { "finished" } else { "failed" };
            events::emit(
                Event::new(what, format!("{what} for {id} {how}, task is now {}", if status.is_empty() { "unknown" } else { &status }))
                    .task(&project, &id),
            );
        }
        Ok(())
    }

    fn to_impediment(&self, t: &Tracker, id: &str) -> Result<()> {
        let mut t = Tracker::load(t.project.clone())?;
        let c = t.get_mut(id)?;
        crate::ops::set_status_auto(c, "impediment");
        c.append(
            "History",
            &format!(
                "- {} tf: In Progress → Impediment: the lead stopped {MAX_NO_HANDOFF} times in a row without a hand-off; see tf log {id}",
                now_short()
            ),
        );
        t.save(id)?;
        log(&format!("{} {id}: → impediment (no hand-off)", t.project.name));
        events::emit(
            Event::new("lead", format!("{id} → Impediment: the lead stopped {MAX_NO_HANDOFF} times without a hand-off"))
                .task(&t.project.name, id),
        );
        Ok(())
    }
}

/// A lead run that ended with the task still In Progress is a stop without a hand-off, unless the
/// account's usage limit is what stopped it.
fn counts_as_no_handoff(kind: Kind, status: Option<&str>, limited: bool) -> bool {
    kind == Kind::Lead && status == Some("in_progress") && !limited
}

pub(crate) fn uid() -> Result<String> {
    let o = RealProcs.output_with("id".as_ref(), &mut |c| {
        c.arg("-u");
    })?;
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn install() -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let path = std::env::var("PATH").unwrap_or_default();
    let home = store::home();
    fs::create_dir_all(&home)?;
    let mut env = format!("<key>PATH</key><string>{}</string>", xml_escape(&path));
    if std::env::var("TASKFLOW_HOME").is_ok() {
        env.push_str(&format!("<key>TASKFLOW_HOME</key><string>{}</string>", xml_escape(&home.display().to_string())));
    }
    let log = xml_escape(&log_file().display().to_string());
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>AbandonProcessGroup</key><true/>
  <key>EnvironmentVariables</key><dict>{env}</dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = xml_escape(&exe.display().to_string()),
    );
    let pp = plist_path();
    fs::create_dir_all(pp.parent().unwrap())?;
    let gui = format!("gui/{}/{LABEL}", uid()?);
    let _ = RealProcs.status_with("launchctl".as_ref(), &mut |c| {
        c.args(["bootout", &gui]).stderr(Stdio::null());
    });
    fs::write(&pp, plist)?;
    let domain = format!("gui/{}", uid()?);
    let st = RealProcs.status_with("launchctl".as_ref(), &mut |c| {
        c.args(["bootstrap", &domain, &pp.display().to_string()]);
    })?;
    if !st.success() {
        bail!("launchctl bootstrap failed ({st})");
    }
    println!("installed {} → tf daemon runs at login; log: {}", pp.display(), log_file().display());
    Ok(())
}

/// Is the dispatcher installed as a launchd agent (then launchd restarts it if killed)?
pub fn installed() -> bool {
    plist_path().exists()
}

/// Starts `tf daemon run` in the background, detached from the terminal. It runs until `tf daemon
/// stop`, logout or reboot; `tf daemon install` is the way to have it start at login.
/// Returns the pid and, if this call started it, the child (the caller reaps it).
pub fn start() -> Result<(u32, Option<Child>)> {
    use std::os::unix::process::CommandExt;
    if let Some(pid) = daemon_pid() {
        return Ok((pid, None));
    }
    if installed() {
        let gui = format!("gui/{}/{LABEL}", uid()?);
        let _ = RealProcs.status_with("launchctl".as_ref(), &mut |c| {
            c.args(["kickstart", &gui]);
        });
        std::thread::sleep(Duration::from_millis(500));
        return daemon_pid().map(|p| (p, None)).context("launchd agent is installed but not running; see tfd.log");
    }
    let exe = match std::env::var_os("TF_EXE") {
        Some(e) => PathBuf::from(e),
        None => std::env::current_exe()?,
    };
    fs::create_dir_all(store::home())?;
    let out = fs::OpenOptions::new().create(true).append(true).open(log_file())?;
    let (so, se) = (out.try_clone()?, out);
    let child = RealProcs
        .spawn_with(exe.as_os_str(), &mut |cmd| {
            cmd.args(["daemon", "run"]).stdin(Stdio::null()).stdout(so.try_clone().unwrap()).stderr(se.try_clone().unwrap());
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        })
        .context("failed to start tf daemon")?;
    Ok((child.id(), Some(child)))
}

/// Stops a dispatcher started with `start` (running leads keep going until they finish).
pub fn stop() -> Result<()> {
    if installed() {
        bail!("the dispatcher is installed as a login agent; remove it with: tf daemon uninstall");
    }
    if let Some(pid) = daemon_pid() {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        let _ = fs::remove_file(pid_file());
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let gui = format!("gui/{}/{LABEL}", uid()?);
    let _ = RealProcs.status_with("launchctl".as_ref(), &mut |c| {
        c.args(["bootout", &gui]);
    });
    let pp = plist_path();
    if pp.exists() {
        fs::remove_file(&pp)?;
    }
    println!("uninstalled; running leads keep going until they finish");
    Ok(())
}

pub fn status() -> Result<()> {
    match daemon_pid() {
        Some(pid) => println!("tf daemon: running (pid {pid}), log {}", log_file().display()),
        None => println!("tf daemon: not running (start: tf daemon start, or tf daemon install to start at login)"),
    }
    for p in list_projects()? {
        let t = Tracker::load(p.clone())?;
        for c in t.tasks() {
            if let Some(pid) = running_lead(&t, &c.id()) {
                println!("  {} {} lead pid {pid}: {}", p.name, c.id(), c.title());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_lead_for_an_archived_project() {
        let home = std::env::temp_dir().join(format!("tf-daemon-archived-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        for (name, extra) in [("live", ""), ("old", "archived: 2026-01-02\n")] {
            let dir = home.join("projects").join(name);
            fs::create_dir_all(dir.join("tasks")).unwrap();
            fs::write(dir.join("PROJECT.md"), format!("---\nname: {name}\n{extra}---\n")).unwrap();
            fs::write(dir.join("tasks/T-1.md"), "---\nid: T-1\ntitle: x\nstatus: todo\n---\n\n## History\n").unwrap();
        }
        let starts: Vec<(String, String)> = dispatched(&home)
            .unwrap()
            .into_iter()
            .flat_map(|p| {
                let name = p.name.clone();
                run_queue(&Tracker::load(p).unwrap()).into_iter().map(move |(id, _)| (name.clone(), id))
            })
            .collect();
        assert_eq!(starts, [("live".to_string(), "T-1".to_string())]);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn start_tightens_config() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("tf-daemon-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let cfg = home.join("config.yml");
        fs::write(&cfg, "token: SECRET\n").unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
        let line = tighten_config(&home).unwrap();
        assert!(!line.contains("SECRET"));
        assert_eq!(fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "token: SECRET\n");
        assert_eq!(tighten_config(&home), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn usage_limit_is_not_a_missing_handoff() {
        assert!(counts_as_no_handoff(Kind::Lead, Some("in_progress"), false));
        assert!(!counts_as_no_handoff(Kind::Lead, Some("in_progress"), true));
        assert!(!counts_as_no_handoff(Kind::Lead, Some("review"), false));
        assert!(!counts_as_no_handoff(Kind::Delivery, Some("in_progress"), false));
    }
}
