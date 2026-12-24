//! `tf restart`: after a new tf is installed, restart the long-lived parts (dispatcher, session
//! server) so they run it. Running leads are not touched: they finish on their old binary.

use crate::adapters::{Procs, RealProcs};
use crate::daemon;
use crate::session::{self, Activity, LiveSession, ServerInfo};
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

/// Sessions ("project/name") a restart would cut something off in, by what it would cut.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Active {
    pub busy: Vec<String>,
    /// turn over, a background command still runs
    pub background: Vec<String>,
}

impl Active {
    pub fn is_empty(&self) -> bool {
        self.busy.is_empty() && self.background.is_empty()
    }
}

pub fn active(live: &[LiveSession], activity: &dyn Fn(&LiveSession) -> Activity) -> Active {
    let mut a = Active::default();
    for s in live {
        let name = format!("{}/{}", s.project, s.name);
        match activity(s) {
            Activity::Free => {}
            Activity::Background => a.background.push(name),
            Activity::Busy => a.busy.push(name),
        }
    }
    a
}

/// What the user agreed to lose.
#[derive(Clone, Debug, Default)]
pub struct Consent {
    /// `--force`: everything
    pub force: bool,
    /// `--stop-background`: every background command
    pub all_background: bool,
    /// the sessions a TUI question named and the user accepted. A session that changed state after
    /// the question is not covered: it is skipped, never cut.
    pub accepted: Active,
}

impl Consent {
    /// The part of `now` the user did not agree to.
    pub fn refused(&self, now: &Active) -> Active {
        if self.force {
            return Active::default();
        }
        let ok = &self.accepted;
        Active {
            busy: now.busy.iter().filter(|n| !ok.busy.contains(n)).cloned().collect(),
            // whoever agreed to cut a turn also agreed to what is left of it
            background: now
                .background
                .iter()
                .filter(|n| !self.all_background && !ok.background.contains(n) && !ok.busy.contains(n))
                .cloned()
                .collect(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ServerPlan {
    NotRunning,
    UpToDate,
    /// `stops`: sessions whose background command the shutdown ends
    Shutdown {
        stops: Vec<String>,
    },
    /// not shut down: these were not agreed to
    Skip(Active),
}

pub fn plan_server(
    info: Option<&ServerInfo>,
    live: &[LiveSession],
    consent: &Consent,
    activity: &dyn Fn(&LiveSession) -> Activity,
) -> ServerPlan {
    let Some(info) = info else { return ServerPlan::NotRunning };
    if !info.outdated() {
        return ServerPlan::UpToDate;
    }
    let now = active(live, activity);
    let refused = consent.refused(&now);
    if refused.is_empty() {
        ServerPlan::Shutdown { stops: now.background }
    } else {
        ServerPlan::Skip(refused)
    }
}

/// The outcome of the session server part.
#[derive(Debug, Default, PartialEq)]
pub struct ServerResult {
    /// the summary line
    pub line: String,
    /// sessions that kept the server on the old build (empty: not skipped)
    pub skipped: Active,
    /// sessions whose background command was stopped (dry run: would be)
    pub stopped: Vec<String>,
}

fn server_result(plan: ServerPlan, dry: bool) -> ServerResult {
    let mut r = ServerResult::default();
    r.line = match plan {
        ServerPlan::NotRunning => "session server: not running (starts on the next session open)".into(),
        ServerPlan::UpToDate => format!("session server: already on this build ({NOW})"),
        ServerPlan::Skip(a) => {
            let line = skipped_line(&a);
            r.skipped = a;
            line
        }
        ServerPlan::Shutdown { stops } => {
            let mut line: String = if dry {
                "session server: would shut down (sessions resume on the next open)".into()
            } else {
                "session server: shut down; sessions resume on the next open, on the new build".into()
            };
            if dry && !stops.is_empty() {
                line.push_str(&format!("; would stop the background commands of: {}", stops.join(", ")));
            }
            r.stopped = stops;
            line
        }
    };
    r
}

/// The part of a restart question that says what is lost, busy and background commands apart
/// (TUI and `tf session restart`).
pub fn losses_text(a: &Active) -> String {
    let mut q = String::new();
    if !a.busy.is_empty() {
        q.push_str(&format!(" Busy, the turn in progress is cut: {}.", a.busy.join(", ")));
    }
    if !a.background.is_empty() {
        q.push_str(&format!(" Background command stops (claude does not start it again): {}.", a.background.join(", ")));
    }
    q
}

/// "busy mid-turn: a; background command running in: b" (only the kinds there are).
pub fn running_text(a: &Active) -> String {
    let mut v = vec![];
    if !a.busy.is_empty() {
        v.push(format!("busy mid-turn: {}", a.busy.join(", ")));
    }
    if !a.background.is_empty() {
        v.push(format!("background command running in: {}", a.background.join(", ")));
    }
    v.join("; ")
}

/// What to tell after a restart that cut turns.
pub fn cut_text(cut: &[String]) -> String {
    format!("turns in progress cut in: {}", cut.join(", "))
}

fn skipped_line(a: &Active) -> String {
    let what = running_text(a);
    if a.busy.is_empty() {
        return format!(
            "session server: skipped, {what} (a restart stops it and claude does not start it again; to restart anyway use --stop-background)"
        );
    }
    let how = if a.background.is_empty() { "--force" } else { "--force, which also stops the background commands" };
    format!("session server: skipped, {what} (wait for the turn to end, or use {how})")
}

/// What to tell after a restart that stopped background commands.
pub fn stopped_text(stopped: &[String]) -> String {
    format!("background commands stopped in: {} (ask claude there to start them again)", stopped.join(", "))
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
        let gui = format!("gui/{}/{}", daemon::uid()?, daemon::LABEL);
        let st = RealProcs.status_with("launchctl".as_ref(), &mut |c| {
            c.args(["kickstart", "-k", &gui]);
        })?;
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
    let build = RealProcs
        .output_with(exe.as_os_str(), &mut |c| {
            c.arg("-V");
        })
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

/// The banner line for the old parts; None when nothing is old. `skipped`: sessions the last
/// restart left alone (the banner then says why).
pub fn banner_text(parts: &[&str], skipped: &Active, tui_old: Option<&str>) -> Option<String> {
    if parts.is_empty() {
        // nothing to restart: if this TUI is the old one, only the user can fix that
        return tui_old.map(|b| format!("⟳ tf updated ({b}): this TUI is old: press q and reopen tf"));
    }
    if !skipped.is_empty() && parts.contains(&"sessions") {
        let mut why = vec![];
        if !skipped.busy.is_empty() {
            why.push(format!("busy: {}", skipped.busy.join(", ")));
        }
        if !skipped.background.is_empty() {
            why.push(format!("background command: {}", skipped.background.join(", ")));
        }
        let click = if skipped.busy.is_empty() { "click to restart" } else { "click to force restart" };
        return Some(format!("⟳ sessions skipped, {}: {click}", why.join("; ")));
    }
    Some(format!("⟳ tf updated ({NOW}): {} {} old: click here to restart", parts.join(", "), if parts.len() == 1 { "is" } else { "are" }))
}

/// The sessions that are busy or run a background command right now.
pub fn active_sessions() -> Active {
    active(&session::live(), &|s| s.activity())
}

/// Restarts the dispatcher for real (used by the TUI); returns the summary line.
pub fn restart_dispatcher_now() -> Result<String> {
    restart_dispatcher(&Real, false, Duration::from_secs(10))
}

/// Restarts the session server, unless that would cut more than `consent` covers.
pub fn restart_server_now(consent: &Consent) -> Result<ServerResult> {
    restart_server(false, consent)
}

fn restart_server(dry: bool, consent: &Consent) -> Result<ServerResult> {
    let info = session::server_info();
    let live = if info.is_some() { session::live() } else { vec![] };
    let plan = plan_server(info.as_ref(), &live, consent, &|s| s.activity());
    if !dry && matches!(plan, ServerPlan::Shutdown { .. }) {
        session::shutdown_quiet()?;
    }
    Ok(server_result(plan, dry))
}

pub fn run(dry: bool, force: bool, stop_background: bool) -> Result<()> {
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
    let consent = Consent { force, all_background: stop_background, ..Default::default() };
    match restart_server(dry, &consent) {
        Ok(r) => {
            skipped = !r.skipped.is_empty();
            print_line(&r.line, skipped);
            if !dry && !r.stopped.is_empty() {
                println!("{}", stopped_text(&r.stopped));
            }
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

    fn act(busy: &[&str], background: &[&str]) -> Active {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect();
        Active { busy: v(busy), background: v(background) }
    }

    #[test]
    fn banner_says_why_sessions_were_skipped() {
        let b = |a: &Active| banner_text(&["sessions"], a, None).unwrap();
        let t = b(&act(&["p/a"], &[]));
        assert!(t.contains("busy: p/a") && !t.contains("background") && t.contains("force"), "{t}");
        let t = b(&act(&[], &["p/b"]));
        assert!(t.contains("background command: p/b") && !t.contains("busy") && !t.contains("force"), "{t}");
        let t = b(&act(&["p/a"], &["p/b"]));
        assert!(t.contains("busy: p/a; background command: p/b") && t.contains("force"), "{t}");
        assert!(banner_text(&["dispatcher"], &act(&["p/a"], &[]), None).unwrap().contains("is old"));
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
    fn tui_old_banner_has_no_restart_click() {
        let t = banner_text(&[], &Active::default(), Some("0.3.0")).unwrap();
        assert!(t.contains("this TUI is old") && t.contains("press q") && t.contains("0.3.0") && !t.contains("click"));
        // parts to restart take the banner first
        assert!(banner_text(&["dispatcher"], &Active::default(), Some("0.3.0")).unwrap().contains("click here to restart"));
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
        let none = Active::default();
        assert_eq!(banner_text(&old_parts(false, false), &none, None), None);
        let t = banner_text(&old_parts(true, false), &none, None).unwrap();
        assert!(t.contains("dispatcher is old") && !t.contains("sessions"));
        let t = banner_text(&old_parts(false, true), &none, None).unwrap();
        assert!(t.contains("sessions is old") && !t.contains("dispatcher"));
        let t = banner_text(&old_parts(true, true), &none, None).unwrap();
        assert!(t.contains("dispatcher, sessions are old") && !t.contains("TUI"));
    }

    /// Sessions p/a, p/b, ... in the given states.
    fn plan(states: &[Activity], consent: &Consent) -> ServerPlan {
        let live: Vec<LiveSession> = states.iter().zip(["a", "b", "c"]).map(|(_, n)| LiveSession { name: n.into(), ..sess(1) }).collect();
        plan_server(Some(&info("old")), &live, consent, &|s| states[live.iter().position(|x| x.name == s.name).unwrap()])
    }
    use Activity::{Background, Busy, Free};
    fn shutdown(stops: &[&str]) -> ServerPlan {
        ServerPlan::Shutdown { stops: act(&[], stops).background }
    }

    #[test]
    fn plan_without_consent_skips_busy_and_background() {
        let none = Consent::default();
        assert_eq!(plan(&[Free], &none), shutdown(&[]));
        assert_eq!(plan(&[Busy, Background, Free], &none), ServerPlan::Skip(act(&["p/a"], &["p/b"])));
        assert_eq!(plan(&[Background], &none), ServerPlan::Skip(act(&[], &["p/a"])));
        assert_eq!(plan_server(Some(&info(NOW)), &[sess(1)], &none, &|_| Busy), ServerPlan::UpToDate);
        assert_eq!(plan_server(None, &[], &none, &|_| Busy), ServerPlan::NotRunning);
    }

    #[test]
    fn force_and_stop_background_consent() {
        let force = Consent { force: true, ..Default::default() };
        assert_eq!(plan(&[Busy, Background], &force), shutdown(&["p/b"]));
        let bg = Consent { all_background: true, ..Default::default() };
        assert_eq!(plan(&[Background, Free], &bg), shutdown(&["p/a"]));
        assert_eq!(plan(&[Busy, Background], &bg), ServerPlan::Skip(act(&["p/a"], &[])));
    }

    #[test]
    fn a_session_that_changed_after_the_question_is_not_cut() {
        let asked = |a: Active| Consent { accepted: a, ..Default::default() };
        // accepted as background, busy now
        assert_eq!(plan(&[Busy], &asked(act(&[], &["p/a"]))), ServerPlan::Skip(act(&["p/a"], &[])));
        // free at the question, background or busy now
        assert_eq!(plan(&[Background, Background], &asked(act(&[], &["p/a"]))), ServerPlan::Skip(act(&[], &["p/b"])));
        assert_eq!(plan(&[Free, Busy], &asked(act(&[], &["p/a"]))), ServerPlan::Skip(act(&["p/b"], &[])));
        // accepted as busy, only the background command is left
        assert_eq!(plan(&[Background], &asked(act(&["p/a"], &[]))), shutdown(&["p/a"]));
        assert_eq!(plan(&[Busy, Background], &asked(act(&["p/a"], &["p/b"]))), shutdown(&["p/b"]));
    }

    #[test]
    fn cli_texts() {
        let skip = |a| server_result(ServerPlan::Skip(a), false).line;
        let t = skip(act(&["p/a"], &[]));
        assert!(t.contains("busy mid-turn: p/a") && t.contains("--force") && !t.contains("background"), "{t}");
        let t = skip(act(&[], &["p/b"]));
        assert!(t.contains("background command running in: p/b") && t.contains("--stop-background"), "{t}");
        assert!(!t.contains("busy") && !t.contains("mid-turn") && !t.contains("--force"), "{t}");
        let t = skip(act(&["p/a"], &["p/b"]));
        assert!(t.contains("busy mid-turn: p/a;") && t.contains("running in: p/b") && t.contains("--force"), "{t}");
        assert!(!t.contains("--stop-background"), "{t}");

        let r = server_result(shutdown(&["p/b"]), true);
        assert!(r.line.contains("would stop the background commands of: p/b") && r.skipped.is_empty(), "{}", r.line);
        assert!(!server_result(shutdown(&[]), true).line.contains("background"));
        let r = server_result(shutdown(&["p/b"]), false);
        assert_eq!(r.stopped, vec!["p/b"]);
        assert!(stopped_text(&r.stopped).contains("p/b"));
    }

    #[test]
    fn activity_prefers_claude_status_over_pty_output() {
        use session::activity_of;
        // recent PTY output but claude says idle: free (the redraw case)
        assert_eq!(activity_of(Some("idle"), 10_000, 10_100), Free);
        assert_eq!(activity_of(Some("shell"), 10_000, 10_100), Background);
        // working, waiting for an answer, anything unknown: busy even with no recent output
        for s in ["busy", "waiting", "something-new"] {
            assert_eq!(activity_of(Some(s), 0, 100_000), Busy, "{s}");
        }
        // no status file: fall back to PTY output within BUSY_MS
        assert_eq!(activity_of(None, 10_000, 11_000), Busy);
        assert_eq!(activity_of(None, 1_000, 11_000), Free);
    }
}
