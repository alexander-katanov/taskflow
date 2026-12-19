//! Sessions: interactive `claude` processes per project (the `main` one plus any number of named
//! extra ones, listed in `projects/<p>/sessions.json`), kept alive in a PTY by a small background
//! server (`tf server`, started on demand by the TUI, like a tmux server). The TUI attaches over a
//! unix socket, gets a snapshot of the screen, then the live output; closing the TUI or the terminal
//! tab leaves the session running. If the session's process is gone, the next attach starts
//! `claude --resume <id>` so the conversation continues.
//!
//! Wire format, both ways: `[type: u8][len: u32 BE][payload]`.
//!   client → server: A attach {project, name?, cols, rows} · I input bytes · R resize {cols, rows}
//!                    L list · T restart {project, name?} · K kill {project, name?} · M rename {project, from, to} · Q shut down
//!   server → client: S screen snapshot · O output bytes · X session exited · E error · K ok
//!                    L list (json: project, name, pid, clients, last_output epoch ms)
//! `name` defaults to `main`, so clients that don't know about extra sessions keep working.
//! Extra sessions are created by the client (`create_extra`) and started lazily on first attach;
//! their ids live in sessions.json, the main one's in the `main-session` file.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tf_core::store;

/// Lines of history the server (and the TUI's copy of the screen) keep per main session.
pub const SCROLLBACK: usize = 5000;
/// Name of the main session.
pub const MAIN: &str = "main";
/// Version of the client/server protocol. Bump it when the messages change; a client refuses to
/// talk to a server with another version (an old server keys sessions by project only, so every
/// session would open as main).
pub const PROTO: u32 = 2;
/// The server exits after this long with no sessions and no clients.
/// claude printed something within this long ago: it is probably mid-turn
pub const BUSY_MS: u64 = 3000;
const IDLE_EXIT: Duration = Duration::from_secs(120);

// ---------- paths ----------

pub fn socket_path() -> PathBuf {
    let p = store::home().join("tfd.sock");
    // unix socket paths are limited to ~104 bytes on macOS
    if p.as_os_str().len() < 100 {
        return p;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in p.as_os_str().as_encoded_bytes() {
        h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
    }
    PathBuf::from(format!("/tmp/tf-{}-{h:016x}.sock", unsafe { libc::getuid() }))
}

fn server_log() -> PathBuf {
    store::home().join("server.log")
}

fn slog(msg: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(server_log()) {
        let _ = writeln!(f, "{} {msg}", store::now_full());
    }
}

/// Where the main session's id is kept: `projects/<p>/main-session`.
fn session_id_file(project: &str) -> Result<PathBuf> {
    let p = tf_core::find_project(Some(project))?;
    Ok(p.dir.join("main-session"))
}

// ---------- extra sessions: registry ----------

/// An extra (named) session of a project, as stored in `projects/<p>/sessions.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Extra {
    pub name: String,
    pub id: String,
    /// earlier conversation ids of this session (it moved on, e.g. after /clear), oldest first
    pub ids: Vec<String>,
}

fn extras_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("sessions.json"))
}

fn read_extras(path: &Path) -> Result<Vec<Extra>> {
    match fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(vec![]),
        Ok(t) => parse_extras(&t).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

fn parse_extras(text: &str) -> Result<Vec<Extra>> {
    let v: Vec<Value> = serde_json::from_str(text)?;
    v.iter()
        .map(|e| {
            let g = |k| e.get(k).and_then(Value::as_str).map(String::from).context(format!("missing {k}"));
            let ids = e.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
            Ok(Extra { name: g("name")?, id: g("id")?, ids })
        })
        .collect()
}

fn write_extras(path: &Path, list: &[Extra]) -> Result<()> {
    let v: Vec<Value> = list
        .iter()
        .map(|e| if e.ids.is_empty() { json!({"name": e.name, "id": e.id}) } else { json!({"name": e.name, "id": e.id, "ids": e.ids}) })
        .collect();
    store::write_atomic(path, &(serde_json::to_string_pretty(&v)? + "\n"))
}

/// Trimmed name if it is acceptable for a session: not empty, not `main`, at most 40 chars, no
/// control characters.
fn check_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        bail!("session name is empty");
    }
    if n.eq_ignore_ascii_case(MAIN) {
        bail!("'main' is taken by the main session");
    }
    if n.starts_with(TERM_PREFIX) {
        bail!("names starting with '{TERM_PREFIX}' are reserved for terminals");
    }
    if n.chars().count() > 40 {
        bail!("session name is longer than 40 characters");
    }
    if n.chars().any(char::is_control) {
        bail!("session name has control characters");
    }
    Ok(n.to_string())
}

fn taken(list: &[Extra], name: &str) -> bool {
    list.iter().any(|e| e.name.to_lowercase() == name.to_lowercase())
}

/// The smallest free `session N`, N >= 2.
fn auto_name(list: &[Extra]) -> String {
    (2..).map(|n| format!("session {n}")).find(|n| !taken(list, n)).unwrap()
}

/// Is `s` a canonical UUID (8-4-4-4-12 hex)?
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Checks that `id` can be adopted: a UUID with an existing transcript, and not already used by
/// the main session (`main_id`) or an extra.
fn check_adoptable(id: &str, main_id: &str, list: &[Extra], bases: &[PathBuf]) -> Result<()> {
    if !is_uuid(id) {
        bail!("'{id}' is not a session id (UUID)");
    }
    if find_transcript_in(bases, id).is_none() {
        bail!("no such conversation: {id}");
    }
    if id.eq_ignore_ascii_case(main_id) {
        bail!("that conversation is already the main session");
    }
    if let Some(e) = list.iter().find(|e| e.id.eq_ignore_ascii_case(id)) {
        bail!("that conversation is already open as session '{}'", e.name);
    }
    Ok(())
}

/// Adds an extra session. With `resume` it takes that existing conversation instead of a fresh id.
fn create_in(path: &Path, name: Option<&str>, resume: Option<&str>, main_id: &str, bases: &[PathBuf]) -> Result<String> {
    let mut list = read_extras(path)?;
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => check_name(n)?,
        None => auto_name(&list),
    };
    if taken(&list, &name) {
        bail!("a session named '{name}' already exists");
    }
    let id = match resume.map(str::trim).filter(|i| !i.is_empty()) {
        Some(id) => {
            let id = id.to_lowercase();
            check_adoptable(&id, main_id, &list, bases)?;
            id
        }
        None => new_uuid(),
    };
    list.push(Extra { name: name.clone(), id, ids: vec![] });
    write_extras(path, &list)?;
    Ok(name)
}

/// Makes `id` the main session's conversation. The old main id is kept as an extra session
/// `main (old)` if its transcript exists. Returns the name of that extra, if one was made.
fn adopt_main_in(idf: &Path, extras_path: &Path, id: &str, bases: &[PathBuf]) -> Result<Option<String>> {
    let id = id.trim().to_lowercase();
    let mut list = read_extras(extras_path)?;
    let old = fs::read_to_string(idf).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    check_adoptable(&id, old.as_deref().unwrap_or(""), &list, bases)?;
    let mut kept = None;
    if let Some(old) = old.filter(|o| find_transcript_in(bases, o).is_some()) {
        let name = if !taken(&list, "main (old)") {
            "main (old)".to_string()
        } else {
            (2..).map(|n| format!("main (old {n})")).find(|n| !taken(&list, n)).unwrap()
        };
        list.push(Extra { name: name.clone(), id: old, ids: vec![] });
        write_extras(extras_path, &list)?;
        kept = Some(name);
    }
    store::write_atomic(idf, &format!("{id}\n"))?;
    Ok(kept)
}

fn rename_in(path: &Path, from: &str, to: &str) -> Result<()> {
    if from.eq_ignore_ascii_case(MAIN) {
        bail!("main can't be renamed");
    }
    let to = check_name(to)?;
    let mut list = read_extras(path)?;
    let i = list.iter().position(|e| e.name == from).with_context(|| format!("no session named '{from}'"))?;
    if !from.eq_ignore_ascii_case(&to) && taken(&list, &to) {
        bail!("a session named '{to}' already exists");
    }
    list[i].name = to;
    write_extras(path, &list)
}

fn close_in(path: &Path, name: &str) -> Result<()> {
    if name.eq_ignore_ascii_case(MAIN) {
        bail!("main can't be closed");
    }
    let mut list = read_extras(path)?;
    let i = list.iter().position(|e| e.name == name).with_context(|| format!("no session named '{name}'"))?;
    list.remove(i);
    write_extras(path, &list)
}

/// The extra sessions of a project, in creation order.
pub fn extras(project: &str) -> Result<Vec<Extra>> {
    read_extras(&extras_file(project)?)
}

/// Adds an extra session (empty or no name = `session N`); returns its name. Nothing is started
/// until the first attach.
///
/// `resume` is the id of an existing conversation (any folder) to adopt instead of a new one.
pub fn create_extra(project: &str, name: Option<&str>, resume: Option<&str>) -> Result<String> {
    let main_id = fs::read_to_string(session_id_file(project)?).unwrap_or_default();
    create_in(&extras_file(project)?, name, resume, main_id.trim(), &config_bases())
}

/// Lets the main session adopt an existing conversation. The old main conversation stays as an
/// extra `main (old)` (returned) when it has a transcript. A running main is stopped, so the next
/// attach starts the adopted conversation.
pub fn adopt_main(project: &str, id: &str) -> Result<Option<String>> {
    let kept = adopt_main_in(&session_id_file(project)?, &extras_file(project)?, id, &config_bases())?;
    if UnixStream::connect(socket_path()).is_ok() {
        let _ = request(b'K', json!({"project": project, "name": MAIN}).to_string().as_bytes());
    }
    Ok(kept)
}

/// Renames an extra session, and the running one too if the server has it.
pub fn rename_extra(project: &str, from: &str, to: &str) -> Result<()> {
    rename_in(&extras_file(project)?, from, to)?;
    let to = to.trim();
    if let Some(a) = recorded_account(project, from) {
        let _ = set_account(project, from, None).and_then(|_| set_account(project, to, Some(&a)));
    }
    if UnixStream::connect(socket_path()).is_ok() {
        let _ = request(b'M', json!({"project": project, "from": from, "to": to}).to_string().as_bytes());
    }
    Ok(())
}

/// Closes an extra session: stops its process if running and forgets it.
pub fn close_extra(project: &str, name: &str) -> Result<()> {
    let path = extras_file(project)?;
    if name.eq_ignore_ascii_case(MAIN) {
        bail!("main can't be closed");
    }
    // forget it first, so an exiting process can't be re-attached meanwhile
    close_in(&path, name)?;
    if recorded_account(project, name).is_some() {
        let _ = set_account(project, name, None);
    }
    if UnixStream::connect(socket_path()).is_ok() {
        let _ = request(b'K', json!({"project": project, "name": name}).to_string().as_bytes());
    }
    Ok(())
}

// ---------- Claude account of a session ----------

fn accounts_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("session_accounts.json"))
}

fn read_accounts(path: &Path) -> std::collections::BTreeMap<String, String> {
    fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// The account name stored for a session (main or an extra), if any.
pub fn recorded_account(project: &str, name: &str) -> Option<String> {
    read_accounts(&accounts_file(project).ok()?).get(name).cloned()
}

/// Stores the account a session runs on; `None` forgets it.
pub fn set_account(project: &str, name: &str, account: Option<&str>) -> Result<()> {
    let path = accounts_file(project)?;
    let mut m = read_accounts(&path);
    match account {
        Some(a) => m.insert(name.to_string(), a.to_string()),
        None => m.remove(name),
    };
    store::write_atomic(&path, &(serde_json::to_string_pretty(&m)? + "\n"))
}

/// The account a session runs on. Main is always the first account unless the user moved it; with
/// 0 or 1 accounts there is nothing to choose (None: the env stays as it is).
pub fn account_of(recorded: Option<&str>, accs: &[crate::accounts::Account]) -> Option<crate::accounts::Account> {
    if accs.len() <= 1 {
        return None;
    }
    recorded.and_then(|n| accs.iter().find(|a| a.name == n)).or_else(|| accs.first()).cloned()
}

pub fn account_for(project: &str, name: &str, accs: &[crate::accounts::Account]) -> Option<crate::accounts::Account> {
    if accs.len() <= 1 {
        return None;
    }
    account_of(recorded_account(project, name).as_deref(), accs)
}

/// Account name to show next to a session, only with several accounts.
pub fn account_label(project: &str, name: &str, accs: &[crate::accounts::Account]) -> Option<String> {
    account_for(project, name, accs).map(|a| a.name)
}

// ---------- terminals: registry ----------

/// Server key prefix of a terminal: the session `term:<name>`. Use `term_key`.
pub const TERM_PREFIX: &str = "term:";

/// The session name to give `Attached::open`, `restart_request`, `stop_request` for a terminal.
/// The claude conversation id of a session (main or an extra), if it has one yet.
pub fn claude_id(project: &str, name: &str) -> Option<String> {
    if name == MAIN {
        let s = fs::read_to_string(session_id_file(project).ok()?).ok()?;
        return Some(s.trim().to_string()).filter(|s| !s.is_empty());
    }
    extras(project).ok()?.into_iter().find(|e| e.name == name).map(|e| e.id).filter(|s| !s.is_empty())
}

/// Every conversation id this session has had (earlier ones first, the current one last).
pub fn claude_ids(project: &str, name: &str) -> Vec<String> {
    let mut v: Vec<String> = if name == MAIN {
        session_id_file(project).ok().map(|f| read_history(&history_file(&f))).unwrap_or_default()
    } else {
        extras(project).ok().and_then(|l| l.into_iter().find(|e| e.name == name)).map(|e| e.ids).unwrap_or_default()
    };
    v.extend(claude_id(project, name));
    v
}

/// Earlier ids of the main session: `main-session-ids`, one per line (next to `main-session`).
fn history_file(idf: &Path) -> PathBuf {
    idf.with_file_name("main-session-ids")
}

fn read_history(p: &Path) -> Vec<String> {
    fs::read_to_string(p).map(|t| t.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

/// The running claude moved to conversation `new` (SessionStart hook: /clear, resume, compact).
/// Stores it as the session's id and keeps the old one in the history. Returns the old id when
/// something changed.
fn track_in(idf: &Path, extras_path: &Path, name: &str, new: &str) -> Result<Option<String>> {
    let new = new.trim().to_lowercase();
    if !is_uuid(&new) {
        bail!("'{new}' is not a session id");
    }
    if name == MAIN {
        let old = fs::read_to_string(idf).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if old.as_deref() == Some(new.as_str()) {
            return Ok(None);
        }
        if let Some(o) = &old {
            let hf = history_file(idf);
            let mut h = read_history(&hf);
            h.retain(|x| *x != new);
            h.push(o.clone());
            store::write_atomic(&hf, &(h.join("\n") + "\n"))?;
        }
        store::write_atomic(idf, &format!("{new}\n"))?;
        return Ok(Some(old.unwrap_or_default()));
    }
    let mut list = read_extras(extras_path)?;
    let e = list.iter_mut().find(|e| e.name == name).with_context(|| format!("no session '{name}'"))?;
    if e.id == new {
        return Ok(None);
    }
    let old = std::mem::replace(&mut e.id, new.clone());
    e.ids.retain(|x| *x != new);
    if !old.is_empty() {
        e.ids.push(old.clone());
    }
    write_extras(extras_path, &list)?;
    Ok(Some(old))
}

/// The session a hook belongs to: the one that has ever held `started` (the id claude was spawned
/// with, `CLAUDE_SESSION_ID`), which survives a rename; else the one called `name`.
fn tracked_name(idf: &Path, extras_path: &Path, name: &str, started: Option<&str>) -> String {
    let Some(st) = started.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) else { return name.to_string() };
    let main_has = fs::read_to_string(idf).map(|s| s.trim().to_lowercase() == st).unwrap_or(false)
        || read_history(&history_file(idf)).iter().any(|h| h.to_lowercase() == st);
    if main_has {
        return MAIN.to_string();
    }
    let list = read_extras(extras_path).unwrap_or_default();
    match list.iter().find(|e| e.id.to_lowercase() == st || e.ids.iter().any(|i| i.to_lowercase() == st)) {
        Some(e) => e.name.clone(),
        None => name.to_string(),
    }
}

/// `tf session track` (called by claude's SessionStart hook, JSON on stdin; TF_PROJECT and
/// TF_SESSION in the env). Never fails the hook: problems go to the server log.
pub fn track_from_hook(stdin: &str) {
    let (Some(project), Some(name)) = (std::env::var("TF_PROJECT").ok(), std::env::var("TF_SESSION").ok()) else { return };
    let v: Value = serde_json::from_str(stdin).unwrap_or(Value::Null);
    let Some(id) = v.get("session_id").and_then(Value::as_str) else { return };
    let source = v.get("source").and_then(Value::as_str).unwrap_or("?");
    let res = (|| {
        let (idf, ex) = (session_id_file(&project)?, extras_file(&project)?);
        let started = std::env::var("CLAUDE_SESSION_ID").ok();
        let name = tracked_name(&idf, &ex, &name, started.as_deref());
        track_in(&idf, &ex, &name, id).map(|o| (name, o))
    })();
    match res {
        Ok((name, Some(old))) => slog(&format!("{project}/{name}: conversation {} -> {id} ({source})", if old.is_empty() { "-" } else { &old })),
        Ok((_, None)) => {}
        Err(e) => slog(&format!("{project}/{name}: track {id} ({source}) failed: {e:#}")),
    }
}

/// The `--settings` JSON that makes claude call `tf session track` at every SessionStart.
fn track_settings(tf: &str) -> String {
    let cmd = format!("'{}' session track", tf.replace('\'', "'\\''"));
    json!({"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": cmd}]}]}}).to_string()
}

pub fn term_key(name: &str) -> String {
    format!("{TERM_PREFIX}{name}")
}

/// A terminal of a project (a plain shell), as stored in `projects/<p>/terminals.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Terminal {
    pub name: String,
    pub dir: PathBuf,
}

fn terminals_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("terminals.json"))
}

fn read_terminals(path: &Path) -> Result<Vec<Terminal>> {
    let t = match fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => return Ok(vec![]),
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let v: Vec<Value> = serde_json::from_str(&t).with_context(|| format!("parse {}", path.display()))?;
    v.iter()
        .map(|e| {
            let g = |k| e.get(k).and_then(Value::as_str).map(String::from).context(format!("missing {k}"));
            Ok(Terminal { name: g("name")?, dir: PathBuf::from(g("dir")?) })
        })
        .collect()
}

fn write_terminals(path: &Path, list: &[Terminal]) -> Result<()> {
    let v: Vec<Value> = list.iter().map(|e| json!({"name": e.name, "dir": e.dir.to_string_lossy()})).collect();
    store::write_atomic(path, &(serde_json::to_string_pretty(&v)? + "\n"))
}

fn check_term_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        bail!("terminal name is empty");
    }
    if n.chars().count() > 40 {
        bail!("terminal name is longer than 40 characters");
    }
    if n.chars().any(char::is_control) {
        bail!("terminal name has control characters");
    }
    Ok(n.to_string())
}

fn term_taken(list: &[Terminal], name: &str) -> bool {
    list.iter().any(|e| e.name.to_lowercase() == name.to_lowercase())
}

/// Adds a terminal. No name = `term N`; no folder = `default_dir` (the project path).
fn create_term_in(path: &Path, name: Option<&str>, dir: Option<&str>, default_dir: &Path) -> Result<String> {
    let mut list = read_terminals(path)?;
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => check_term_name(n)?,
        None => (1..).map(|n| format!("term {n}")).find(|n| !term_taken(&list, n)).unwrap(),
    };
    if term_taken(&list, &name) {
        bail!("a terminal named '{name}' already exists");
    }
    let dir = match dir.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => store::expand_tilde(d),
        None => default_dir.to_path_buf(),
    };
    if !dir.is_dir() {
        bail!("not a folder: {}", dir.display());
    }
    list.push(Terminal { name: name.clone(), dir });
    write_terminals(path, &list)?;
    Ok(name)
}

fn rename_term_in(path: &Path, from: &str, to: &str) -> Result<()> {
    let to = check_term_name(to)?;
    let mut list = read_terminals(path)?;
    let i = list.iter().position(|e| e.name == from).with_context(|| format!("no terminal named '{from}'"))?;
    if !from.eq_ignore_ascii_case(&to) && term_taken(&list, &to) {
        bail!("a terminal named '{to}' already exists");
    }
    list[i].name = to;
    write_terminals(path, &list)
}

/// Removes a record; Ok even if it is already gone.
fn forget_terminal(path: &Path, name: &str) -> Result<()> {
    let mut list = read_terminals(path)?;
    let n = list.len();
    list.retain(|e| e.name != name);
    if list.len() != n {
        write_terminals(path, &list)?;
    }
    Ok(())
}

/// The terminals of a project, in creation order (running or not).
pub fn terminals(project: &str) -> Result<Vec<Terminal>> {
    read_terminals(&terminals_file(project)?)
}

/// Adds a terminal (no name = `terminal N`, no folder = the project path; the folder must exist);
/// returns its name. The shell starts on the first attach (`Attached::open(project, &term_key(name), ..)`).
pub fn create_terminal(project: &str, name: Option<&str>, dir: Option<&str>) -> Result<String> {
    let p = tf_core::find_project(Some(project))?;
    let default = p.path.clone().context("PROJECT.md has no path")?;
    create_term_in(&p.dir.join("terminals.json"), name, dir, &default)
}

/// Renames a terminal, and the running one too.
pub fn rename_terminal(project: &str, from: &str, to: &str) -> Result<()> {
    rename_term_in(&terminals_file(project)?, from, to)?;
    if UnixStream::connect(socket_path()).is_ok() {
        let _ = request(b'M', json!({"project": project, "from": term_key(from), "to": term_key(to.trim())}).to_string().as_bytes());
    }
    Ok(())
}

/// Closes a terminal: stops its shell if running and removes the record.
pub fn close_terminal(project: &str, name: &str) -> Result<()> {
    let path = terminals_file(project)?;
    if !read_terminals(&path)?.iter().any(|e| e.name == name) {
        bail!("no terminal named '{name}'");
    }
    forget_terminal(&path, name)?;
    if UnixStream::connect(socket_path()).is_ok() {
        let _ = request(b'K', json!({"project": project, "name": term_key(name)}).to_string().as_bytes());
    }
    Ok(())
}

/// Restarts a terminal: a fresh shell in the same folder (also when it was ended: that starts it).
pub fn restart_terminal(project: &str, name: &str) -> Result<()> {
    if live_terminals().iter().any(|t| t.project == project && t.name == name) {
        restart_request(project, &term_key(name)).map(|_| ())
    } else {
        drop(Attached::open(project, &term_key(name), 80, 24)?);
        Ok(())
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A running session, as the server lists it.
#[derive(Clone, Debug)]
pub struct LiveSession {
    pub project: String,
    pub name: String,
    pub pid: u32,
    pub clients: usize,
    /// epoch ms of the last PTY output
    pub last_output: u64,
}

/// Sessions running in the server (empty if the server is not running). Terminals are not
/// included, see `live_terminals`.
pub fn live() -> Vec<LiveSession> {
    live_all().into_iter().filter(|(t, _)| !t).map(|(_, s)| s).collect()
}

/// Terminals running in the server; `name` is the terminal's own name (no `term:` prefix).
/// A terminal of `terminals(project)` that is not here is ended (stopped by the server).
pub fn live_terminals() -> Vec<LiveSession> {
    live_all()
        .into_iter()
        .filter(|(t, _)| *t)
        .map(|(_, mut s)| {
            s.name = s.name.strip_prefix(TERM_PREFIX).unwrap_or(&s.name).to_string();
            s
        })
        .collect()
}

fn live_all() -> Vec<(bool, LiveSession)> {
    let Ok((b'L', p)) = request(b'L', b"") else { return vec![] };
    let Ok(v) = serde_json::from_slice::<Vec<Value>>(&p) else { return vec![] };
    v.iter()
        .filter_map(|s| {
            Some((s["terminal"].as_bool().unwrap_or(false), LiveSession {
                project: s["project"].as_str()?.to_string(),
                name: s["name"].as_str().unwrap_or(MAIN).to_string(),
                pid: s["pid"].as_u64().unwrap_or(0) as u32,
                clients: s["clients"].as_u64().unwrap_or(0) as usize,
                last_output: s["last_output"].as_u64().unwrap_or(0),
            }))
        })
        .collect()
}

// ---------- framing ----------

pub fn send(w: &mut impl Write, ty: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(ty);
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

pub fn recv(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    let mut p = vec![0u8; n];
    r.read_exact(&mut p)?;
    Ok((h[0], p))
}

// ---------- server ----------

struct Session {
    project: String,
    name: String,
    /// epoch ms of the last PTY output
    last_output: u64,
    /// PTY master, for writing input and resizing
    master: File,
    child: Child,
    parser: vt100::Parser,
    clients: Vec<(usize, UnixStream)>,
    /// the server asked the process to stop (kill, restart, shutdown, close)
    stop_requested: bool,
    /// terminals.json of the project, for a terminal; None for a claude session
    terminals: Option<PathBuf>,
}

type Sessions = Arc<Mutex<HashMap<(String, String), Arc<Mutex<Session>>>>>;

/// When this server process started (epoch ms), reported to clients.
static STARTED: AtomicU64 = AtomicU64::new(0);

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

fn name_of(v: &Value) -> String {
    v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(MAIN).to_string()
}

fn size_of(v: &Value) -> (u16, u16) {
    let g = |k| v.get(k).and_then(Value::as_u64).unwrap_or(0).clamp(2, 1000) as u16;
    (g("cols"), g("rows"))
}

fn handle_client(mut conn: UnixStream, id: usize, sessions: &Sessions) -> Result<()> {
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
fn snapshot(parser: &mut vt100::Parser) -> Vec<u8> {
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

fn resize(s: &mut Session, cols: u16, rows: u16) {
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
fn restart_session(sessions: &Sessions, project: &str, name: &str) -> Result<u32> {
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

fn get_or_start(sessions: &Sessions, project: &str, name: &str, cols: u16, rows: u16) -> Result<Arc<Mutex<Session>>> {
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
fn transcript_exists(id: &str) -> bool {
    find_transcript(id).is_some()
}

/// Where claude keeps its data: $CLAUDE_CONFIG_DIR and any `~/.claude*` (a wrapper may pick one
/// by folder).
fn config_bases() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut bases: Vec<PathBuf> = std::env::var("CLAUDE_CONFIG_DIR").map(PathBuf::from).into_iter().collect();
    if let Ok(rd) = fs::read_dir(&home) {
        bases.extend(rd.flatten().filter(|d| d.file_name().to_string_lossy().starts_with(".claude")).map(|d| d.path()));
    }
    bases
}

/// claude's own state for a process (`status` in `<config dir>/sessions/<pid>.json`, e.g. "idle"),
/// None when claude wrote no such file.
fn claude_status(pid: u32) -> Option<String> {
    let name = format!("{pid}.json");
    config_bases().iter().find_map(|b| {
        let v: Value = serde_json::from_slice(&fs::read(b.join("sessions").join(&name)).ok()?).ok()?;
        v["status"].as_str().map(str::to_string)
    })
}

/// Is a turn really running? claude's own status wins ("idle" = not busy, anything else = busy);
/// without it, PTY output within BUSY_MS (an idle claude redraws too, so this is only a fallback).
pub fn decide_busy(status: Option<&str>, last_output: u64, now_ms: u64) -> bool {
    match status {
        Some(st) => st != "idle",
        None => now_ms.saturating_sub(last_output) < BUSY_MS,
    }
}

impl LiveSession {
    pub fn is_busy(&self) -> bool {
        decide_busy(claude_status(self.pid).as_deref(), self.last_output, now_ms())
    }
}

/// The transcript claude keeps for a session: `<config dir>/projects/<cwd>/<id>.jsonl`.
pub fn find_transcript(id: &str) -> Option<PathBuf> {
    find_transcript_in(&config_bases(), id)
}

fn find_transcript_in(bases: &[PathBuf], id: &str) -> Option<PathBuf> {
    if !is_uuid(id) {
        return None;
    }
    let name = format!("{id}.jsonl");
    bases.iter().find_map(|b| fs::read_dir(b.join("projects")).ok()?.flatten().map(|d| d.path().join(&name)).find(|p| p.exists()))
}

/// The shell line that continues a session outside tf: `cd '<folder>' && [CLAUDE_CONFIG_DIR=…]
/// TF_PROJECT=… TF_AS=main claude --resume <id>`. `config` is the claude config dir holding the
/// transcript, given only when it is not the default `~/.claude`.
fn format_resume_command(cwd: &Path, config: Option<&Path>, project: &str, cmd: &str, id: &str) -> String {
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
    // same folder choice as start(): where the conversation began, else the project folder
    let mut cwd = p.path.clone().unwrap_or_default();
    if let Some(orig) = transcript_cwd(&tr).filter(|o| o.is_dir()) {
        cwd = orig;
    }
    // <config>/projects/<folder>/<id>.jsonl
    let base = tr.parent().and_then(Path::parent).and_then(Path::parent).map(Path::to_path_buf);
    let default = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude");
    let mut config = base.filter(|b| *b != default);
    // several accounts: the session's own account decides the config dir
    if let Some(a) = account_for(project, name, &crate::accounts::load().0) {
        config = a.env_dir().map(PathBuf::from);
    }
    let cmd = p.card.front.get("main_cmd").unwrap_or_else(|| "claude".into());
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
fn encode_cwd(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn first_user_message(path: &Path) -> Option<String> {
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

fn recent_in(bases: &[PathBuf], cwd: &Path) -> Vec<Conversation> {
    let enc = encode_cwd(cwd);
    let mut files: Vec<(u64, PathBuf)> = vec![];
    for b in bases {
        let Ok(rd) = fs::read_dir(b.join("projects").join(&enc)) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "jsonl") && p.file_stem().is_some_and(|s| is_uuid(&s.to_string_lossy())) {
                let m = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                files.push((m.map(|d| d.as_secs()).unwrap_or(0), p));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .filter_map(|(mtime, p)| {
            Some(Conversation { id: p.file_stem()?.to_string_lossy().into_owned(), title: first_user_message(&p)?, mtime })
        })
        .take(30)
        .collect()
}

/// The latest conversations claude has for a folder (newest first, at most 30). Conversations
/// without a user message are left out.
pub fn recent_conversations(cwd: &Path) -> Vec<Conversation> {
    recent_in(&config_bases(), cwd)
}

/// Best effort: is a claude process outside tf running this conversation? (a process has the
/// transcript open, or has the id on its command line). For a warning only.
pub fn outside_writer(id: &str) -> bool {
    let run = |cmd: &str, args: &[&str]| {
        Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    if let Some(p) = find_transcript(id) {
        if run("lsof", &["-t", &p.to_string_lossy()]).is_some_and(|o| !o.trim().is_empty()) {
            return true;
        }
    }
    is_uuid(id)
        && run("ps", &["-axo", "command="]).is_some_and(|o| o.lines().any(|l| l.contains(id) && l.contains("claude") && !l.contains("ps -axo")))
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

fn start(project: &str, name: &str, cols: u16, rows: u16) -> Result<Session> {
    if let Some(t) = name.strip_prefix(TERM_PREFIX) {
        let file = terminals_file(project)?;
        let rec = read_terminals(&file)?
            .into_iter()
            .find(|r| r.name == t)
            .with_context(|| format!("no terminal '{t}' in {project}"))?;
        if !rec.dir.is_dir() {
            bail!("terminal folder does not exist: {}", rec.dir.display());
        }
        return spawn(project, name, &shell(), vec!["-l".into()], &rec.dir, Some(file), cols, rows);
    }
    let p = tf_core::find_project(Some(project))?;
    let cwd = p.path.clone().context("PROJECT.md has no path")?;
    if !cwd.is_dir() {
        bail!("project path does not exist: {}", cwd.display());
    }
    let mut args: Vec<String> = vec![];
    let mut cwd = cwd;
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
    // a conversation started in another folder only resumes from that folder
    if let Some(orig) = find_transcript(&resumed_id).and_then(|t| transcript_cwd(&t)) {
        if orig.is_dir() && orig.canonicalize().ok() != cwd.canonicalize().ok() {
            slog(&format!("{project}/{name}: conversation lives in {}, starting there", orig.display()));
            cwd = orig;
        }
    }
    args.extend(["-n".into(), claude_title(project, name)]);
    if let Ok(tf) = std::env::current_exe() {
        args.extend(["--settings".into(), track_settings(&tf.to_string_lossy())]);
    }
    if let Some(h) = dirs_home() {
        install_skill(&h.join(".claude/skills/taskflow"), &|m| slog(m));
    }
    let cmd = p.card.front.get("main_cmd").unwrap_or_else(|| "claude".into());
    let acct = account_for(project, name, &crate::accounts::load().0);
    spawn_as(project, name, &cmd, args, &cwd, None, cols, rows, acct.as_ref())
}

const SKILL: &str = include_str!("../../../skill/taskflow/SKILL.md");

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Keep `<dir>/SKILL.md` equal to the copy built into this binary. A symlinked `dir` is the user's
/// own checkout: left alone, and the log says so.
fn install_skill(dir: &Path, log: &dyn Fn(&str)) {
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

/// The title claude shows for a session (`/resume` picker, prompt box): `<project>/<name>`.
/// Computed at every start from the stored tf name, so a rename shows on the next start.
pub fn claude_title(project: &str, name: &str) -> String {
    format!("{project}/{name}")
}

/// The user's login shell: $SHELL, else /bin/zsh.
fn shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/bin/zsh".into())
}

/// Starts `cmd` in a new PTY. `terminals` is the registry file when this is a terminal (a plain
/// shell: no TF_AS, record deleted if the shell exits by itself).
#[allow(clippy::too_many_arguments)]
fn spawn(project: &str, name: &str, cmd: &str, args: Vec<String>, cwd: &Path, terminals: Option<PathBuf>, cols: u16, rows: u16) -> Result<Session> {
    spawn_as(project, name, cmd, args, cwd, terminals, cols, rows, None)
}

/// `spawn` on a Claude account: its `CLAUDE_CONFIG_DIR` (unset for the default dir). None: the env as is.
#[allow(clippy::too_many_arguments)]
fn spawn_as(project: &str, name: &str, cmd: &str, args: Vec<String>, cwd: &Path, terminals: Option<PathBuf>, cols: u16, rows: u16, acct: Option<&crate::accounts::Account>) -> Result<Session> {
    let cmd = cmd.to_string();
    let (mut master, mut slave): (RawFd, RawFd) = (0, 0);
    let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } != 0 {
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
    let mut c = Command::new(&cmd);
    c.args(&args)
        .current_dir(cwd)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TF_PROJECT", project)
        .env("TASKFLOW_HOME", store::home())
        .env("PATH", crate::run::path_with_tf())
        .stdin(dup(slave)?)
        .stdout(dup(slave)?)
        .stderr(dup(slave)?);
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
    crate::run::scrub_claude_env(&mut c);
    if let Some(a) = acct {
        crate::accounts::apply_env(&mut c, a);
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
    let child = c.spawn().with_context(|| format!("failed to start {cmd}"));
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
fn pump(sessions: Sessions, s: Arc<Mutex<Session>>) {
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
fn answer_queries(s: &mut Session, out: &[u8]) {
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
    let mut c = Command::new(exe);
    c.arg("server").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        c.pre_exec(|| {
            // detach from the terminal: closing the tab must not kill the server
            libc::setsid();
            Ok(())
        });
    }
    let mut child = c.spawn().context("failed to start tf server")?;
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
fn fmt_epoch_ms(ms: u64) -> String {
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
fn check_server_version() -> Result<()> {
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
    let names = live().into_iter().filter(|s| s.project == project).map(|s| s.name).chain(
        live_terminals().into_iter().filter(|s| s.project == project).map(|s| term_key(&s.name)),
    );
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

fn restart_hint() -> &'static str {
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
fn offer_server_restart() -> Result<bool> {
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
    let all = v.into_iter().map(|s| (s.project, s.name.clone(), s.name, "")).chain(
        terms.into_iter().map(|s| (s.project, term_key(&s.name), s.name, "terminal ")),
    );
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
mod tests {
    use super::*;

    #[test]
    fn server_info_parses_new_and_old_replies() {
        let new = ServerInfo::parse(br#"{"proto":2,"build":"9.9.9 (x)","started":1000}"#).unwrap();
        assert_eq!((new.proto, new.build.as_deref(), new.started), (2, Some("9.9.9 (x)"), 1000));
        assert!(new.outdated());
        let me = format!(r#"{{"proto":2,"build":"{}","started":0}}"#, env!("TF_VERSION"));
        assert!(!ServerInfo::parse(me.as_bytes()).unwrap().outdated());
        let old = ServerInfo::parse(b"2").unwrap();
        assert_eq!((old.proto, old.build.clone()), (2, None));
        assert!(old.outdated());
        assert!(old.older_message().starts_with("tf server is older than tf"));
    }

    #[test]
    fn snapshot_carries_history() {
        let mut server = vt100::Parser::new(5, 20, SCROLLBACK);
        for i in 0..30 {
            server.process(format!("line {i}\r\n").as_bytes());
        }
        let snap = snapshot(&mut server);
        assert_eq!(server.screen().scrollback(), 0);
        let mut client = vt100::Parser::new(5, 20, SCROLLBACK);
        client.process(&snap);
        assert_eq!(client.screen().contents(), server.screen().contents());
        client.set_scrollback(usize::MAX);
        let max = client.screen().scrollback();
        assert!(max >= 25, "history kept: {max}");
        assert!(client.screen().contents().starts_with("line 0\n"), "{:?}", client.screen().contents());
    }

    #[test]
    fn scrollback_is_capped() {
        let mut p = vt100::Parser::new(5, 20, SCROLLBACK);
        for i in 0..SCROLLBACK + 500 {
            p.process(format!("l{i}\r\n").as_bytes());
        }
        p.set_scrollback(usize::MAX);
        assert_eq!(p.screen().scrollback(), SCROLLBACK);
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-sess-{}", new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d.join("sessions.json")
    }

    fn names(p: &Path) -> Vec<String> {
        read_extras(p).unwrap().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn create_named_and_auto() {
        let p = tmp();
        assert!(read_extras(&p).unwrap().is_empty());
        assert_eq!(create_in(&p, Some("  research "), None, "", &[]).unwrap(), "research");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 2");
        assert_eq!(create_in(&p, Some(""), None, "", &[]).unwrap(), "session 3");
        assert_eq!(names(&p), ["research", "session 2", "session 3"]);
        let l = read_extras(&p).unwrap();
        assert!(l.iter().all(|e| e.id.len() == 36));
        assert_ne!(l[0].id, l[1].id);
    }

    #[test]
    fn auto_name_takes_smallest_free() {
        let p = tmp();
        for _ in 0..3 {
            create_in(&p, None, None, "", &[]).unwrap();
        }
        close_in(&p, "session 3").unwrap();
        close_in(&p, "session 2").unwrap();
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 2");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 3");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 5");
    }

    #[test]
    fn invalid_and_duplicate_names() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        assert!(create_in(&p, Some("a"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("A"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("main"), None, "", &[]).is_err());
        assert!(create_in(&p, Some(" Main "), None, "", &[]).is_err());
        assert!(create_in(&p, Some("term:foo"), None, "", &[]).is_err());
        assert!(create_in(&p, Some(&"x".repeat(41)), None, "", &[]).is_err());
        assert!(create_in(&p, Some(&"x".repeat(40)), None, "", &[]).is_ok());
        assert!(create_in(&p, Some("a\u{7}b"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("a\nb"), None, "", &[]).is_err());
        assert_eq!(names(&p).len(), 2);
    }

    #[test]
    fn rename_rules() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        let id = read_extras(&p).unwrap()[0].id.clone();
        rename_in(&p, "a", "c").unwrap();
        assert_eq!(names(&p), ["c", "b"]);
        assert_eq!(read_extras(&p).unwrap()[0].id, id, "id stays");
        assert!(rename_in(&p, "c", "b").is_err());
        assert!(rename_in(&p, "c", "main").is_err());
        assert!(rename_in(&p, "c", " ").is_err());
        assert!(rename_in(&p, "nope", "x").is_err());
        assert!(rename_in(&p, "main", "x").unwrap_err().to_string().contains("can't be renamed"));
        rename_in(&p, "c", "C").unwrap();
        assert_eq!(names(&p), ["C", "b"]);
    }

    #[test]
    fn close_rules() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        close_in(&p, "a").unwrap();
        assert_eq!(names(&p), ["b"]);
        assert!(close_in(&p, "a").is_err());
        assert!(close_in(&p, "main").unwrap_err().to_string().contains("can't be closed"));
        assert_eq!(names(&p), ["b"]);
    }

    #[test]
    fn persistence_round_trip() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, None, None, "", &[]).unwrap();
        let before = read_extras(&p).unwrap();
        assert_eq!(read_extras(&p).unwrap(), before);
        let text = fs::read_to_string(&p).unwrap();
        assert!(text.trim_start().starts_with('['));
        let v = parse_extras(&text).unwrap();
        assert_eq!(v, before);
    }

    const ID1: &str = "11111111-1111-4111-8111-111111111111";
    const ID2: &str = "22222222-2222-4222-8222-222222222222";
    const ID3: &str = "33333333-3333-4333-8333-333333333333";

    /// A fake config dir with transcripts; returns its base.
    fn fake_base() -> PathBuf {
        let b = std::env::temp_dir().join(format!("tf-cfg-{}", new_uuid()));
        let w = |dir: &str, id: &str, body: &str| {
            let d = b.join("projects").join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(format!("{id}.jsonl")), body).unwrap();
        };
        w("-tmp-proj", ID1, "{\"type\":\"summary\"}\n{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"message\":{\"role\":\"user\",\"content\":\"  hello\\n  world \"}}\n");
        w("-tmp-proj", ID2, "{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"isMeta\":true,\"message\":{\"content\":\"meta\"}}\n{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"second\"}]}}\n");
        w("-other-dir", ID3, "{\"type\":\"user\",\"cwd\":\"/other/dir\",\"message\":{\"content\":\"elsewhere\"}}\n");
        b
    }

    #[test]
    fn uuid_check() {
        assert!(is_uuid(ID1));
        assert!(is_uuid("0123abcd-0123-4abc-8abc-0123456789ab"));
        assert!(!is_uuid("nope"));
        assert!(!is_uuid(&ID1.replace('-', "")));
        assert!(!is_uuid("1111111g-1111-4111-8111-111111111111"));
        assert!(!is_uuid(""));
    }

    #[test]
    fn find_transcript_and_cwd_on_fake_dir() {
        let b = vec![fake_base()];
        let t = find_transcript_in(&b, ID3).unwrap();
        assert!(t.ends_with("-other-dir/33333333-3333-4333-8333-333333333333.jsonl"));
        assert_eq!(transcript_cwd(&t), Some(PathBuf::from("/other/dir")));
        assert_eq!(transcript_cwd(&find_transcript_in(&b, ID1).unwrap()), Some(PathBuf::from("/tmp/proj")));
        assert!(find_transcript_in(&b, "44444444-4444-4444-8444-444444444444").is_none());
        assert!(find_transcript_in(&b, "../../etc/passwd").is_none());
        assert!(find_transcript_in(&[], ID1).is_none());
        assert_eq!(transcript_cwd(Path::new("/no/such/file")), None);
    }

    #[test]
    fn recent_conversations_of_a_folder() {
        let b = vec![fake_base()];
        let r = recent_in(&b, Path::new("/tmp/proj"));
        let mut ids: Vec<&str> = r.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, [ID1, ID2]);
        assert_eq!(r.iter().find(|c| c.id == ID1).unwrap().title, "hello world");
        assert_eq!(r.iter().find(|c| c.id == ID2).unwrap().title, "second");
        assert!(r.iter().all(|c| c.mtime > 0));
        assert!(recent_in(&b, Path::new("/nothing/here")).is_empty());
        let o = recent_in(&b, Path::new("/other/dir"));
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].id, ID3);
    }

    #[test]
    fn adopt_existing_id_as_extra() {
        let b = vec![fake_base()];
        let p = tmp();
        assert_eq!(create_in(&p, Some("old"), Some(ID1), "", &b).unwrap(), "old");
        let l = read_extras(&p).unwrap();
        assert_eq!(l, [Extra { name: "old".into(), id: ID1.into(), ids: vec![] }]);
        // an id from another folder is fine, case does not matter
        create_in(&p, None, Some(&ID3.to_uppercase()), "", &b).unwrap();
        assert_eq!(read_extras(&p).unwrap()[1].id, ID3);
    }

    #[test]
    fn adopt_rejects_duplicates_unknown_and_bad_ids() {
        let b = vec![fake_base()];
        let p = tmp();
        create_in(&p, Some("a"), Some(ID1), "", &b).unwrap();
        let e = create_in(&p, Some("b"), Some(ID1), "", &b).unwrap_err().to_string();
        assert!(e.contains("already open as session 'a'"), "{e}");
        let e = create_in(&p, Some("b"), Some(ID2), ID2, &b).unwrap_err().to_string();
        assert!(e.contains("already the main"), "{e}");
        let e = create_in(&p, Some("b"), Some("44444444-4444-4444-8444-444444444444"), "", &b).unwrap_err().to_string();
        assert!(e.contains("no such conversation"), "{e}");
        assert!(create_in(&p, Some("b"), Some("not-a-uuid"), "", &b).is_err());
        assert!(create_in(&p, Some("b"), Some("../x"), "", &b).is_err());
        // name rules still apply, and a failed add changes nothing
        assert!(create_in(&p, Some("a"), Some(ID2), "", &b).is_err());
        assert!(create_in(&p, Some("main"), Some(ID2), "", &b).is_err());
        assert!(create_in(&p, Some(&"x".repeat(41)), Some(ID2), "", &b).is_err());
        assert_eq!(names(&p), ["a"]);
        // empty resume means a new session
        create_in(&p, Some("n"), Some("  "), "", &b).unwrap();
        assert!(read_extras(&p).unwrap()[1].id.len() == 36);
    }

    #[test]
    fn adopt_main_keeps_old_id() {
        let b = vec![fake_base()];
        let p = tmp();
        let idf = p.with_file_name("main-session");
        fs::write(&idf, format!("{ID1}\n")).unwrap();
        assert_eq!(adopt_main_in(&idf, &p, ID3, &b).unwrap(), Some("main (old)".to_string()));
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID3);
        assert_eq!(read_extras(&p).unwrap(), [Extra { name: "main (old)".into(), id: ID1.into(), ids: vec![] }]);
        // same id again: it is main now; an extra's id: refused; nothing changes
        assert!(adopt_main_in(&idf, &p, ID3, &b).is_err());
        assert!(adopt_main_in(&idf, &p, ID1, &b).is_err());
        assert!(adopt_main_in(&idf, &p, "44444444-4444-4444-8444-444444444444", &b).is_err());
        assert!(adopt_main_in(&idf, &p, "junk", &b).is_err());
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID3);
        assert_eq!(names(&p), ["main (old)"]);
        // a second swap needs a free name
        assert_eq!(adopt_main_in(&idf, &p, ID2, &b).unwrap(), Some("main (old 2)".to_string()));
    }

    #[test]
    fn adopt_main_without_old_transcript() {
        let b = vec![fake_base()];
        let p = tmp();
        let idf = p.with_file_name("main-session");
        // no old id, or an old id with no transcript: nothing to keep
        assert_eq!(adopt_main_in(&idf, &p, ID1, &b).unwrap(), None);
        fs::write(&idf, "99999999-9999-4999-8999-999999999999\n").unwrap();
        assert_eq!(adopt_main_in(&idf, &p, ID2, &b).unwrap(), None);
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID2);
        assert!(read_extras(&p).unwrap().is_empty());
    }

    #[test]
    fn extras_get_their_own_ids() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        let l = read_extras(&p).unwrap();
        assert_ne!(l[0].id, l[1].id);
        assert!(l.iter().all(|e| e.id.len() == 36));
    }

    #[test]
    fn attach_name_is_kept() {
        assert_eq!(name_of(&json!({"name": "session 2"})), "session 2");
        assert_eq!(name_of(&json!({"project": "x"})), MAIN);
    }

    fn tdir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-term-{}", new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn terminal_create_rename_close() {
        let d = tdir();
        let reg = d.join("terminals.json");
        let sub = d.join("scripts");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(create_term_in(&reg, Some(" zsh "), None, &d).unwrap(), "zsh");
        assert_eq!(create_term_in(&reg, None, Some(sub.to_str().unwrap()), &d).unwrap(), "term 1");
        assert_eq!(create_term_in(&reg, Some("  "), None, &d).unwrap(), "term 2", "blank name = auto");
        let l = read_terminals(&reg).unwrap();
        assert_eq!((l[0].dir.clone(), l[1].dir.clone()), (d.clone(), sub.clone()));
        assert!(create_term_in(&reg, Some("ZSH"), None, &d).is_err(), "duplicate");
        assert!(create_term_in(&reg, Some(""), Some("/no/such/dir"), &d).is_err(), "not a dir");
        assert!(create_term_in(&reg, Some("x\ny"), None, &d).is_err());
        assert!(create_term_in(&reg, Some(&"a".repeat(41)), None, &d).is_err());
        rename_term_in(&reg, "zsh", "ssh box").unwrap();
        assert!(rename_term_in(&reg, "ssh box", "term 1").is_err());
        assert!(rename_term_in(&reg, "nope", "z").is_err());
        forget_terminal(&reg, "ssh box").unwrap();
        forget_terminal(&reg, "ssh box").unwrap();
        let l = read_terminals(&reg).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].name, "term 1");
        assert_eq!(term_key("a"), "term:a");
    }

    /// reads the session's screen until `pred` or ~5 s
    fn wait_screen(s: &Arc<Mutex<Session>>, pred: impl Fn(&str) -> bool) -> bool {
        for _ in 0..100 {
            if pred(&s.lock().unwrap().parser.screen().contents()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn terminal_runs_shell_in_folder_and_self_exit_deletes_record() {
        let d = tdir();
        let reg = d.join("terminals.json");
        create_term_in(&reg, Some("t"), None, &d).unwrap();
        create_term_in(&reg, Some("keep"), None, &d).unwrap();
        std::env::set_var("SHELL", "/bin/sh");
        assert_eq!(shell(), "/bin/sh");
        let sessions: Sessions = Arc::default();
        let mk = |name: &str| {
            let s = Arc::new(Mutex::new(spawn("p", &term_key(name), &shell(), vec!["-l".into()], &d, Some(reg.clone()), 80, 24).unwrap()));
            sessions.lock().unwrap().insert(("p".into(), term_key(name)), s.clone());
            let (se, s2) = (sessions.clone(), s.clone());
            std::thread::spawn(move || pump(se, s2));
            s
        };
        let s = mk("t");
        s.lock().unwrap().master.write_all(b"echo cwd=$(pwd) as=${TF_AS-unset} proj=$TF_PROJECT\n").unwrap();
        let want = format!("cwd={} as=unset proj=p", d.display());
        assert!(wait_screen(&s, |c| c.contains(&want)), "{}", s.lock().unwrap().parser.screen().contents());
        // terminals are flagged for the list, sessions are not
        assert!(s.lock().unwrap().terminals.is_some());
        // exit by itself: record goes, entry goes
        s.lock().unwrap().master.write_all(b"exit\n").unwrap();
        for _ in 0..100 {
            if sessions.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sessions.lock().unwrap().is_empty());
        assert_eq!(read_terminals(&reg).unwrap().iter().map(|t| t.name.clone()).collect::<Vec<_>>(), vec!["keep"]);
        // stopped by the server (as shutdown/kill/restart do): record stays
        let k = mk("keep");
        let pid = {
            let mut g = k.lock().unwrap();
            g.stop_requested = true;
            g.child.id()
        };
        unsafe { libc::kill(pid as i32, libc::SIGHUP) };
        for _ in 0..100 {
            if sessions.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sessions.lock().unwrap().is_empty());
        assert_eq!(read_terminals(&reg).unwrap().len(), 1, "stopped by server keeps the record");
    }

    #[test]
    fn old_server_is_detected() {
        // a server that closes the connection on the unknown 'V' message, like a pre-T-24 one
        let dir = std::env::temp_dir().join(format!("tf-old-{}", new_uuid()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let l = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                drop(c);
            }
        });
        let mut c = UnixStream::connect(&sock).unwrap();
        send(&mut c, b'V', b"").unwrap();
        assert!(recv(&mut c).is_err());
    }
}

#[cfg(test)]
mod track_tests {
    use super::*;
    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";
    const C: &str = "33333333-3333-4333-8333-333333333333";

    #[test]
    fn track_main_and_extra() {
        let d = std::env::temp_dir().join(format!("tf-track-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (idf, ex) = (d.join("main-session"), d.join("sessions.json"));
        fs::write(&idf, format!("{A}\n")).unwrap();
        assert_eq!(track_in(&idf, &ex, MAIN, A).unwrap(), None);
        assert_eq!(track_in(&idf, &ex, MAIN, B).unwrap(), Some(A.into()));
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), B);
        assert_eq!(track_in(&idf, &ex, MAIN, C).unwrap(), Some(B.into()));
        assert_eq!(read_history(&history_file(&idf)), [A, B]);
        assert!(track_in(&idf, &ex, MAIN, "nope").is_err());

        write_extras(&ex, &[Extra { name: "s2".into(), id: A.into(), ids: vec![] }]).unwrap();
        assert_eq!(track_in(&idf, &ex, "s2", B).unwrap(), Some(A.into()));
        assert_eq!(track_in(&idf, &ex, "s2", B).unwrap(), None);
        let l = read_extras(&ex).unwrap();
        assert_eq!((l[0].id.as_str(), l[0].ids.clone()), (B, vec![A.to_string()]));
        assert!(track_in(&idf, &ex, "zz", B).is_err());
        // an old registry (no ids key) still reads
        fs::write(&ex, format!(r#"[{{"name":"x","id":"{A}"}}]"#)).unwrap();
        assert!(read_extras(&ex).unwrap()[0].ids.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_then_track() {
        let d = std::env::temp_dir().join(format!("tf-track2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let (idf, ex) = (d.join("main-session"), d.join("sessions.json"));
        fs::write(&idf, format!("{C}\n")).unwrap();
        write_extras(&ex, &[Extra { name: "old".into(), id: A.into(), ids: vec![] }]).unwrap();
        rename_in(&ex, "old", "new").unwrap();
        // the running claude still says TF_SESSION=old, CLAUDE_SESSION_ID=A
        let n = tracked_name(&idf, &ex, "old", Some(A));
        assert_eq!(n, "new");
        assert_eq!(track_in(&idf, &ex, &n, B).unwrap(), Some(A.into()));
        // after a second /clear the spawn id A is still in the history
        assert_eq!(tracked_name(&idf, &ex, "old", Some(A)), "new");
        // main is found by its spawn id too, whatever TF_SESSION says
        assert_eq!(tracked_name(&idf, &ex, "x", Some(C)), MAIN);
        assert_eq!(tracked_name(&idf, &ex, "x", None), "x");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn settings_has_hook() {
        let v: Value = serde_json::from_str(&track_settings("/a b/tf")).unwrap();
        assert_eq!(v["hooks"]["SessionStart"][0]["hooks"][0]["command"], "'/a b/tf' session track");
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;
    use crate::accounts::Account;

    fn a(n: &str) -> Account {
        Account { name: n.into(), config_dir: format!("/d/{n}"), chrome: false }
    }

    #[test]
    fn main_is_the_first_account_unless_moved() {
        let accs = vec![a("one"), a("two")];
        assert_eq!(account_of(None, &accs).unwrap().name, "one");
        assert_eq!(account_of(Some("two"), &accs).unwrap().name, "two");
        assert_eq!(account_of(Some("gone"), &accs).unwrap().name, "one", "an unknown name falls back to the first");
    }

    #[test]
    fn one_or_no_account_leaves_the_env_alone() {
        assert!(account_of(Some("one"), &[]).is_none());
        assert!(account_of(None, &[a("one")]).is_none());
    }
}
