#![allow(unused_imports)]
use super::*;
use crate::adapters::{Procs, RealProcs};

/// The title claude shows for a session (`/resume` picker, prompt box): `<project>/<name>`.
/// Computed at every start from the stored tf name, so a rename shows on the next start.
pub fn claude_title(project: &str, name: &str) -> String {
    format!("{project}/{name}")
}

/// The user's login shell: $SHELL, else /bin/zsh.
pub(super) fn shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/bin/zsh".into())
}

/// Starts `cmd` in a new PTY. `terminals` is the registry file when this is a terminal (a plain
/// shell: no TF_AS, record deleted if the shell exits by itself).
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn(
    project: &str,
    name: &str,
    cmd: &str,
    args: Vec<String>,
    cwd: &Path,
    terminals: Option<PathBuf>,
    cols: u16,
    rows: u16,
) -> Result<Session> {
    spawn_as(project, name, cmd, args, cwd, terminals, cols, rows, None)
}

/// `spawn` on a Claude account: its `CLAUDE_CONFIG_DIR` (unset for the default dir). None: the env as is.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_as(
    project: &str,
    name: &str,
    cmd: &str,
    args: Vec<String>,
    cwd: &Path,
    terminals: Option<PathBuf>,
    cols: u16,
    rows: u16,
    acct: Option<&crate::accounts::Account>,
) -> Result<Session> {
    let cmd = cmd.to_string();
    let (mut master, mut slave): (RawFd, RawFd) = (0, 0);
    let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // macOS takes `*mut winsize`, Linux `*const`: the `&mut` is needed on one and flagged on the other.
    #[allow(clippy::unnecessary_mut_passed)]
    let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
    if rc != 0 {
        bail!("openpty: {}", std::io::Error::last_os_error());
    }
    unsafe { libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC) };
    let dup = |fd: RawFd| -> Result<Stdio> {
        let d = unsafe { libc::dup(fd) };
        if d < 0 {
            bail!("dup: {}", std::io::Error::last_os_error());
        }
        Ok(unsafe { Stdio::from(File::from_raw_fd(d)) })
    };
    let (mut stdin, mut stdout, mut stderr) = (Some(dup(slave)?), Some(dup(slave)?), Some(dup(slave)?));
    // read the token before anything is started; the error names the keychain entry only
    let mut tok_env = Command::new("true");
    if let Some(a) = acct {
        if let Err(e) = crate::accounts::apply_env(&mut tok_env, a, &RealProcs) {
            unsafe { libc::close(slave) };
            unsafe { libc::close(master) };
            return Err(e);
        }
    }
    let child = RealProcs
        .spawn_with(cmd.as_ref(), &mut |c: &mut Command| {
            c.args(&args)
                .current_dir(cwd)
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .env("TF_PROJECT", project)
                .env("TASKFLOW_HOME", store::home())
                .env("PATH", crate::run::path_with_tf())
                .stdin(stdin.take().unwrap())
                .stdout(stdout.take().unwrap())
                .stderr(stderr.take().unwrap());
            if terminals.is_none() {
                c.env("TF_AS", "main").env("TF_SESSION", name);
                // the claude conversation id: the value after --resume / --session-id
                match args.iter().position(|a| a == "--resume" || a == "--session-id").and_then(|i| args.get(i + 1)) {
                    Some(id) => c.env("CLAUDE_SESSION_ID", id),
                    None => c.env_remove("CLAUDE_SESSION_ID"),
                };
            } else {
                c.env_remove("TF_SESSION").env_remove("CLAUDE_SESSION_ID");
                c.env_remove("TF_AS");
            }
            crate::run::scrub_claude_env(c);
            for (k, v) in tok_env.get_envs() {
                match v {
                    Some(v) => c.env(k, v),
                    None => c.env_remove(k),
                };
            }
            unsafe {
                c.pre_exec(|| {
                    // own session with the PTY as its controlling terminal
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                    libc::signal(libc::SIGHUP, libc::SIG_DFL);
                    libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                    Ok(())
                });
            }
        })
        .with_context(|| format!("failed to start {cmd}"));
    unsafe { libc::close(slave) };
    let child = child?;
    slog(&format!("{project}/{name}: started {cmd} {} (pid {})", args.join(" "), child.id()));
    Ok(Session {
        project: project.to_string(),
        name: name.to_string(),
        last_output: now_ms(),
        master: unsafe { File::from_raw_fd(master) },
        child,
        parser: vt100::Parser::new(rows, cols, SCROLLBACK),
        clients: vec![],
        stop_requested: false,
        terminals,
    })
}

/// Reads the PTY: updates the screen and forwards output to attached clients until the process exits.
pub(super) fn pump(sessions: Sessions, s: Arc<Mutex<Session>>) {
    let mut r = match s.lock().unwrap().master.try_clone() {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut buf = [0u8; 16384];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut g = s.lock().unwrap();
        g.last_output = now_ms();
        g.parser.process(&buf[..n]);
        answer_queries(&mut g, &buf[..n]);
        g.clients.retain_mut(|(_, c)| send(c, b'O', &buf[..n]).is_ok());
    }
    let mut g = s.lock().unwrap();
    let code = g.child.wait().ok().and_then(|st| st.code());
    slog(&format!("{}/{}: exited ({code:?})", g.project, g.name));
    let msg = json!({"code": code}).to_string();
    for (_, c) in g.clients.iter_mut() {
        let _ = send(c, b'X', msg.as_bytes());
    }
    g.clients.clear();
    // a shell that ended by itself (exit, ctrl+d) takes its record with it
    if let (Some(file), false) = (g.terminals.clone(), g.stop_requested) {
        if let Some(t) = g.name.strip_prefix(TERM_PREFIX) {
            let _ = forget_terminal(&file, t);
        }
    }
    drop(g);
    // by identity: a rename may have re-keyed the entry
    sessions.lock().unwrap().retain(|_, v| !Arc::ptr_eq(v, &s));
}

/// Terminal queries the program may wait for, answered from the server's screen state:
/// cursor position (CSI 6n) and primary device attributes (CSI c).
pub(super) fn answer_queries(s: &mut Session, out: &[u8]) {
    let has = |pat: &[u8]| out.windows(pat.len()).any(|w| w == pat);
    let mut reply = Vec::new();
    if has(b"\x1b[6n") {
        let (r, c) = s.parser.screen().cursor_position();
        reply.extend_from_slice(format!("\x1b[{};{}R", r + 1, c + 1).as_bytes());
    }
    if has(b"\x1b[c") || has(b"\x1b[0c") {
        reply.extend_from_slice(b"\x1b[?62;22c");
    }
    if !reply.is_empty() {
        let _ = s.master.write_all(&reply);
    }
}
