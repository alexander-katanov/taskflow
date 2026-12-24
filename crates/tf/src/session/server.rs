#![allow(unused_imports)]
use super::*;
use crate::adapters::{Procs, RealProcs};
use tf_core::store::{real_path, Project};

// ---------- server ----------

pub(super) struct Session {
    pub(super) project: String,
    pub(super) name: String,
    /// epoch ms of the last PTY output
    pub(super) last_output: u64,
    /// PTY master, for writing input and resizing
    pub(super) master: File,
    pub(super) child: Child,
    pub(super) parser: vt100::Parser,
    pub(super) clients: Vec<(usize, UnixStream)>,
    /// the server asked the process to stop (kill, restart, shutdown, close)
    pub(super) stop_requested: bool,
    /// terminals.json of the project, for a terminal; None for a claude session
    pub(super) terminals: Option<PathBuf>,
}

pub(super) type Sessions = Arc<Mutex<HashMap<(String, String), Arc<Mutex<Session>>>>>;

/// When this server process started (epoch ms), reported to clients.
pub(super) static STARTED: AtomicU64 = AtomicU64::new(0);

pub fn serve() -> Result<()> {
    let sock = socket_path();
    if UnixStream::connect(&sock).is_ok() {
        bail!("a tf server is already running ({})", sock.display());
    }
    let _ = fs::remove_file(&sock);
    fs::create_dir_all(store::home())?;
    let listener = UnixListener::bind(&sock).with_context(|| format!("bind {}", sock.display()))?;
    // a closed terminal must not take the sessions down
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    STARTED.store(now_ms(), Ordering::SeqCst);
    slog(&format!("server started (pid {}), socket {}", std::process::id(), sock.display()));
    let sessions: Sessions = Arc::default();
    let clients = Arc::new(AtomicUsize::new(0));
    let next_id = Arc::new(AtomicUsize::new(1));

    {
        let (sessions, clients, sock) = (sessions.clone(), clients.clone(), sock.clone());
        std::thread::spawn(move || {
            let mut idle_since = Instant::now();
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let busy = !sessions.lock().unwrap().is_empty() || clients.load(Ordering::SeqCst) > 0;
                if busy {
                    idle_since = Instant::now();
                } else if idle_since.elapsed() > IDLE_EXIT {
                    slog("idle: no sessions, no clients; exiting");
                    let _ = fs::remove_file(&sock);
                    std::process::exit(0);
                }
            }
        });
    }

    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let (sessions, clients) = (sessions.clone(), clients.clone());
        let id = next_id.fetch_add(1, Ordering::SeqCst);
        clients.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            if let Err(e) = handle_client(conn, id, &sessions) {
                slog(&format!("client {id}: {e:#}"));
            }
            clients.fetch_sub(1, Ordering::SeqCst);
            for s in sessions.lock().unwrap().values() {
                s.lock().unwrap().clients.retain(|(cid, _)| *cid != id);
            }
        });
    }
    Ok(())
}

pub(super) fn name_of(v: &Value) -> String {
    v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(MAIN).to_string()
}

pub(super) fn size_of(v: &Value) -> (u16, u16) {
    let g = |k| v.get(k).and_then(Value::as_u64).unwrap_or(0).clamp(2, 1000) as u16;
    (g("cols"), g("rows"))
}

pub(super) fn handle_client(mut conn: UnixStream, id: usize, sessions: &Sessions) -> Result<()> {
    let mut attached: Option<Arc<Mutex<Session>>> = None;
    let mut writer: Option<File> = None;
    loop {
        let (ty, p) = match recv(&mut conn) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        match ty {
            b'A' => {
                let v: Value = serde_json::from_slice(&p)?;
                let project = v.get("project").and_then(Value::as_str).unwrap_or("").to_string();
                let name = name_of(&v);
                let (cols, rows) = size_of(&v);
                let s = match get_or_start(sessions, &project, &name, cols, rows) {
                    Ok(s) => s,
                    Err(e) => {
                        send(&mut conn, b'E', format!("{e:#}").as_bytes())?;
                        continue;
                    }
                };
                {
                    // snapshot and subscribe under one lock, so no output falls in between
                    let mut g = s.lock().unwrap();
                    resize(&mut g, cols, rows);
                    let snap = snapshot(&mut g.parser);
                    send(&mut conn, b'S', &snap)?;
                    let w = conn.try_clone()?;
                    w.set_write_timeout(Some(Duration::from_secs(2)))?;
                    g.clients.push((id, w));
                    writer = Some(g.master.try_clone()?);
                }
                attached = Some(s);
            }
            b'I' => {
                if let Some(w) = writer.as_mut() {
                    let _ = w.write_all(&p);
                }
            }
            b'R' => {
                if let Some(s) = &attached {
                    let (cols, rows) = size_of(&serde_json::from_slice(&p)?);
                    resize(&mut s.lock().unwrap(), cols, rows);
                }
            }
            b'V' => {
                let info = json!({"proto": PROTO, "build": env!("TF_VERSION"), "started": STARTED.load(Ordering::SeqCst)});
                send(&mut conn, b'V', info.to_string().as_bytes())?
            }
            b'L' => {
                let list: Vec<Value> = sessions
                    .lock()
                    .unwrap()
                    .values()
                    .map(|s| {
                        let g = s.lock().unwrap();
                        json!({"project": g.project, "name": g.name, "pid": g.child.id(),
                            "clients": g.clients.len(), "last_output": g.last_output,
                            "terminal": g.terminals.is_some()})
                    })
                    .collect();
                send(&mut conn, b'L', serde_json::to_string(&list)?.as_bytes())?;
            }
            b'K' => {
                let v: Value = serde_json::from_slice(&p)?;
                let project = v.get("project").and_then(Value::as_str).unwrap_or("");
                let name = name_of(&v);
                let s = sessions.lock().unwrap().get(&(project.to_string(), name.clone())).cloned();
                match s {
                    Some(s) => {
                        let pid = {
                            let mut g = s.lock().unwrap();
                            g.stop_requested = true;
                            g.child.id()
                        };
                        unsafe { libc::kill(pid as i32, libc::SIGHUP) };
                        send(&mut conn, b'K', b"")?;
                    }
                    None => send(&mut conn, b'E', format!("no session '{name}' for {project}").as_bytes())?,
                }
            }
            b'T' => {
                let v: Value = serde_json::from_slice(&p)?;
                let project = v.get("project").and_then(Value::as_str).unwrap_or("").to_string();
                match restart_session(sessions, &project, &name_of(&v)) {
                    Ok(pid) => send(&mut conn, b'T', pid.to_string().as_bytes())?,
                    Err(e) => send(&mut conn, b'E', format!("{e:#}").as_bytes())?,
                }
            }
            b'M' => {
                let v: Value = serde_json::from_slice(&p)?;
                let g = |k| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let (project, from, to) = (g("project"), g("from"), g("to"));
                let mut all = sessions.lock().unwrap();
                if all.contains_key(&(project.clone(), to.clone())) {
                    drop(all);
                    send(&mut conn, b'E', format!("a session named '{to}' is running").as_bytes())?;
                } else if let Some(s) = all.remove(&(project.clone(), from)) {
                    s.lock().unwrap().name = to.clone();
                    all.insert((project, to), s);
                    drop(all);
                    send(&mut conn, b'K', b"")?;
                } else {
                    drop(all);
                    send(&mut conn, b'K', b"")?; // not running: nothing to re-key
                }
            }
            b'Q' => {
                for s in sessions.lock().unwrap().values() {
                    let pid = {
                        let mut g = s.lock().unwrap();
                        g.stop_requested = true;
                        g.child.id()
                    };
                    unsafe { libc::kill(pid as i32, libc::SIGHUP) };
                }
                send(&mut conn, b'K', b"")?;
                slog("shutdown requested");
                let _ = fs::remove_file(socket_path());
                std::thread::sleep(Duration::from_millis(300));
                std::process::exit(0);
            }
            // never drop it silently: the client shows this (a server older than the client)
            _ => send(&mut conn, b'E', format!("unknown request '{}': the tf server doesn't support it", ty as char).as_bytes())?,
        }
    }
}

/// What a client gets on attach: the history lines (so it can scroll back after a reconnect),
/// pushed into its scrollback, then the visible screen.
pub(super) fn snapshot(parser: &mut vt100::Parser) -> Vec<u8> {
    let (rows, cols) = parser.screen().size();
    let mut out = Vec::new();
    if !parser.screen().alternate_screen() {
        parser.set_scrollback(usize::MAX);
        let hist = parser.screen().scrollback();
        // at offset n the top row is history line (hist - n): n = hist .. 1 walks oldest to newest
        for n in (1..=hist).rev() {
            parser.set_scrollback(n);
            if let Some(row) = parser.screen().rows_formatted(0, cols).next() {
                out.extend_from_slice(&row);
            }
            out.extend_from_slice(b"\x1b[m");
            if n > 1 {
                out.extend_from_slice(b"\r\n");
            }
        }
        parser.set_scrollback(0);
        if hist > 0 {
            // scroll what is on the client's screen up into its scrollback
            let k = hist.min(rows as usize);
            out.extend_from_slice(format!("\x1b[{k}S").as_bytes());
        }
    }
    parser.set_scrollback(0);
    out.extend_from_slice(&parser.screen().state_formatted());
    out
}

pub(super) fn resize(s: &mut Session, cols: u16, rows: u16) {
    let (r, c) = s.parser.screen().size();
    if (r, c) == (rows, cols) {
        return;
    }
    s.parser.set_size(rows, cols);
    let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    use std::os::fd::AsRawFd;
    unsafe { libc::ioctl(s.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
}

/// Stops a running session and starts it again (`--resume` with its stored id), at the same size.
/// Returns the new pid. Attached clients are told the old process exited.
pub(super) fn restart_session(sessions: &Sessions, project: &str, name: &str) -> Result<u32> {
    let old = sessions.lock().unwrap().get(&(project.to_string(), name.to_string())).cloned();
    let Some(old) = old else { bail!("no running session '{name}' for {project} (the next open starts it)") };
    let (pid, cols, rows) = {
        let mut g = old.lock().unwrap();
        g.stop_requested = true;
        let (r, c) = g.parser.screen().size();
        (g.child.id(), c, r)
    };
    unsafe { libc::kill(pid as i32, libc::SIGHUP) };
    let end = Instant::now() + Duration::from_secs(10);
    // pump removes the entry once the process is gone
    while sessions.lock().unwrap().values().any(|v| Arc::ptr_eq(v, &old)) {
        if Instant::now() > end {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            if Instant::now() > end + Duration::from_secs(5) {
                bail!("{project}/{name}: the old process did not stop");
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    slog(&format!("{project}/{name}: restarting"));
    let s = get_or_start(sessions, project, name, cols, rows)?;
    let pid = s.lock().unwrap().child.id();
    Ok(pid)
}

pub(super) fn get_or_start(sessions: &Sessions, project: &str, name: &str, cols: u16, rows: u16) -> Result<Arc<Mutex<Session>>> {
    let mut all = sessions.lock().unwrap();
    let key = (project.to_string(), name.to_string());
    if let Some(s) = all.get(&key) {
        return Ok(s.clone());
    }
    let s = Arc::new(Mutex::new(start(project, name, cols, rows)?));
    all.insert(key, s.clone());
    let (sessions, s2) = (sessions.clone(), s.clone());
    std::thread::spawn(move || pump(sessions, s2));
    Ok(s)
}

/// A transcript for this session id exists, so `--resume` has something to resume.
pub(super) fn transcript_exists(id: &str) -> bool {
    find_transcript(id).is_some()
}

/// Where claude keeps its data: $CLAUDE_CONFIG_DIR and any `~/.claude*` (a wrapper may pick one
/// by folder).
pub fn config_bases() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut bases: Vec<PathBuf> = std::env::var("CLAUDE_CONFIG_DIR").map(PathBuf::from).into_iter().collect();
    if let Ok(rd) = fs::read_dir(&home) {
        bases.extend(rd.flatten().filter(|d| d.file_name().to_string_lossy().starts_with(".claude")).map(|d| d.path()));
    }
    bases
}

/// claude's own state for a process (`status` in `<config dir>/sessions/<pid>.json`, e.g. "idle"),
/// None when claude wrote no such file.
pub(super) fn claude_status(pid: u32) -> Option<String> {
    let name = format!("{pid}.json");
    config_bases().iter().find_map(|b| {
        let v: Value = serde_json::from_slice(&fs::read(b.join("sessions").join(&name)).ok()?).ok()?;
        v["status"].as_str().map(str::to_string)
    })
}

/// What a restart would cut off in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// the turn is over, nothing runs
    Free,
    /// the turn is over, a background command still runs (a restart stops it for good)
    Background,
    /// mid-turn, waiting for an answer, or a state tf does not know
    Busy,
}

/// claude's own status wins ("idle" = free, "shell" = background command, anything else = busy);
/// without it, PTY output within BUSY_MS (an idle claude redraws too, so this is only a fallback).
pub fn activity_of(status: Option<&str>, last_output: u64, now_ms: u64) -> Activity {
    match status {
        Some("idle") => Activity::Free,
        Some("shell") => Activity::Background,
        Some(_) => Activity::Busy,
        None if now_ms.saturating_sub(last_output) < BUSY_MS => Activity::Busy,
        None => Activity::Free,
    }
}

impl LiveSession {
    pub fn activity(&self) -> Activity {
        activity_of(claude_status(self.pid).as_deref(), self.last_output, now_ms())
    }
}

/// The transcript claude keeps for a session: `<config dir>/projects/<cwd>/<id>.jsonl`.
pub fn find_transcript(id: &str) -> Option<PathBuf> {
    find_transcript_in(&config_bases(), id)
}

pub(super) fn find_transcript_in(bases: &[PathBuf], id: &str) -> Option<PathBuf> {
    if !is_uuid(id) {
        return None;
    }
    let name = format!("{id}.jsonl");
    bases.iter().find_map(|b| fs::read_dir(b.join("projects")).ok()?.flatten().map(|d| d.path().join(&name)).find(|p| p.exists()))
}

/// The shell line that continues a session outside tf: `cd '<folder>' && [CLAUDE_CONFIG_DIR=…]
/// TF_PROJECT=… TF_AS=main claude --resume <id>`. `config` is the claude config dir holding the
/// transcript, given only when it is not the default `~/.claude`.
pub(super) fn format_resume_command(cwd: &Path, config: Option<&Path>, project: &str, cmd: &str, id: &str) -> String {
    use crate::run::shell_quote as q;
    let mut env = String::new();
    if let Some(c) = config {
        env.push_str(&format!("CLAUDE_CONFIG_DIR={} ", q(&c.to_string_lossy())));
    }
    if let Ok(h) = std::env::var("TASKFLOW_HOME") {
        env.push_str(&format!("TASKFLOW_HOME={} ", q(&h)));
    }
    env.push_str(&format!("TF_PROJECT={} TF_AS=main", q(project)));
    format!("cd {} && {env} {} --resume {id}", q(&cwd.to_string_lossy()), q(cmd))
}

/// The command that restores a session (main or an extra) in a plain terminal: same folder, same
/// conversation id, same config dir and the env tf sets. Fails when the session has no
/// conversation yet (nothing to resume).
pub fn resume_command(project: &str, name: &str) -> Result<String> {
    let p = tf_core::find_project(Some(project))?;
    let id = if name == MAIN {
        fs::read_to_string(session_id_file(project)?).unwrap_or_default().trim().to_string()
    } else {
        extras(project)?.into_iter().find(|e| e.name == name).with_context(|| format!("no session '{name}' in {project}"))?.id
    };
    let Some(tr) = (!id.is_empty()).then(|| find_transcript(&id)).flatten() else {
        bail!("session '{name}' has no conversation yet (open it in tf and talk to it first)");
    };
    // same folder choice as start()
    let cwd = conversation_folder(&p, &p.path.clone().unwrap_or_default(), Some(&tr));
    // <config>/projects/<folder>/<id>.jsonl
    let base = tr.parent().and_then(Path::parent).and_then(Path::parent).map(Path::to_path_buf);
    let default = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude");
    let mut config = base.filter(|b| *b != default);
    // several accounts: the session's own account decides the config dir
    if let Some(a) = account_for(project, name, &crate::accounts::load().0) {
        config = crate::accounts::env_dir(&a).map(PathBuf::from);
    }
    let cmd = p.card.front.get("main_cmd").unwrap_or_else(|| tf_core::settings::DEFAULT_MAIN_CMD.into());
    Ok(format_resume_command(&cwd, config.as_deref(), project, &cmd, &id))
}

/// Stops a running session through the server (no output). The next open resumes it.
pub fn stop_request(project: &str, name: &str) -> Result<()> {
    match request(b'K', json!({"project": project, "name": name}).to_string().as_bytes())? {
        (b'K', _) => Ok(()),
        (_, e) => bail!("{}", String::from_utf8_lossy(&e)),
    }
}

/// The working directory a conversation was started in: the `cwd` field of its first records.
pub fn transcript_cwd(path: &Path) -> Option<PathBuf> {
    use std::io::{BufRead, BufReader};
    let f = File::open(path).ok()?;
    BufReader::new(f).lines().take(50).map_while(|l| l.ok()).find_map(|l| {
        let v: Value = serde_json::from_str(&l).ok()?;
        v.get("cwd")?.as_str().filter(|c| !c.is_empty()).map(PathBuf::from)
    })
}

/// Where a conversation of the project continues. One begun in a former folder of the project
/// moves to the current one (same subfolder if there is one), also when the former folder is still
/// there; one begun elsewhere stays where it began while that folder exists.
fn conversation_folder(p: &Project, current: &Path, transcript: Option<&Path>) -> PathBuf {
    let Some(orig) = transcript.and_then(transcript_cwd) else { return current.to_path_buf() };
    let (at, now) = (real_path(&orig), real_path(current));
    let mut former: Vec<PathBuf> = tf_core::folder::former_paths(&p.card.front).iter().map(|f| real_path(f)).collect();
    // the deepest former folder that holds it decides the subfolder
    former.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    let moved = former.iter().find(|f| at.starts_with(f)).and_then(|f| tf_core::folder::follow(&at, f, &now, &|d| d.is_dir()));
    if let Some(to) = moved {
        return to.strip_prefix(&now).map(|rest| current.join(rest).components().collect()).unwrap_or(to);
    }
    if orig.is_dir() && at != now {
        orig
    } else {
        current.to_path_buf()
    }
}

/// An existing conversation of a folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: String,
    /// first user message, whitespace collapsed and shortened
    pub title: String,
    /// epoch seconds of the last write
    pub mtime: u64,
}

/// claude's name for a folder's transcript dir: every non-alphanumeric char becomes `-`.
pub(super) fn encode_cwd(cwd: &Path) -> String {
    tf_core::folder::claude_dir_name(cwd)
}

pub(super) fn first_user_message(path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader};
    let f = File::open(path).ok()?;
    BufReader::new(f).lines().take(200).map_while(|l| l.ok()).find_map(|l| {
        let v: Value = serde_json::from_str(&l).ok()?;
        if v["type"] != "user" || v["isMeta"] == true || v["isSidechain"] == true {
            return None;
        }
        let c = &v["message"]["content"];
        let text = match c {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().find_map(|p| p["text"].as_str().map(String::from))?,
            _ => return None,
        };
        let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // skip injected records (command caveats, tool results)
        (!t.is_empty() && !t.starts_with('<')).then(|| {
            if t.chars().count() > 80 {
                format!("{}…", t.chars().take(79).collect::<String>())
            } else {
                t
            }
        })
    })
}

pub(super) fn recent_in(bases: &[PathBuf], folders: &[PathBuf]) -> Vec<Conversation> {
    // claude names the folder by its real path; keep the written one too
    let mut encoded: Vec<String> = folders.iter().flat_map(|f| [encode_cwd(f), encode_cwd(&real_path(f))]).collect();
    encoded.sort();
    encoded.dedup();
    let mut files: Vec<(u64, PathBuf)> = vec![];
    for (b, enc) in bases.iter().flat_map(|b| encoded.iter().map(move |e| (b, e))) {
        let Ok(rd) = fs::read_dir(b.join("projects").join(enc)) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "jsonl") && p.file_stem().is_some_and(|s| is_uuid(&s.to_string_lossy())) {
                let m = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                files.push((m.map(|d| d.as_secs()).unwrap_or(0), p));
            }
        }
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files
        .into_iter()
        .filter_map(|(mtime, p)| {
            Some(Conversation { id: p.file_stem()?.to_string_lossy().into_owned(), title: first_user_message(&p)?, mtime })
        })
        .take(30)
        .collect()
}

/// The latest conversations claude has for a project's folder and its former ones (newest first,
/// at most 30). Conversations without a user message are left out.
pub fn recent_conversations(p: &Project) -> Vec<Conversation> {
    let mut folders = tf_core::folder::former_paths(&p.card.front);
    folders.extend(p.path.clone());
    recent_in(&config_bases(), &folders)
}

/// Best effort: is a claude process outside tf running this conversation? (a process has the
/// transcript open, or has the id on its command line). For a warning only.
pub fn outside_writer(id: &str) -> bool {
    outside_writer_with(&RealProcs, id)
}

/// `outside_writer` with the lsof/ps probes behind a seam.
pub(super) fn outside_writer_with(procs: &dyn Procs, id: &str) -> bool {
    let run = |cmd: &str, args: &[&str]| procs.output(cmd, args);
    if let Some(p) = find_transcript(id) {
        if run("lsof", &["-t", &p.to_string_lossy()]).is_some_and(|o| !o.trim().is_empty()) {
            return true;
        }
    }
    is_uuid(id)
        && run("ps", &["-axo", "command="])
            .is_some_and(|o| o.lines().any(|l| l.contains(id) && l.contains("claude") && !l.contains("ps -axo")))
}

pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

pub(super) fn start(project: &str, name: &str, cols: u16, rows: u16) -> Result<Session> {
    if let Some(t) = name.strip_prefix(TERM_PREFIX) {
        let file = terminals_file(project)?;
        let rec = read_terminals(&file)?.into_iter().find(|r| r.name == t).with_context(|| format!("no terminal '{t}' in {project}"))?;
        if !rec.dir.is_dir() {
            bail!("terminal folder does not exist: {}", rec.dir.display());
        }
        return spawn(project, name, &shell(), vec!["-l".into()], &rec.dir, Some(file), cols, rows);
    }
    let p = tf_core::find_project(Some(project))?;
    let (mut args, cwd) = session_plan(&p, name)?;
    args.extend(["-n".into(), claude_title(project, name)]);
    if let Ok(tf) = std::env::current_exe() {
        args.extend(["--settings".into(), track_settings(&tf.to_string_lossy())]);
    }
    if let Some(h) = dirs_home() {
        install_skill(&h.join(".claude/skills/taskflow"), &|m| slog(m));
    }
    let cmd = p.card.front.get("main_cmd").unwrap_or_else(|| tf_core::settings::DEFAULT_MAIN_CMD.into());
    let acct = account_for(project, name, &crate::accounts::load().0);
    spawn_as(project, name, &cmd, args, &cwd, None, cols, rows, acct.as_ref())
}

/// The conversation arguments of a claude session and the folder it starts in.
pub(super) fn session_plan(p: &Project, name: &str) -> Result<(Vec<String>, PathBuf)> {
    let project = p.name.as_str();
    let cwd = p.path.clone().context("PROJECT.md has no path")?;
    if !cwd.is_dir() {
        bail!("project path does not exist: {}", cwd.display());
    }
    let mut args: Vec<String> = vec![];
    let resumed_id: String;
    if name == MAIN {
        let idf = session_id_file(project)?;
        let old = fs::read_to_string(&idf).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        match old {
            Some(id) if transcript_exists(&id) => {
                resumed_id = id.clone();
                args.extend(["--resume".into(), id]);
            }
            _ => {
                let id = new_uuid();
                store::write_atomic(&idf, &format!("{id}\n"))?;
                resumed_id = String::new();
                args.extend(["--session-id".into(), id]);
            }
        }
    } else {
        let e = extras(project)?
            .into_iter()
            .find(|e| e.name == name)
            .with_context(|| format!("no session '{name}' in {project} (create it first)"))?;
        let flag = if transcript_exists(&e.id) { "--resume" } else { "--session-id" };
        resumed_id = if flag == "--resume" { e.id.clone() } else { String::new() };
        args.extend([flag.into(), e.id]);
    }
    let folder = conversation_folder(p, &cwd, find_transcript(&resumed_id).as_deref());
    if folder != cwd {
        slog(&format!("{project}/{name}: conversation starts in {}", folder.display()));
    }
    Ok((args, folder))
}

pub(super) const SKILL: &str = include_str!("../../../../skill/taskflow/SKILL.md");

pub(super) fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Keep `<dir>/SKILL.md` equal to the copy built into this binary. A symlinked `dir` is the user's
/// own checkout: left alone, and the log says so.
pub(super) fn install_skill(dir: &Path, log: &dyn Fn(&str)) {
    if fs::symlink_metadata(dir).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        log(&format!("skill {} is a symlink: left alone", dir.display()));
        return;
    }
    let f = dir.join("SKILL.md");
    if fs::read_to_string(&f).ok().as_deref() == Some(SKILL) {
        return;
    }
    let stale = f.exists();
    match fs::create_dir_all(dir).and_then(|_| fs::write(&f, SKILL)) {
        Ok(()) => log(&format!("skill {}: {}", dir.display(), if stale { "stale copy replaced" } else { "installed" })),
        Err(e) => log(&format!("skill {}: cannot install: {e}", dir.display())),
    }
}

#[cfg(test)]
mod skill_tests {
    use super::*;

    #[test]
    fn install_skill_cases() {
        let base = std::env::temp_dir().join(format!("tf-skill-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let d = base.join("missing/taskflow");
        install_skill(&d, &|_| {});
        assert_eq!(fs::read_to_string(d.join("SKILL.md")).unwrap(), SKILL);
        fs::write(d.join("SKILL.md"), "old").unwrap();
        install_skill(&d, &|_| {});
        assert_eq!(fs::read_to_string(d.join("SKILL.md")).unwrap(), SKILL);
        let real = base.join("checkout");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("SKILL.md"), "mine").unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let said = std::cell::RefCell::new(String::new());
        install_skill(&link, &|m| said.borrow_mut().push_str(m));
        assert_eq!(fs::read_to_string(real.join("SKILL.md")).unwrap(), "mine");
        assert!(said.borrow().contains("symlink"));
        let _ = fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod resume_cmd_tests {
    use super::*;

    #[test]
    fn title_is_project_slash_name() {
        assert_eq!(claude_title("shop", "main"), "shop/main");
        assert_eq!(claude_title("shop", "portability"), "shop/portability");
    }

    #[test]
    fn plain_and_quoted() {
        let c = format_resume_command(Path::new("/w/my proj"), None, "tf", "claude", "3f2a");
        assert!(c.starts_with("cd '/w/my proj' && ") && c.ends_with("TF_PROJECT=tf TF_AS=main claude --resume 3f2a"), "{c}");
        assert!(!c.contains("CLAUDE_CONFIG_DIR"));
        let c = format_resume_command(Path::new("/w"), Some(Path::new("/h/.claude-work")), "tf", "claude", "x");
        assert!(c.contains("CLAUDE_CONFIG_DIR=/h/.claude-work ") && c.contains("TF_PROJECT=tf TF_AS=main claude"), "{c}");
        let c = format_resume_command(Path::new("/it's"), None, "tf", "claude", "x");
        assert!(c.starts_with("cd '/it'\\''s' && "), "{c}");
    }
}

#[cfg(test)]
mod outside_writer_tests {
    use super::*;
    use crate::adapters::fakes::FakeProcs;

    const ID: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    #[test]
    fn finds_a_claude_process_with_the_id_on_its_command_line() {
        let p = FakeProcs::default().with("ps", "/bin/zsh\nclaude --resume aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa\n");
        assert!(outside_writer_with(&p, ID));
        assert!(p.calls().iter().any(|c| c.starts_with("ps -axo")), "{:?}", p.calls());
    }

    #[test]
    fn ignores_other_processes_and_the_ps_probe_itself() {
        let p = FakeProcs::default().with("ps", &format!("vim {ID}\nps -axo command= claude {ID}\nclaude --resume bbbb\n"));
        assert!(!outside_writer_with(&p, ID));
        // a probe that cannot run is "no writer", not an error
        assert!(!outside_writer_with(&FakeProcs::default(), ID));
    }

    #[test]
    fn a_name_that_is_not_a_uuid_is_never_probed_by_ps() {
        let p = FakeProcs::default().with("ps", "claude --resume not-a-uuid\n");
        assert!(!outside_writer_with(&p, "not-a-uuid"));
        assert!(p.calls().iter().all(|c| !c.starts_with("ps")), "{:?}", p.calls());
    }

    #[test]
    fn spawn_with_hands_the_command_to_configure_and_records_it() {
        let p = FakeProcs::default();
        let mut child = p
            .spawn_with("/x/tf".as_ref(), &mut |c: &mut Command| {
                c.arg("server").env("A", "b");
            })
            .unwrap();
        child.wait().unwrap();
        assert_eq!(p.calls(), vec!["spawn /x/tf server".to_string()]);
    }
}
