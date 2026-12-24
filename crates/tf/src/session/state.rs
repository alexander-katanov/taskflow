#![allow(unused_imports)]
use super::*;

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

pub(super) fn server_log() -> PathBuf {
    store::home().join("server.log")
}

pub(super) fn slog(msg: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(server_log()) {
        let _ = writeln!(f, "{} {msg}", store::now_full());
    }
}

/// Where the main session's id is kept: `projects/<p>/main-session`.
pub(super) fn session_id_file(project: &str) -> Result<PathBuf> {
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

pub(super) fn extras_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("sessions.json"))
}

pub(super) fn read_extras(path: &Path) -> Result<Vec<Extra>> {
    match fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(vec![]),
        Ok(t) => parse_extras(&t).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn parse_extras(text: &str) -> Result<Vec<Extra>> {
    let v: Vec<Value> = serde_json::from_str(text)?;
    v.iter()
        .map(|e| {
            let g = |k| e.get(k).and_then(Value::as_str).map(String::from).context(format!("missing {k}"));
            let ids = e
                .get("ids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            Ok(Extra { name: g("name")?, id: g("id")?, ids })
        })
        .collect()
}

pub(super) fn write_extras(path: &Path, list: &[Extra]) -> Result<()> {
    let v: Vec<Value> = list
        .iter()
        .map(|e| if e.ids.is_empty() { json!({"name": e.name, "id": e.id}) } else { json!({"name": e.name, "id": e.id, "ids": e.ids}) })
        .collect();
    store::write_atomic(path, &(serde_json::to_string_pretty(&v)? + "\n"))
}

/// Trimmed name if it is acceptable for a session: not empty, not `main`, at most 40 chars, no
/// control characters.
pub(super) fn check_name(name: &str) -> Result<String> {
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

pub(super) fn taken(list: &[Extra], name: &str) -> bool {
    list.iter().any(|e| e.name.to_lowercase() == name.to_lowercase())
}

/// The smallest free `session N`, N >= 2.
pub(super) fn auto_name(list: &[Extra]) -> String {
    (2..).map(|n| format!("session {n}")).find(|n| !taken(list, n)).unwrap()
}

/// Is `s` a canonical UUID (8-4-4-4-12 hex)?
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Checks that `id` can be adopted: a UUID with an existing transcript, and not already used by
/// the main session (`main_id`) or an extra.
pub(super) fn check_adoptable(id: &str, main_id: &str, list: &[Extra], bases: &[PathBuf]) -> Result<()> {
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
pub(super) fn create_in(path: &Path, name: Option<&str>, resume: Option<&str>, main_id: &str, bases: &[PathBuf]) -> Result<String> {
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
pub(super) fn adopt_main_in(idf: &Path, extras_path: &Path, id: &str, bases: &[PathBuf]) -> Result<Option<String>> {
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

pub(super) fn rename_in(path: &Path, from: &str, to: &str) -> Result<()> {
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

pub(super) fn close_in(path: &Path, name: &str) -> Result<()> {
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

/// `extras` for a caller that has the project's folder already.
pub fn extras_in(project_dir: &Path) -> Result<Vec<Extra>> {
    read_extras(&project_dir.join("sessions.json"))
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

pub(super) fn accounts_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("session_accounts.json"))
}

pub(super) fn read_accounts(path: &Path) -> std::collections::BTreeMap<String, String> {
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

/// Account name to show next to a session, only with several accounts. Takes the project's
/// folder: the display refresh has it loaded and must not read every PROJECT.md to find it.
pub fn account_label(project_dir: &Path, name: &str, accs: &[crate::accounts::Account]) -> Option<String> {
    if accs.len() <= 1 {
        return None;
    }
    let recorded = read_accounts(&project_dir.join("session_accounts.json")).remove(name);
    account_of(recorded.as_deref(), accs).map(|a| a.name)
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

/// Earlier ids of the main session: `main-session-ids`, one per line (next to `main-session`).
pub(super) fn history_file(idf: &Path) -> PathBuf {
    idf.with_file_name("main-session-ids")
}

pub(super) fn read_history(p: &Path) -> Vec<String> {
    fs::read_to_string(p).map(|t| t.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

/// The running claude moved to conversation `new` (SessionStart hook: /clear, resume, compact).
/// Stores it as the session's id and keeps the old one in the history. Returns the old id when
/// something changed.
pub(super) fn track_in(idf: &Path, extras_path: &Path, name: &str, new: &str) -> Result<Option<String>> {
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
pub(super) fn tracked_name(idf: &Path, extras_path: &Path, name: &str, started: Option<&str>) -> String {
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
        Ok((name, Some(old))) => {
            slog(&format!("{project}/{name}: conversation {} -> {id} ({source})", if old.is_empty() { "-" } else { &old }))
        }
        Ok((_, None)) => {}
        Err(e) => slog(&format!("{project}/{name}: track {id} ({source}) failed: {e:#}")),
    }
}

/// The `--settings` JSON that makes claude call `tf session track` at every SessionStart.
pub(super) fn track_settings(tf: &str) -> String {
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

pub(super) fn terminals_file(project: &str) -> Result<PathBuf> {
    Ok(tf_core::find_project(Some(project))?.dir.join("terminals.json"))
}

pub(super) fn read_terminals(path: &Path) -> Result<Vec<Terminal>> {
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

pub(super) fn write_terminals(path: &Path, list: &[Terminal]) -> Result<()> {
    let v: Vec<Value> = list.iter().map(|e| json!({"name": e.name, "dir": e.dir.to_string_lossy()})).collect();
    store::write_atomic(path, &(serde_json::to_string_pretty(&v)? + "\n"))
}

pub(super) fn check_term_name(name: &str) -> Result<String> {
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

pub(super) fn term_taken(list: &[Terminal], name: &str) -> bool {
    list.iter().any(|e| e.name.to_lowercase() == name.to_lowercase())
}

/// Adds a terminal. No name = `term N`; no folder = `default_dir` (the project path).
pub(super) fn create_term_in(path: &Path, name: Option<&str>, dir: Option<&str>, default_dir: &Path) -> Result<String> {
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

pub(super) fn rename_term_in(path: &Path, from: &str, to: &str) -> Result<()> {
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
pub(super) fn forget_terminal(path: &Path, name: &str) -> Result<()> {
    let mut list = read_terminals(path)?;
    let n = list.len();
    list.retain(|e| e.name != name);
    if list.len() != n {
        write_terminals(path, &list)?;
    }
    Ok(())
}

/// Gives saved terminals a new folder where `to` names one.
pub fn move_terminals(path: &Path, to: &dyn Fn(&Path) -> Option<PathBuf>) -> Result<()> {
    let mut list = read_terminals(path)?;
    let mut changed = false;
    for t in &mut list {
        if let Some(d) = to(&t.dir) {
            t.dir = d;
            changed = true;
        }
    }
    if changed {
        write_terminals(path, &list)?;
    }
    Ok(())
}

/// The terminals of a project, in creation order (running or not).
pub fn terminals_in(project_dir: &Path) -> Result<Vec<Terminal>> {
    read_terminals(&project_dir.join("terminals.json"))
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

pub(super) fn live_all() -> Vec<(bool, LiveSession)> {
    let Ok((b'L', p)) = request(b'L', b"") else { return vec![] };
    let Ok(v) = serde_json::from_slice::<Vec<Value>>(&p) else { return vec![] };
    v.iter()
        .filter_map(|s| {
            Some((
                s["terminal"].as_bool().unwrap_or(false),
                LiveSession {
                    project: s["project"].as_str()?.to_string(),
                    name: s["name"].as_str().unwrap_or(MAIN).to_string(),
                    pid: s["pid"].as_u64().unwrap_or(0) as u32,
                    clients: s["clients"].as_u64().unwrap_or(0) as usize,
                    last_output: s["last_output"].as_u64().unwrap_or(0),
                },
            ))
        })
        .collect()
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
        Account { name: n.into(), config_dir: format!("/d/{n}"), ..Default::default() }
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
