#![allow(unused_imports)]
use super::*;
use crate::adapters::{Procs, RealProcs};

// ---------- client ----------

/// Connects to the server, starting it first if needed.
pub fn connect() -> Result<UnixStream> {
    let sock = socket_path();
    if let Ok(c) = UnixStream::connect(&sock) {
        check_server_version()?;
        return Ok(c);
    }
    let exe = match std::env::var_os("TF_EXE") {
        Some(e) => PathBuf::from(e),
        None => std::env::current_exe()?,
    };
    let log = fs::OpenOptions::new().create(true).append(true).open(server_log())?;
    let out = log.try_clone()?;
    let mut log = Some(log);
    let mut child = RealProcs
        .spawn_with(exe.as_os_str(), &mut |c: &mut Command| {
            c.arg("server").stdin(Stdio::null()).stdout(out.try_clone().unwrap()).stderr(log.take().unwrap());
            unsafe {
                c.pre_exec(|| {
                    // detach from the terminal: closing the tab must not kill the server
                    libc::setsid();
                    Ok(())
                });
            }
        })
        .context("failed to start tf server")?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(50));
        if let Ok(c) = UnixStream::connect(&sock) {
            std::thread::spawn(move || child.wait());
            return Ok(c);
        }
    }
    bail!("tf server did not start; see {}", server_log().display())
}

/// What the running server says about itself.
pub struct ServerInfo {
    pub proto: u32,
    /// the server's `tf --version` string; None for a server from before builds were reported
    pub build: Option<String>,
    /// epoch ms the server started; 0 if unknown
    pub started: u64,
}

impl ServerInfo {
    /// The reply to `V`: JSON from current servers, a bare protocol number from older ones.
    pub fn parse(p: &[u8]) -> Option<ServerInfo> {
        let t = String::from_utf8_lossy(p);
        if let Ok(v) = serde_json::from_str::<Value>(t.trim()) {
            if let Some(proto) = v.get("proto").and_then(Value::as_u64) {
                return Some(ServerInfo {
                    proto: proto as u32,
                    build: v.get("build").and_then(Value::as_str).map(String::from),
                    started: v.get("started").and_then(Value::as_u64).unwrap_or(0),
                });
            }
        }
        Some(ServerInfo { proto: t.trim().parse().ok()?, build: None, started: 0 })
    }

    /// Is the server from another build than the installed tf?
    pub fn outdated(&self) -> bool {
        self.build.as_deref() != Some(crate::restart::installed_build().as_str())
    }

    /// The line shown to the user (TUI and CLI).
    pub fn older_message(&self) -> String {
        let since = if self.started > 0 { format!(" (started {})", fmt_epoch_ms(self.started)) } else { String::new() };
        format!("tf server is older than tf{since}")
    }
}

/// "Dec 3 13:09" in local time.
pub(super) fn fmt_epoch_ms(ms: u64) -> String {
    let t = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {} {:02}:{:02}", M[(tm.tm_mon as usize).min(11)], tm.tm_mday, tm.tm_hour, tm.tm_min)
}

/// Asks the running server who it is. None: no server. A server from before `V` closes the
/// connection on it: reported as proto 1, no build.
pub fn server_info() -> Option<ServerInfo> {
    UnixStream::connect(socket_path()).ok()?;
    match request(b'V', b"") {
        Ok((b'V', p)) => ServerInfo::parse(&p),
        _ => Some(ServerInfo { proto: 1, build: None, started: 0 }),
    }
}

/// The running server, if it is from another build than this tf.
pub fn outdated_server() -> Option<ServerInfo> {
    server_info().filter(ServerInfo::outdated)
}

/// Fails if the running server speaks another protocol version (or none: servers older than the
/// check close the connection on the unknown message). Never restarts it: that would kill the
/// running sessions, so the user decides.
pub(super) fn check_server_version() -> Result<()> {
    let got = server_info().map(|i| i.proto);
    if got == Some(PROTO) {
        return Ok(());
    }
    bail!(
        "the running tf server is from an older build (protocol {}, this tf needs {PROTO}); it would open every session as main. \
         Stop it with `tf session shutdown` (running sessions stop, and resume on the next open), then try again",
        got.unwrap_or(1)
    )
}

pub fn request(ty: u8, payload: &[u8]) -> Result<(u8, Vec<u8>)> {
    let mut c = UnixStream::connect(socket_path()).context("tf server is not running")?;
    send(&mut c, ty, payload)?;
    Ok(recv(&mut c)?)
}

/// What the TUI gets from an attached session.
pub enum Event {
    Output(Vec<u8>),
    /// the snapshot sent on attach: reset the screen, then apply
    Snapshot(Vec<u8>),
    Exited(Option<i64>),
    Error(String),
    Closed,
}

/// An attached session: write input and resizes, read events from `rx`.
pub struct Attached {
    pub project: String,
    pub name: String,
    w: UnixStream,
    pub rx: mpsc::Receiver<Event>,
}

impl Attached {
    pub fn open(project: &str, name: &str, cols: u16, rows: u16) -> Result<Attached> {
        let mut c = connect()?;
        send(&mut c, b'A', json!({"project": project, "name": name, "cols": cols, "rows": rows}).to_string().as_bytes())?;
        let mut r = c.try_clone()?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || loop {
            let ev = match recv(&mut r) {
                Ok((b'O', p)) => Event::Output(p),
                Ok((b'S', p)) => Event::Snapshot(p),
                Ok((b'X', p)) => {
                    let code = serde_json::from_slice::<Value>(&p).ok().and_then(|v| v.get("code").and_then(Value::as_i64));
                    let _ = tx.send(Event::Exited(code));
                    return;
                }
                Ok((b'E', p)) => Event::Error(String::from_utf8_lossy(&p).into()),
                Ok(_) => continue,
                Err(_) => {
                    let _ = tx.send(Event::Closed);
                    return;
                }
            };
            if tx.send(ev).is_err() {
                return;
            }
        });
        Ok(Attached { project: project.to_string(), name: name.to_string(), w: c, rx })
    }

    /// An attachment to nothing; the returned stream gets what tf sends to the server.
    #[cfg(test)]
    pub fn fake() -> (Attached, UnixStream) {
        let (w, server) = UnixStream::pair().unwrap();
        (Attached { project: "p".into(), name: MAIN.into(), w, rx: mpsc::channel().1 }, server)
    }

    pub fn input(&mut self, b: &[u8]) {
        let _ = send(&mut self.w, b'I', b);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let _ = send(&mut self.w, b'R', json!({"cols": cols, "rows": rows}).to_string().as_bytes());
    }
}

// ---------- CLI: tf session … ----------

pub fn list() -> Result<()> {
    if UnixStream::connect(socket_path()).is_err() {
        println!("no sessions (tf server not running)");
        return Ok(());
    }
    let v = live();
    if v.is_empty() && live_terminals().is_empty() {
        println!("no sessions");
    }
    for s in v {
        println!("{}\t{}\tpid {}\t{} attached", s.project, s.name, s.pid, s.clients);
    }
    for s in live_terminals() {
        println!("{}\tterminal {}\tpid {}\t{} attached", s.project, s.name, s.pid, s.clients);
    }
    Ok(())
}

pub fn kill(project: &str, name: &str) -> Result<()> {
    match request(b'K', json!({"project": project, "name": name}).to_string().as_bytes())? {
        (b'K', _) => println!("{project}/{name}: session stopped (the next open resumes it)"),
        (_, e) => bail!("{}", String::from_utf8_lossy(&e)),
    }
    Ok(())
}

/// Stops every running session and terminal of a project (nothing to do without a server).
pub fn stop_project(project: &str) {
    if UnixStream::connect(socket_path()).is_err() {
        return;
    }
    let names = live()
        .into_iter()
        .filter(|s| s.project == project)
        .map(|s| s.name)
        .chain(live_terminals().into_iter().filter(|s| s.project == project).map(|s| term_key(&s.name)));
    for name in names.collect::<Vec<_>>() {
        let _ = request(b'K', json!({"project": project, "name": name}).to_string().as_bytes());
    }
}

/// Restarts a running session: the conversation continues (`--resume`), name and place stay.
pub fn restart(project: &str, name: &str) -> Result<()> {
    if !offer_server_restart()? {
        return Ok(());
    }
    let pid = restart_request(project, name)?;
    println!("{project}/{name}: restarted (pid {pid}), the conversation resumes");
    Ok(())
}

/// Asks the server to restart one session; returns the new pid.
pub fn restart_request(project: &str, name: &str) -> Result<u32> {
    match request(b'T', json!({"project": project, "name": name}).to_string().as_bytes()) {
        Ok((b'T', p)) => Ok(String::from_utf8_lossy(&p).trim().parse().unwrap_or(0)),
        Ok((_, e)) => {
            let e = String::from_utf8_lossy(&e).to_string();
            if e.starts_with("unknown request") {
                bail!("server doesn't support restart: it is older than tf ({})", restart_hint());
            }
            bail!("{e}")
        }
        // a server from before unknown requests got an answer closes the connection
        Err(e) if UnixStream::connect(socket_path()).is_ok() => {
            Err(e).context(format!("server doesn't support restart: it is older than tf ({})", restart_hint()))
        }
        Err(e) => Err(e),
    }
}

pub(super) fn restart_hint() -> &'static str {
    "`tf session shutdown` stops it, sessions resume on the next open"
}

/// Stops the server (its sessions stop too) and starts a new one from this tf. Sessions resume
/// with `claude --resume` on the next open. Returns once the new server answers.
pub fn restart_server() -> Result<()> {
    let _ = request(b'Q', b"");
    let end = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(socket_path()).is_ok() {
        if Instant::now() > end {
            bail!("the old tf server did not stop");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(connect()?);
    Ok(())
}

/// CLI: if the server is older than this tf, say so and offer to restart it (y/N on a terminal).
/// Returns Ok(true) when the server is up to date or was restarted.
pub(super) fn offer_server_restart() -> Result<bool> {
    let Some(info) = outdated_server() else { return Ok(true) };
    use std::io::IsTerminal;
    eprint!("{}: restart it now? Running sessions stop and resume on the next open [y/N] ", info.older_message());
    if !std::io::stdin().is_terminal() {
        eprintln!("\n(not a terminal: `tf session shutdown` restarts it)");
        return Ok(false);
    }
    let mut a = String::new();
    std::io::stdin().read_line(&mut a)?;
    if !matches!(a.trim(), "y" | "Y" | "yes") {
        return Ok(false);
    }
    let n = live_terminals().len();
    restart_server()?;
    println!("tf server restarted; sessions resume on the next open");
    if n > 0 {
        println!("{n} terminal(s) stopped too (they stay listed; open one to start a fresh shell)");
    }
    Ok(true)
}

/// Restarts every running session (`tf session restart --all`).
pub fn restart_all() -> Result<()> {
    if !offer_server_restart()? {
        return Ok(());
    }
    let v = live();
    let terms = live_terminals();
    if v.is_empty() && terms.is_empty() {
        println!("no sessions running");
        return Ok(());
    }
    let mut failed = 0;
    let all = v
        .into_iter()
        .map(|s| (s.project, s.name.clone(), s.name, ""))
        .chain(terms.into_iter().map(|s| (s.project, term_key(&s.name), s.name, "terminal ")));
    for (project, key, shown, kind) in all {
        match restart_request(&project, &key) {
            Ok(pid) => println!("{project}/{kind}{shown}: restarted (pid {pid})"),
            Err(e) => {
                failed += 1;
                eprintln!("{project}/{kind}{shown}: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} session(s) not restarted");
    }
    Ok(())
}

pub fn shutdown() -> Result<()> {
    let n = shutdown_quiet()?;
    println!("tf server stopped; sessions resume on the next open");
    if n > 0 {
        println!("{n} terminal(s) stopped too (they stay listed; open one to start a fresh shell)");
    }
    Ok(())
}

/// Stops the server without printing (the TUI owns the screen); returns how many terminals stopped too.
pub fn shutdown_quiet() -> Result<usize> {
    let n = live_terminals().len();
    request(b'Q', b"")?;
    Ok(n)
}

/// Debug: attach, optionally type, wait, print the screen as text.
pub fn dump(project: &str, name: &str, keys: Option<&str>, wait: f64, cols: u16, rows: u16) -> Result<()> {
    let mut a = Attached::open(project, name, cols, rows)?;
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let drain = |a: &Attached, parser: &mut vt100::Parser, secs: f64| -> Result<()> {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match a.rx.recv_timeout(left) {
                Ok(Event::Output(b)) => parser.process(&b),
                Ok(Event::Snapshot(b)) => {
                    *parser = vt100::Parser::new(rows, cols, 0);
                    parser.process(&b);
                }
                Ok(Event::Exited(c)) => bail!("session exited ({c:?})"),
                Ok(Event::Error(e)) => bail!("{e}"),
                Ok(Event::Closed) => bail!("server closed the connection"),
                Err(_) => break,
            }
        }
        Ok(())
    };
    drain(&a, &mut parser, wait)?;
    if let Some(k) = keys {
        // \r = enter
        a.input(k.replace("\\r", "\r").as_bytes());
        drain(&a, &mut parser, wait)?;
    }
    println!("{}", parser.screen().contents());
    Ok(())
}
