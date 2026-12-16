//! `tf restart`: after a new tf is installed, restart the long-lived parts (dispatcher, session
//! server) so they run it. Running leads are not touched: they finish on their old binary.

use crate::daemon;
use crate::session::{self, LiveSession, ServerInfo};
use anyhow::{bail, Result};
use std::time::{Duration, Instant};

const NOW: &str = env!("TF_VERSION");

/// How the dispatcher is run, which decides how it restarts.
#[derive(Debug, PartialEq)]
pub enum DispatcherPlan {
    /// launchd agent: `launchctl kickstart -k`
    Kickstart,
    /// started with `tf daemon start`: stop, then start
    StopStart,
    NotRunning,
}

pub fn plan_dispatcher(installed: bool, pid: Option<u32>) -> DispatcherPlan {
    match (installed, pid) {
        (true, _) => DispatcherPlan::Kickstart,
        (false, Some(_)) => DispatcherPlan::StopStart,
        (false, None) => DispatcherPlan::NotRunning,
    }
}

#[derive(Debug, PartialEq)]
pub enum ServerPlan {
    NotRunning,
    UpToDate,
    Shutdown,
    /// busy main sessions ("project/name"): not shut down without --force
    SkipBusy(Vec<String>),
}

pub fn plan_server(info: Option<&ServerInfo>, live: &[LiveSession], force: bool, busy: &dyn Fn(&LiveSession) -> bool) -> ServerPlan {
    let Some(info) = info else { return ServerPlan::NotRunning };
    if !info.outdated() {
        return ServerPlan::UpToDate;
    }
    let busy: Vec<String> = live
        .iter()
        .filter(|s| busy(s))
        .map(|s| format!("{}/{}", s.project, s.name))
        .collect();
    if busy.is_empty() || force {
        ServerPlan::Shutdown
    } else {
        ServerPlan::SkipBusy(busy)
    }
}

/// What the dispatcher part does to the system; faked in tests.
pub trait Dispatcher {
    fn installed(&self) -> bool;
    fn pid(&self) -> Option<u32>;
    fn build(&self) -> Option<String>;
    /// `launchctl kickstart -k gui/<uid>/<label>`
    fn kickstart(&self) -> Result<()>;
    fn stop(&self) -> Result<()>;
    fn start(&self) -> Result<()>;
}

struct Real;
impl Dispatcher for Real {
    fn installed(&self) -> bool {
        daemon::installed()
    }
    fn pid(&self) -> Option<u32> {
        daemon::daemon_pid()
    }
    fn build(&self) -> Option<String> {
        daemon::daemon_build()
    }
    fn kickstart(&self) -> Result<()> {
        let st = std::process::Command::new("launchctl").args(["kickstart", "-k", &format!("gui/{}/{}", daemon::uid()?, daemon::LABEL)]).status()?;
        if !st.success() {
            bail!("launchctl kickstart failed ({st})");
        }
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        daemon::stop()
    }
    fn start(&self) -> Result<()> {
        daemon::start().map(|_| ())
    }
}

/// Restarts the dispatcher; returns the summary line.
pub fn restart_dispatcher(d: &dyn Dispatcher, dry: bool, wait: Duration) -> Result<String> {
    let old = d.pid();
    match plan_dispatcher(d.installed(), old) {
        DispatcherPlan::NotRunning => Ok("dispatcher: not running, left alone (tf daemon start / install)".into()),
        plan => {
            let how = if plan == DispatcherPlan::Kickstart { "launchd agent: kickstart -k" } else { "stop + start" };
            if dry {
                return Ok(format!("dispatcher: would restart ({how}), now pid {}", old.map_or("-".into(), |p| p.to_string())));
            }
            if plan == DispatcherPlan::Kickstart {
                d.kickstart()?;
            } else {
                d.stop()?;
                let end = Instant::now() + wait;
                while d.pid().is_some() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(50));
                }
                d.start()?;
            }
            let end = Instant::now() + wait;
            loop {
                if let Some(p) = d.pid().filter(|p| Some(*p) != old) {
                    return Ok(format!("dispatcher: restarted ({how}), pid {p}, {}", d.build().unwrap_or_else(|| "build unknown".into())));
                }
                if Instant::now() > end {
                    bail!("dispatcher did not come back after restart; see tfd.log");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Build of the tf binary installed on disk (what `tf restart` would start). A TUI that is itself
/// old must not blame the parts that already run the installed build, so parts are compared with
/// this, not with the calling process. Runs `<exe> -V` once per change of the file's mtime; falls
/// back to this process's own build when the binary can't be asked.
pub fn installed_build() -> String {
    use std::sync::Mutex;
    use std::time::SystemTime;
    static CACHE: Mutex<Option<(std::path::PathBuf, SystemTime, String)>> = Mutex::new(None);
    let own = || NOW.to_string();
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return own() };
    let Ok(mtime) = std::fs::metadata(&exe).and_then(|m| m.modified()) else { return own() };
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, t, b)) = c.as_ref() {
        if *p == exe && *t == mtime {
            return b.clone();
        }
    }
    let build = std::process::Command::new(&exe)
        .arg("-V")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_version_output(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_else(own);
    *c = Some((exe, mtime, build.clone()));
    build
}

/// The build in `tf -V` output: "tf 0.2.0 (0.3.0 available)" → "0.2.0".
fn parse_version_output(out: &str) -> Option<String> {
    let v = out.trim().strip_prefix("tf ")?;
    let v = if v.ends_with(" available)") { v.rsplit_once(" (").map_or(v, |(a, _)| a) } else { v };
    (!v.is_empty()).then(|| v.to_string())
}

/// What is old, given the build of this process, of the installed binary and of the running parts
/// (None: not running).
#[derive(Debug, PartialEq, Default)]
pub struct Staleness {
    /// this TUI runs another build than the installed one
    pub tui_old: bool,
    pub dispatcher_old: bool,
    pub server_old: bool,
}

/// A part is old only if its build differs from the installed one (a record-less part counts as old).
pub fn staleness(tui: &str, installed: &str, dispatcher: Option<Option<&str>>, server: Option<Option<&str>>) -> Staleness {
    let old = |p: Option<Option<&str>>| p.is_some_and(|b| b != Some(installed));
    Staleness { tui_old: tui != installed, dispatcher_old: old(dispatcher), server_old: old(server) }
}

/// Which long-lived parts run an older build than the installed tf (for the TUI banner).
pub fn old_parts(dispatcher_old: bool, server_old: bool) -> Vec<&'static str> {
    let mut v = vec![];
    if dispatcher_old {
        v.push("dispatcher");
    }
    if server_old {
        v.push("sessions");
    }
    v
}

/// True for a restart summary line of a part that was left on the old build on purpose.
pub fn is_skipped(line: &str) -> bool {
    line.contains(": skipped,")
}

/// The busy sessions named in a skipped "session server" line (empty for any other line).
pub fn skipped_busy(line: &str) -> Vec<String> {
    let Some(rest) = line.split("busy mid-turn: ").nth(1) else { return vec![] };
    let names = rest.split(" (").next().unwrap_or("");
    names.split(", ").filter(|s| !s.is_empty()).map(String::from).collect()
}

/// The banner line for the old parts; None when nothing is old. `skipped`: busy sessions the last
/// restart left alone (the banner then says why and that a click forces).
pub fn banner_text(parts: &[&str], skipped: &[String], tui_old: Option<&str>) -> Option<String> {
    if parts.is_empty() {
        // nothing to restart: if this TUI is the old one, only the user can fix that
        return tui_old.map(|b| format!("⟳ tf updated ({b}): this TUI is old: press q and reopen tf"));
    }
    if !skipped.is_empty() && parts.contains(&"sessions") {
        return Some(format!("⟳ sessions skipped: {} busy: click to force restart", skipped.join(", ")));
    }
    Some(format!("⟳ tf updated ({NOW}): {} {} old: click here to restart", parts.join(", "), if parts.len() == 1 { "is" } else { "are" }))
}

/// "project/name" of every main session that is mid-turn right now.
pub fn busy_sessions() -> Vec<String> {
    session::live().iter().filter(|s| s.is_busy()).map(|s| format!("{}/{}", s.project, s.name)).collect()
}

/// Restarts the dispatcher for real (used by the TUI); returns the summary line.
pub fn restart_dispatcher_now() -> Result<String> {
    restart_dispatcher(&Real, false, Duration::from_secs(10))
}

/// Restarts the session server (skips busy sessions unless `force`); returns the summary line.
pub fn restart_server_now(force: bool) -> Result<String> {
    restart_server(false, force)
}

fn restart_server(dry: bool, force: bool) -> Result<String> {
    let info = session::server_info();
    let live = if info.is_some() { session::live() } else { vec![] };
    Ok(match plan_server(info.as_ref(), &live, force, &|s| s.is_busy()) {
        ServerPlan::NotRunning => "session server: not running (starts on the next session open)".into(),
        ServerPlan::UpToDate => format!("session server: already on this build ({NOW})"),
        ServerPlan::SkipBusy(b) => format!("session server: skipped, busy mid-turn: {} (wait for the turn to end, or use --force)", b.join(", ")),
        ServerPlan::Shutdown if dry => "session server: would shut down (sessions resume on the next open)".into(),
        ServerPlan::Shutdown => {
            session::shutdown_quiet()?;
            "session server: shut down; sessions resume on the next open, on the new build".into()
        }
    })
}

pub fn run(dry: bool, force: bool) -> Result<()> {
    println!("installed tf: {NOW}{}", if dry { " (dry run, nothing changed)" } else { "" });
    let mut failed = false;
    match restart_dispatcher(&Real, dry, Duration::from_secs(10)) {
        Ok(l) => println!("{l}"),
        Err(e) => {
            failed = true;
            println!("dispatcher: FAILED: {e:#}");
        }
    }
    let mut skipped = false;
    match restart_server(dry, force) {
        Ok(l) => {
            skipped = is_skipped(&l);
            print_line(&l, skipped);
        }
        Err(e) => {
            failed = true;
            println!("session server: FAILED: {e:#}");
        }
    }
    println!("open TUIs: restart them by hand (q, then tf); they show a hint while a part is outdated");
    println!("running leads: untouched, they finish on their old binary");
    if failed {
        bail!("some parts were not restarted");
    }
    if skipped {
        std::process::exit(2);
    }
    Ok(())
}

fn print_line(l: &str, red: bool) {
    if red && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        println!("\x1b[1;31m{l}\x1b[0m");
    } else {
        println!("{l}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The TUI calls everything above `run` while it owns the screen: nothing there may print.
    #[test]
    fn tui_reachable_code_does_not_print() {
        let src = include_str!("restart.rs");
        let head = &src[..src.find("pub fn run(").unwrap()];
        for m in ["println!", "eprintln!", "print!(", "eprint!("] {
            assert!(!head.contains(m), "{m} in code the TUI calls");
        }
    }
    use std::cell::{Cell, RefCell};

    #[test]
    fn skipped_lines_are_detected() {
        let l = "session server: skipped, busy mid-turn: p/s1, p/s2 (wait for the turn to end, or use --force)";
        assert!(is_skipped(l));
        assert_eq!(skipped_busy(l), vec!["p/s1", "p/s2"]);
        assert!(!is_skipped("session server: shut down; sessions resume"));
        assert!(skipped_busy("dispatcher: restarted").is_empty());
        let b = banner_text(&["sessions"], &["p/s1".to_string()], None).unwrap();
        assert!(b.contains("skipped") && b.contains("p/s1") && b.contains("force"), "{b}");
        assert!(banner_text(&["dispatcher"], &["p/s1".to_string()], None).unwrap().contains("restart"));
        assert!(banner_text(&[], &[], None).is_none());
    }

    struct Fake {
        installed: bool,
        pid: Cell<Option<u32>>,
        calls: RefCell<Vec<&'static str>>,
    }
    impl Dispatcher for Fake {
        fn installed(&self) -> bool {
            self.installed
        }
        fn pid(&self) -> Option<u32> {
            self.pid.get()
        }
        fn build(&self) -> Option<String> {
            Some("new".into())
        }
        fn kickstart(&self) -> Result<()> {
            self.calls.borrow_mut().push("kickstart");
            self.pid.set(Some(2));
            Ok(())
        }
        fn stop(&self) -> Result<()> {
            self.calls.borrow_mut().push("stop");
            self.pid.set(None);
            Ok(())
        }
        fn start(&self) -> Result<()> {
            self.calls.borrow_mut().push("start");
            self.pid.set(Some(2));
            Ok(())
        }
    }
    fn fake(installed: bool, pid: Option<u32>) -> Fake {
        Fake { installed, pid: Cell::new(pid), calls: RefCell::new(vec![]) }
    }

    #[test]
    fn dispatcher_launchd_pidfile_and_not_running() {
        let f = fake(true, Some(1));
        let l = restart_dispatcher(&f, false, Duration::from_secs(1)).unwrap();
        assert_eq!(*f.calls.borrow(), vec!["kickstart"]);
        assert!(l.contains("pid 2"));
        let f = fake(false, Some(1));
        restart_dispatcher(&f, false, Duration::from_secs(1)).unwrap();
        assert_eq!(*f.calls.borrow(), vec!["stop", "start"]);
        let f = fake(false, None);
        let l = restart_dispatcher(&f, false, Duration::from_secs(1)).unwrap();
        assert!(f.calls.borrow().is_empty() && l.contains("not running"));
    }

    #[test]
    fn dry_run_changes_nothing() {
        let f = fake(true, Some(1));
        restart_dispatcher(&f, true, Duration::from_secs(1)).unwrap();
        assert!(f.calls.borrow().is_empty());
    }

    fn info(build: &str) -> ServerInfo {
        ServerInfo { proto: session::PROTO, build: Some(build.into()), started: 0 }
    }
    fn sess(last_output: u64) -> LiveSession {
        LiveSession { project: "p".into(), name: "main".into(), pid: 1, clients: 0, last_output }
    }

    #[test]
    fn outdated_detected_by_recorded_build() {
        assert!(info("old").outdated());
        assert!(!info(NOW).outdated());
        assert!(ServerInfo { proto: 2, build: None, started: 0 }.outdated());
    }

    #[test]
    fn staleness_is_judged_against_the_installed_build() {
        // everything on the installed build, TUI too: nothing old
        assert_eq!(staleness("B", "B", Some(Some("B")), Some(Some("B"))), Staleness::default());
        // old TUI, parts already restarted onto the installed build: only the TUI is old
        let s = staleness("A", "B", Some(Some("B")), Some(Some("B")));
        assert_eq!(s, Staleness { tui_old: true, dispatcher_old: false, server_old: false });
        // parts still on the old build while the TUI is current
        let s = staleness("B", "B", Some(Some("A")), Some(None));
        assert_eq!(s, Staleness { tui_old: false, dispatcher_old: true, server_old: true });
        // not running parts are never old
        assert_eq!(staleness("B", "B", None, None), Staleness::default());
        // old TUI and old dispatcher
        let s = staleness("A", "B", Some(Some("A")), None);
        assert!(s.tui_old && s.dispatcher_old && !s.server_old);
    }

    #[test]
    fn tui_old_banner_has_no_restart_click() {
        let t = banner_text(&[], &[], Some("0.3.0")).unwrap();
        assert!(t.contains("this TUI is old") && t.contains("press q") && t.contains("0.3.0") && !t.contains("click"));
        // parts to restart take the banner first
        assert!(banner_text(&["dispatcher"], &[], Some("0.3.0")).unwrap().contains("click here to restart"));
    }

    #[test]
    fn version_output_parsing() {
        assert_eq!(parse_version_output("tf 0.2.0\n").as_deref(), Some("0.2.0"));
        assert_eq!(parse_version_output("tf 0.2.0 (0.3.0 available)\n").as_deref(), Some("0.2.0"));
        assert_eq!(parse_version_output("tf 0.2.0 (local build)\n").as_deref(), Some("0.2.0 (local build)"));
        assert_eq!(parse_version_output("garbage"), None);
    }

    #[test]
    fn banner_lists_exactly_the_old_parts() {
        assert_eq!(banner_text(&old_parts(false, false), &[], None), None);
        let t = banner_text(&old_parts(true, false), &[], None).unwrap();
        assert!(t.contains("dispatcher is old") && !t.contains("sessions"));
        let t = banner_text(&old_parts(false, true), &[], None).unwrap();
        assert!(t.contains("sessions is old") && !t.contains("dispatcher"));
        let t = banner_text(&old_parts(true, true), &[], None).unwrap();
        assert!(t.contains("dispatcher, sessions are old") && !t.contains("TUI"));
    }

    #[test]
    fn busy_main_session_skipped_without_force() {
        let sessions = [sess(1)];
        let old = info("old");
        let busy = |_: &LiveSession| true;
        let idle = |_: &LiveSession| false;
        assert_eq!(plan_server(Some(&old), &sessions, false, &busy), ServerPlan::SkipBusy(vec!["p/main".into()]));
        assert_eq!(plan_server(Some(&old), &sessions, true, &busy), ServerPlan::Shutdown);
        assert_eq!(plan_server(Some(&old), &sessions, false, &idle), ServerPlan::Shutdown);
        assert_eq!(plan_server(Some(&info(NOW)), &sessions, false, &busy), ServerPlan::UpToDate);
        assert_eq!(plan_server(None, &[], false, &busy), ServerPlan::NotRunning);
    }

    #[test]
    fn busy_decision_prefers_claude_status_over_pty_output() {
        // recent PTY output but claude says idle: not busy (the redraw case)
        assert!(!session::decide_busy(Some("idle"), 10_000, 10_100));
        // claude says working: busy even with no recent output
        assert!(session::decide_busy(Some("busy"), 0, 100_000));
        // no status file: fall back to PTY output within BUSY_MS
        assert!(session::decide_busy(None, 10_000, 11_000));
        assert!(!session::decide_busy(None, 1_000, 11_000));
    }
}
