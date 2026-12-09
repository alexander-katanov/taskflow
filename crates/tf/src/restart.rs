//! `tf restart`: after a new tf is installed, restart the long-lived parts (dispatcher, session
//! server) so they run it. Running leads are not touched: they finish on their old binary.

use crate::daemon;
use crate::session::{self, LiveSession, ServerInfo, BUSY_MS};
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

pub fn plan_server(info: Option<&ServerInfo>, live: &[LiveSession], force: bool, now_ms: u64) -> ServerPlan {
    let Some(info) = info else { return ServerPlan::NotRunning };
    if !info.outdated() {
        return ServerPlan::UpToDate;
    }
    let busy: Vec<String> = live
        .iter()
        .filter(|s| now_ms.saturating_sub(s.last_output) < BUSY_MS)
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

/// The banner line for the old parts; None when nothing is old.
pub fn banner_text(parts: &[&str]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    Some(format!("⟳ tf updated ({NOW}): {} {} old: click here to restart", parts.join(", "), if parts.len() == 1 { "is" } else { "are" }))
}

/// "project/name" of every main session that is mid-turn right now.
pub fn busy_sessions() -> Vec<String> {
    let now = session::now_ms();
    session::live().iter().filter(|s| now.saturating_sub(s.last_output) < BUSY_MS).map(|s| format!("{}/{}", s.project, s.name)).collect()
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
    Ok(match plan_server(info.as_ref(), &live, force, session::now_ms()) {
        ServerPlan::NotRunning => "session server: not running (starts on the next session open)".into(),
        ServerPlan::UpToDate => format!("session server: already on this build ({NOW})"),
        ServerPlan::SkipBusy(b) => format!("session server: skipped, busy mid-turn: {} (rerun later or use --force)", b.join(", ")),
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
    match restart_server(dry, force) {
        Ok(l) => println!("{l}"),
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
    Ok(())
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
    fn banner_lists_exactly_the_old_parts() {
        assert_eq!(banner_text(&old_parts(false, false)), None);
        let t = banner_text(&old_parts(true, false)).unwrap();
        assert!(t.contains("dispatcher is old") && !t.contains("sessions"));
        let t = banner_text(&old_parts(false, true)).unwrap();
        assert!(t.contains("sessions is old") && !t.contains("dispatcher"));
        let t = banner_text(&old_parts(true, true)).unwrap();
        assert!(t.contains("dispatcher, sessions are old") && !t.contains("TUI"));
    }

    #[test]
    fn busy_main_session_skipped_without_force() {
        let busy = [sess(10_000)];
        let idle = [sess(1_000)];
        let old = info("old");
        assert_eq!(plan_server(Some(&old), &busy, false, 11_000), ServerPlan::SkipBusy(vec!["p/main".into()]));
        assert_eq!(plan_server(Some(&old), &busy, true, 11_000), ServerPlan::Shutdown);
        assert_eq!(plan_server(Some(&old), &idle, false, 11_000), ServerPlan::Shutdown);
        assert_eq!(plan_server(Some(&info(NOW)), &busy, false, 11_000), ServerPlan::UpToDate);
        assert_eq!(plan_server(None, &[], false, 0), ServerPlan::NotRunning);
    }
}
