//! `tf backup`: encrypted backups of the taskflow home, to the hub (token in keychain) or to a
//! local directory. Secrets (hub token, age identity) are only ever in the keychain and on stdin
//! of child processes; nothing here prints them except `key export`.

use crate::adapters::age::{Age, RealAge};
use crate::adapters::exec::PrivateDir;
use crate::adapters::hub::{Hub, RealHub};
use crate::adapters::secrets::{RealSecrets, Secrets};
use crate::adapters::sha256::sha256_file;
use crate::adapters::tar::{RealTar, Tar};
use anyhow::{bail, Context, Result};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tf_core::backup as rules;

pub const KEY_SERVICE: &str = "taskflow-backup-age";
const KEY_PREFIX: &str = "AGE-SECRET-KEY-";

#[derive(clap::Args)]
pub struct BackupArgs {
    #[command(subcommand)]
    pub cmd: Option<BackupCmd>,
}

#[derive(clap::Subcommand)]
pub enum BackupCmd {
    /// List backups (hub when logged in, else the local directory)
    Ls,
    /// Restore a backup: shows what changes, replaces files only after confirmation
    Restore {
        name: String,
        /// Only show what would change
        #[arg(long)]
        dry_run: bool,
        /// Do not ask (needed when there is no terminal)
        #[arg(long)]
        yes: bool,
    },
    /// The backup encryption key
    Key {
        #[command(subcommand)]
        action: KeyCmd,
    },
}

#[derive(clap::Subcommand)]
pub enum KeyCmd {
    /// Print the key to stdout (save it in your password manager)
    Export,
    /// Read a key from stdin and store it in the keychain
    Import {
        /// Replace a different existing key
        #[arg(long)]
        force: bool,
    },
}

/// Everything a backup needs from the outside; tests build it with fakes and a temp home.
pub struct Ctx<'a> {
    pub home: PathBuf,
    pub backup_dir: PathBuf,
    pub machine: String,
    /// (hub url, token) when logged in
    pub hub: Option<(String, String)>,
    pub now: i64,
    pub secrets: &'a dyn Secrets,
    pub age: &'a dyn Age,
    pub tar: &'a dyn Tar,
    pub hubc: &'a dyn Hub,
}

/// How restore keeps the dispatcher out of the way: a lock file the tick honours.
pub trait DaemonCtl {
    /// Task ids whose lead run is live right now.
    fn live_leads(&self) -> Vec<String>;
    fn pause(&self) -> Result<()>;
    fn resume(&self);
}

pub struct RealDaemon;

impl DaemonCtl for RealDaemon {
    fn live_leads(&self) -> Vec<String> {
        let mut v = vec![];
        // archived too: a lead started before the archive may still be writing
        for p in tf_core::list_all_projects().unwrap_or_default() {
            let Ok(t) = tf_core::Tracker::load(p.clone()) else { continue };
            for c in t.tasks() {
                if crate::run::running_lead(&t, &c.id()).is_some() {
                    v.push(format!("{}/{}", p.name, c.id()));
                }
            }
        }
        v
    }
    fn pause(&self) -> Result<()> {
        crate::backup_auto::write_lock(&tf_core::store::home(), std::process::id(), chrono::Utc::now().timestamp())
    }
    fn resume(&self) {
        crate::backup_auto::remove_lock(&tf_core::store::home());
    }
}

// ---- entry point ----

/// (hub url, token) when logged in, None without a hub. A hub address with no readable token is an
/// error, not a silent fallback to local backups.
pub fn hub_login(secrets: &dyn Secrets) -> Result<Option<(String, String)>> {
    let Some(url) = crate::stats::config_get("hub_url") else { return Ok(None) };
    match secrets.get(crate::hub::SERVICE) {
        Ok(Some(t)) => Ok(Some((url, t))),
        Ok(None) => {
            bail!("hub_url is set but the hub token is not in the keychain: run tf hub login {url} (or tf hub logout for local backups)")
        }
        Err(e) => bail!("cannot read the hub token from the keychain: {e}"),
    }
}

pub fn run(args: &BackupArgs) -> Result<()> {
    let mut out = std::io::stdout();
    let (secrets, age, tar, hubc) = (RealSecrets, RealAge, RealTar, RealHub);
    let build = |machine: String, with_hub: bool| -> Result<Ctx<'_>> {
        Ok(Ctx {
            home: tf_core::store::home(),
            backup_dir: backup_dir(),
            machine,
            hub: if with_hub { hub_login(&secrets)? } else { None },
            now: chrono::Utc::now().timestamp(),
            secrets: &secrets,
            age: &age,
            tar: &tar,
            hubc: &hubc,
        })
    };
    match &args.cmd {
        None => {
            let machine =
                if crate::stats::config_get("hub_url").is_some() { crate::stats::machine() } else { crate::hub::ensure_machine() };
            backup(&build(machine, true)?, &mut out)?;
        }
        Some(BackupCmd::Ls) => ls(&build(crate::stats::machine(), true)?, &mut out)?,
        Some(BackupCmd::Restore { name, dry_run, yes }) => {
            let tty = std::io::stdin().is_terminal();
            let mut ask = || {
                eprint!("Replace the current files with this backup? [y/N] ");
                let _ = std::io::stderr().flush();
                let mut l = String::new();
                std::io::stdin().lock().read_line(&mut l).is_ok() && matches!(l.trim(), "y" | "Y" | "yes")
            };
            restore(&build(crate::stats::machine(), true)?, name, *dry_run, *yes, tty, &mut ask, &RealDaemon, &mut out)?
        }
        Some(BackupCmd::Key { action }) => match action {
            KeyCmd::Export => key_export(&build(crate::stats::machine(), false)?, &mut out)?,
            KeyCmd::Import { force } => {
                let mut s = String::new();
                std::io::stdin().lock().read_to_string(&mut s)?;
                key_import(&build(crate::stats::machine(), false)?, &s, *force, &mut out)?
            }
        },
    }
    Ok(())
}

pub fn backup_dir() -> PathBuf {
    match crate::stats::config_get("backup_dir") {
        Some(d) => tf_core::store::expand_tilde(&d),
        None => tf_core::store::expand_tilde(tf_core::settings::DEFAULT_BACKUP_DIR),
    }
}

// ---- state file (public data only) ----

#[derive(Default)]
struct State {
    last_name: String,
    fingerprint: String,
    time: i64,
    recipient: String,
}

fn state_path(home: &Path) -> PathBuf {
    home.join("backup.json")
}

fn load_state(home: &Path) -> State {
    let v: serde_json::Value =
        std::fs::read_to_string(state_path(home)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    State {
        last_name: s("last_name"),
        fingerprint: s("fingerprint"),
        time: v.get("time").and_then(|x| x.as_i64()).unwrap_or(0),
        recipient: s("recipient"),
    }
}

fn save_state(home: &Path, st: &State) -> Result<()> {
    let v = serde_json::json!({"last_name": st.last_name, "fingerprint": st.fingerprint, "time": st.time, "recipient": st.recipient});
    tf_core::store::write_atomic(&state_path(home), &serde_json::to_string_pretty(&v)?)
}

// ---- key ----

fn identity(ctx: &Ctx) -> Result<Option<String>> {
    Ok(ctx.secrets.get(KEY_SERVICE)?.filter(|s| s.starts_with(KEY_PREFIX)))
}

/// The recipient to encrypt to; makes and stores a key on first use.
fn recipient(ctx: &Ctx, st: &mut State, out: &mut dyn Write) -> Result<String> {
    recipient_with(ctx.secrets, ctx.age, st, out)
}

fn recipient_with(secrets: &dyn Secrets, age: &dyn Age, st: &mut State, out: &mut dyn Write) -> Result<String> {
    match secrets.get(KEY_SERVICE)?.filter(|s| s.starts_with(KEY_PREFIX)) {
        Some(id) => {
            if st.recipient.is_empty() {
                st.recipient = age.recipient_of(&id)?;
            }
        }
        None => {
            let (id, rec) = age.keygen()?;
            secrets.set(KEY_SERVICE, &id)?;
            st.recipient = rec;
            writeln!(
                out,
                "New backup key made. Without it backups cannot be restored: run tf backup key export and save the output in your password manager."
            )?;
        }
    }
    Ok(st.recipient.clone())
}

/// The age recipient of this machine's backup key (made on first use), for other encrypted uploads.
pub fn machine_recipient(secrets: &dyn Secrets, age: &dyn Age, out: &mut dyn Write) -> Result<String> {
    recipient_with(secrets, age, &mut State::default(), out)
}

pub fn key_export(ctx: &Ctx, out: &mut dyn Write) -> Result<()> {
    match identity(ctx)? {
        Some(id) => writeln!(out, "{id}")?,
        None => bail!("no backup key yet (it is made on the first tf backup)"),
    }
    Ok(())
}

pub fn key_import(ctx: &Ctx, input: &str, force: bool, out: &mut dyn Write) -> Result<()> {
    let id = input.trim();
    if !id.starts_with(KEY_PREFIX) || id.contains(char::is_whitespace) {
        bail!("that is not an age key (it starts with {KEY_PREFIX})");
    }
    let rec = ctx.age.recipient_of(id).map_err(|_| anyhow::anyhow!("that is not a valid age key"))?;
    if let Some(old) = identity(ctx)? {
        if old != id && !force {
            bail!("a different backup key is already stored; use --force to replace it (the old key is lost unless you saved it)");
        }
    }
    ctx.secrets.set(KEY_SERVICE, id)?;
    let mut st = load_state(&ctx.home);
    st.recipient = rec;
    save_state(&ctx.home, &st)?;
    writeln!(out, "backup key stored")?;
    Ok(())
}

// ---- backup ----

fn private_dir(p: &Path) -> Result<()> {
    if !p.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    }
    Ok(())
}

fn read_entries(home: &Path, files: &[PathBuf]) -> Vec<(PathBuf, Vec<u8>)> {
    files.iter().map(|f| (f.clone(), std::fs::read(home.join(f)).unwrap_or_default())).collect()
}

/// Make one backup. `safety` = the pre-restore copy: always local, ignores and leaves the state.
/// Returns the backup name, or None when nothing changed.
pub fn backup_with(ctx: &Ctx, machine: &str, safety: bool, out: &mut dyn Write) -> Result<Option<String>> {
    let files = rules::list_files(&ctx.home);
    if files.is_empty() {
        writeln!(out, "nothing to back up")?;
        return Ok(None);
    }
    let mut st = load_state(&ctx.home);
    let fp = rules::fingerprint(&read_entries(&ctx.home, &files));
    if !safety && st.fingerprint == fp {
        writeln!(out, "no change since {}", st.last_name)?;
        return Ok(None);
    }
    let rec = recipient(ctx, &mut st, out)?;
    let name = rules::backup_name(machine, ctx.now);
    let tmp = PrivateDir::new("backup")?;
    let tgz = tmp.path().join("backup.tar.gz");
    let enc = tmp.path().join(&name);
    let rels: Vec<String> = files.iter().map(|f| f.to_string_lossy().into_owned()).collect();
    ctx.tar.create(&ctx.home, &rels, &tgz)?;
    ctx.age.encrypt(&rec, &tgz, &enc)?;
    match (&ctx.hub, safety) {
        (Some((url, token)), false) => {
            let sum = sha256_file(&enc)?;
            ctx.hubc.upload(url, token, &name, &enc, &sum)?;
            writeln!(out, "backup {name} uploaded to {url}")?;
        }
        _ => {
            private_dir(&ctx.backup_dir)?;
            let dest = ctx.backup_dir.join(&name);
            std::fs::copy(&enc, &dest)?;
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600))?;
            retention(&ctx.backup_dir, machine, ctx.now);
            writeln!(out, "backup {name} written to {}", ctx.backup_dir.display())?;
        }
    }
    if !safety {
        st.last_name = name.clone();
        st.fingerprint = fp;
        st.time = ctx.now;
        save_state(&ctx.home, &st)?;
    }
    Ok(Some(name))
}

/// Exclusive "a backup or restore is running" lock: a pid file made with create_new. A lock whose
/// pid is dead is stale and taken over. Removed on Drop.
pub struct RunLock(PathBuf);

impl RunLock {
    pub fn take(home: &Path, alive: &dyn Fn(u32) -> bool) -> Result<Self> {
        let p = home.join("backup-run.lock");
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", std::process::id());
                    return Ok(Self(p));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let pid: u32 = std::fs::read_to_string(&p).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                    if pid != 0 && alive(pid) {
                        bail!("another backup or restore is running (pid {pid})");
                    }
                    let _ = std::fs::remove_file(&p);
                }
                Err(e) => return Err(e.into()),
            }
        }
        bail!("could not take the backup lock {}", p.display())
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn sweep_and_lock(ctx: &Ctx) -> Result<RunLock> {
    let alive = |p: u32| crate::run::pid_alive(p);
    crate::adapters::exec::sweep_stale_tmp(&std::env::temp_dir(), &alive);
    RunLock::take(&ctx.home, &alive)
}

pub fn backup(ctx: &Ctx, out: &mut dyn Write) -> Result<Option<String>> {
    let _lock = sweep_and_lock(ctx)?;
    backup_with(ctx, &ctx.machine, false, out)
}

fn local_items(dir: &Path) -> Vec<(String, u64, i64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<(String, u64, i64)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (_, t) = rules::parse_name(&name)?;
            Some((name, e.metadata().ok()?.len(), t))
        })
        .collect();
    v.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    v
}

fn retention(dir: &Path, machine: &str, now: i64) {
    let items: Vec<(String, i64)> = local_items(dir)
        .into_iter()
        .filter(|(n, _, _)| rules::parse_name(n).is_some_and(|(m, _)| m == machine))
        .map(|(n, _, t)| (n, t))
        .collect();
    for n in rules::to_delete(&items, now) {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

// ---- ls ----

fn when(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default()
}

pub fn ls(ctx: &Ctx, out: &mut dyn Write) -> Result<()> {
    let rows: Vec<(String, u64, i64)> = match &ctx.hub {
        Some((url, token)) => {
            let mut v: Vec<_> = ctx.hubc.list(url, token)?.into_iter().map(|m| (m.name, m.size, m.created_at)).collect();
            // local copies too (the pre-restore safety backups stay local)
            v.extend(local_items(&ctx.backup_dir).into_iter().filter(|(n, _, _)| !v.iter().any(|(h, _, _)| h == n)).collect::<Vec<_>>());
            v
        }
        None => local_items(&ctx.backup_dir),
    };
    if rows.is_empty() {
        writeln!(out, "no backups")?;
    }
    for (n, size, t) in rows {
        writeln!(out, "{n}  {size} bytes  {}", when(t))?;
    }
    Ok(())
}

// ---- restore ----

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<PathBuf>,
    pub changed: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
}

/// What restoring `extracted` over `home` would do, within the included set only.
pub fn diff(home: &Path, extracted: &Path) -> Diff {
    let new = rules::list_files(extracted);
    let old = rules::list_files(home);
    let mut d = Diff::default();
    for f in &new {
        if !old.contains(f) {
            d.added.push(f.clone());
        } else if std::fs::read(home.join(f)).ok() != std::fs::read(extracted.join(f)).ok() {
            d.changed.push(f.clone());
        }
    }
    d.removed = old.into_iter().filter(|f| !new.contains(f)).collect();
    d
}

fn apply(home: &Path, extracted: &Path, d: &Diff) -> Result<()> {
    for f in &d.removed {
        let _ = std::fs::remove_file(home.join(f));
    }
    for f in d.added.iter().chain(&d.changed) {
        let to = home.join(f);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p)?;
        }
        if f == Path::new("config.yml") {
            tf_core::store::write_private(&to, &std::fs::read(extracted.join(f))?)?;
            continue;
        }
        let tmp = to.with_extension(format!("restore{}", std::process::id()));
        let step = std::fs::copy(extracted.join(f), &tmp).and_then(|_| std::fs::rename(&tmp, &to));
        if let Err(e) = step {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn restore(
    ctx: &Ctx,
    name: &str,
    dry_run: bool,
    yes: bool,
    tty: bool,
    ask: &mut dyn FnMut() -> bool,
    daemon: &dyn DaemonCtl,
    out: &mut dyn Write,
) -> Result<()> {
    let name_ok =
        name.len() <= 128 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) && !name.contains("..");
    if !name_ok || rules::parse_name(name).is_none() {
        bail!("not a backup name: {name}");
    }
    let _lock = sweep_and_lock(ctx)?;
    let id = identity(ctx)?.context("no backup key on this machine: run tf backup key import (paste the key you saved)")?;
    let tmp = PrivateDir::new("restore")?;
    // a local copy wins (the pre-restore safety backups are always local, even with a hub)
    let local = ctx.backup_dir.join(name);
    let enc = match &ctx.hub {
        _ if local.is_file() => local,
        Some((url, token)) => {
            let p = tmp.path().join(name);
            ctx.hubc.download(url, token, name, &p)?;
            p
        }
        None => bail!("no such backup in {}: {name}", ctx.backup_dir.display()),
    };
    let tgz = tmp.path().join("backup.tar.gz");
    ctx.age.decrypt(&id, &enc, &tgz)?;
    let ex = tmp.path().join("files");
    std::fs::create_dir(&ex)?;
    ctx.tar.extract(&tgz, &ex)?;
    tf_core::store::tighten_private(&ex.join("config.yml"))?;
    let d = diff(&ctx.home, &ex);
    for (label, list) in [("added", &d.added), ("changed", &d.changed), ("removed", &d.removed)] {
        for f in list {
            writeln!(out, "{label}: {}", f.display())?;
        }
    }
    if d == Diff::default() {
        writeln!(out, "no differences: the current files already match this backup")?;
        if !dry_run {
            tf_core::store::tighten_private(&ctx.home.join("config.yml"))?;
        }
        return Ok(());
    }
    if dry_run {
        writeln!(out, "dry run: nothing changed")?;
        return Ok(());
    }
    let live = daemon.live_leads();
    if !live.is_empty() {
        writeln!(out, "lead runs live now (they keep running; files they write during the swap may be overwritten): {}", live.join(", "))?;
    }
    if !yes {
        if !tty {
            bail!("refusing to replace files without a terminal: pass --yes");
        }
        if !ask() {
            writeln!(out, "cancelled")?;
            return Ok(());
        }
    }
    daemon.pause().context("could not pause the dispatcher before restoring")?;
    // resumes on every way out of the swap, a panic included
    struct Resume<'a>(&'a dyn DaemonCtl);
    impl Drop for Resume<'_> {
        fn drop(&mut self) {
            self.0.resume();
        }
    }
    let guard = Resume(daemon);
    let result = (|| -> Result<()> {
        let safety = format!("{}-pre-restore", ctx.machine);
        backup_with(ctx, &safety, true, out).context("could not make the safety backup; nothing was replaced")?;
        apply(&ctx.home, &ex, &d)?;
        // also when config.yml was the same in the backup and so was not rewritten
        tf_core::store::tighten_private(&ctx.home.join("config.yml"))?;
        Ok(())
    })();
    drop(guard);
    result?;
    writeln!(out, "restored {name}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::exec::on_path;
    use crate::adapters::fakes::{FakeAge, FakeHub, FakeSecrets, FakeTar};
    use crate::adapters::tar::RealTar;
    use std::cell::RefCell;

    const NOW: i64 = 1_800_000_000;

    struct Rig {
        _d: PrivateDir,
        home: PathBuf,
        dir: PathBuf,
        secrets: FakeSecrets,
        age: FakeAge,
        hub: FakeHub,
    }

    fn rig() -> Rig {
        let d = PrivateDir::new("bk").unwrap();
        let home = d.path().join("home");
        let dir = d.path().join("backups");
        std::fs::create_dir_all(home.join("projects/p/tasks")).unwrap();
        std::fs::write(home.join("config.yml"), "machine: box\n").unwrap();
        std::fs::write(home.join("projects/p/PROJECT.md"), "proj").unwrap();
        std::fs::write(home.join("projects/p/tasks/T-1.md"), "one").unwrap();
        std::fs::create_dir_all(home.join("projects/p/runs")).unwrap();
        std::fs::write(home.join("projects/p/runs/log"), "x").unwrap();
        Rig { _d: d, home, dir, secrets: FakeSecrets::default(), age: FakeAge::default(), hub: FakeHub::default() }
    }

    fn ctx<'a>(r: &'a Rig, tar: &'a dyn Tar, now: i64, hub: Option<(&str, &str)>) -> Ctx<'a> {
        Ctx {
            home: r.home.clone(),
            backup_dir: r.dir.clone(),
            machine: "box".into(),
            hub: hub.map(|(a, b)| (a.to_string(), b.to_string())),
            now,
            secrets: &r.secrets,
            age: &r.age,
            tar,
            hubc: &r.hub,
        }
    }

    fn ft() -> &'static FakeTar {
        Box::leak(Box::new(FakeTar::default()))
    }

    fn text(o: Vec<u8>) -> String {
        String::from_utf8(o).unwrap()
    }

    #[derive(Default)]
    struct FakeDaemon {
        live: Vec<String>,
        calls: RefCell<Vec<&'static str>>,
    }
    impl DaemonCtl for FakeDaemon {
        fn live_leads(&self) -> Vec<String> {
            self.live.clone()
        }
        fn pause(&self) -> Result<()> {
            self.calls.borrow_mut().push("pause");
            Ok(())
        }
        fn resume(&self) {
            self.calls.borrow_mut().push("resume");
        }
    }

    #[test]
    fn local_backup_then_no_change() {
        let r = rig();
        let c = ctx(&r, ft(), NOW, None);
        let mut out = vec![];
        let name = backup_with(&c, "box", false, &mut out).unwrap().unwrap();
        let o = text(out);
        assert!(o.contains("New backup key made") && !o.contains(KEY_PREFIX));
        assert!(r.dir.join(&name).is_file());
        assert_eq!(std::fs::metadata(&r.dir).unwrap().permissions().mode() & 0o777, 0o700);
        // key in the keychain, never in the state file
        assert!(r.secrets.get(KEY_SERVICE).unwrap().unwrap().starts_with(KEY_PREFIX));
        let st = std::fs::read_to_string(state_path(&r.home)).unwrap();
        assert!(!st.contains(KEY_PREFIX) && st.contains("age1fake"));
        // runs/ is not part of the archive
        assert!(!std::fs::read_to_string(r.dir.join(&name)).unwrap().contains("runs"));
        let mut out = vec![];
        assert!(backup_with(&c, "box", false, &mut out).unwrap().is_none());
        assert_eq!(text(out), format!("no change since {name}\n"));
        // a change makes a new one, without the key message
        std::fs::write(r.home.join("projects/p/tasks/T-1.md"), "two").unwrap();
        let c2 = ctx(&r, ft(), NOW + 60, None);
        let mut out = vec![];
        assert!(backup_with(&c2, "box", false, &mut out).unwrap().is_some());
        assert!(!text(out).contains("New backup key"));
    }

    #[test]
    fn hub_upload_when_token() {
        let r = rig();
        let c = ctx(&r, ft(), NOW, Some(("https://h", "tok-SECRET")));
        let mut out = vec![];
        let name = backup_with(&c, "box", false, &mut out).unwrap().unwrap();
        assert!(!text(out).contains("tok-SECRET"));
        assert_eq!(r.hub.stored.borrow().len(), 1);
        assert_eq!(r.hub.stored.borrow()[0].0.name, name);
        assert!(!r.dir.exists());
        let mut out = vec![];
        ls(&c, &mut out).unwrap();
        assert!(text(out).contains(&name));
    }

    #[test]
    fn local_retention_applied() {
        let r = rig();
        std::fs::create_dir_all(&r.dir).unwrap();
        let mut names = vec![];
        for i in 1..=12 {
            let n = rules::backup_name("box", NOW - i * 86400 * 3);
            std::fs::write(r.dir.join(&n), "x").unwrap();
            names.push((n, NOW - i * 86400 * 3));
        }
        let c = ctx(&r, ft(), NOW, None);
        let new = backup_with(&c, "box", false, &mut vec![]).unwrap().unwrap();
        names.push((new, NOW));
        let gone = rules::to_delete(&names, NOW);
        assert!(!gone.is_empty());
        for (n, _) in &names {
            assert_eq!(r.dir.join(n).exists(), !gone.contains(n), "{n}");
        }
    }

    fn setup_restore(r: &Rig) -> (String, Vec<u8>) {
        let c = ctx(r, &RealTar, NOW, None);
        let name = backup_with(&c, "box", false, &mut vec![]).unwrap().unwrap();
        // change the home after the backup
        std::fs::write(r.home.join("projects/p/tasks/T-1.md"), "CHANGED").unwrap();
        std::fs::remove_file(r.home.join("projects/p/PROJECT.md")).unwrap();
        std::fs::write(r.home.join("projects/p/tasks/T-2.md"), "new").unwrap();
        (name, vec![])
    }

    #[test]
    fn restore_keeps_project_archived() {
        let r = rig();
        let dir = r.home.join("projects/p");
        let pm = "---\nname: p\narchived: 2026-01-02\n---\n";
        std::fs::write(dir.join("PROJECT.md"), pm).unwrap();
        std::fs::write(dir.join("sessions.json"), "[]").unwrap();
        let c = ctx(&r, &RealTar, NOW, None);
        let name = backup_with(&c, "box", false, &mut vec![]).unwrap().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let c = ctx(&r, &RealTar, NOW + 10, None);
        restore(&c, &name, false, true, false, &mut || true, &FakeDaemon::default(), &mut vec![]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("PROJECT.md")).unwrap(), pm);
        assert_eq!(std::fs::read_to_string(dir.join("sessions.json")).unwrap(), "[]");
        assert_eq!(std::fs::read_to_string(dir.join("tasks/T-1.md")).unwrap(), "one");
    }

    #[test]
    fn restore_dry_run_changes_nothing() {
        let r = rig();
        let (name, _) = setup_restore(&r);
        let c = ctx(&r, &RealTar, NOW + 10, None);
        let mut out = vec![];
        restore(&c, &name, true, false, false, &mut || panic!("asked"), &FakeDaemon::default(), &mut out).unwrap();
        let o = text(out);
        assert!(o.contains("added: projects/p/PROJECT.md"), "{o}");
        assert!(o.contains("changed: projects/p/tasks/T-1.md"));
        assert!(o.contains("removed: projects/p/tasks/T-2.md"));
        assert!(!o.contains("runs") && !o.contains(KEY_PREFIX));
        assert_eq!(std::fs::read_to_string(r.home.join("projects/p/tasks/T-1.md")).unwrap(), "CHANGED");
        assert!(r.home.join("projects/p/tasks/T-2.md").exists());
    }

    #[test]
    fn restore_replaces_after_yes_and_pauses_daemon() {
        let r = rig();
        let (name, _) = setup_restore(&r);
        let c = ctx(&r, &RealTar, NOW + 10, None);
        // non-tty without --yes is refused
        let e = restore(&c, &name, false, false, false, &mut || true, &FakeDaemon::default(), &mut vec![]).unwrap_err();
        assert!(e.to_string().contains("--yes"));
        // declined on a tty
        restore(&c, &name, false, false, true, &mut || false, &FakeDaemon::default(), &mut vec![]).unwrap();
        assert_eq!(std::fs::read_to_string(r.home.join("projects/p/tasks/T-1.md")).unwrap(), "CHANGED");
        let dm = FakeDaemon { live: vec!["p/T-9".into()], ..Default::default() };
        let mut out = vec![];
        restore(&c, &name, false, true, false, &mut || false, &dm, &mut out).unwrap();
        assert!(text(out).contains("lead runs live now"));
        assert_eq!(*dm.calls.borrow(), vec!["pause", "resume"]);
        assert_eq!(std::fs::read_to_string(r.home.join("projects/p/tasks/T-1.md")).unwrap(), "one");
        assert!(r.home.join("projects/p/PROJECT.md").exists());
        assert!(!r.home.join("projects/p/tasks/T-2.md").exists());
        assert!(r.home.join("projects/p/runs/log").exists(), "excluded files are left alone");
        let safety: Vec<_> = local_items(&r.dir).into_iter().filter(|(n, _, _)| n.starts_with("box-pre-restore-")).collect();
        assert_eq!(safety.len(), 1);
        // with a hub, the local safety backup is still listed and restorable (no download)
        let ch = ctx(&r, &RealTar, NOW + 20, Some(("https://h", "tok")));
        let mut out = vec![];
        ls(&ch, &mut out).unwrap();
        assert!(text(out).contains(&safety[0].0));
        restore(&ch, &safety[0].0, true, false, false, &mut || false, &FakeDaemon::default(), &mut vec![]).unwrap();
    }

    #[test]
    fn restore_leaves_config_private() {
        let r = rig();
        let cfg = r.home.join("config.yml");
        let mode = || std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        let c = ctx(&r, &RealTar, NOW, None);
        let name = backup_with(&c, "box", false, &mut vec![]).unwrap().unwrap();
        // config.yml missing, different, and unchanged while another file differs
        for (i, now) in [None, Some("machine: other\n"), Some("machine: box\n")].into_iter().enumerate() {
            let _ = std::fs::remove_file(&cfg);
            if let Some(t) = now {
                std::fs::write(&cfg, t).unwrap();
                std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            std::fs::write(r.home.join("projects/p/tasks/T-1.md"), "CHANGED").unwrap();
            let c = ctx(&r, &RealTar, NOW + 10 * (i as i64 + 1), None);
            restore(&c, &name, false, true, false, &mut || true, &FakeDaemon::default(), &mut vec![]).unwrap();
            assert_eq!(mode(), 0o600, "case {i}");
            assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "machine: box\n");
        }
    }

    #[test]
    fn restore_rejects_bad_names_and_missing_key() {
        let r = rig();
        let c = ctx(&r, &RealTar, NOW, None);
        assert!(restore(&c, "../x", true, false, false, &mut || true, &FakeDaemon::default(), &mut vec![]).is_err());
        let spaced = format!("bo x-{}", &rules::backup_name("box", NOW)["box-".len()..]);
        assert!(restore(&c, &spaced, true, false, false, &mut || true, &FakeDaemon::default(), &mut vec![]).is_err());
        let ok = rules::backup_name("box", NOW);
        let e = restore(&c, &ok, true, false, false, &mut || true, &FakeDaemon::default(), &mut vec![]).unwrap_err();
        assert!(e.to_string().contains("key import"));
    }

    #[test]
    fn key_export_import() {
        let r = rig();
        let c = ctx(&r, ft(), NOW, None);
        assert!(key_export(&c, &mut vec![]).is_err());
        let mut out = vec![];
        assert!(key_import(&c, "hello", false, &mut out).is_err());
        key_import(&c, "AGE-SECRET-KEY-ONE\n", false, &mut out).unwrap();
        assert!(!text(out.clone()).contains("ONE"));
        let e = key_import(&c, "AGE-SECRET-KEY-TWO", false, &mut vec![]).unwrap_err().to_string();
        assert!(!e.contains("TWO") && e.contains("--force"));
        key_import(&c, "AGE-SECRET-KEY-ONE", false, &mut vec![]).unwrap();
        key_import(&c, "AGE-SECRET-KEY-TWO", true, &mut vec![]).unwrap();
        let mut out = vec![];
        key_export(&c, &mut out).unwrap();
        assert_eq!(text(out), "AGE-SECRET-KEY-TWO\n");
        assert!(!std::fs::read_to_string(state_path(&r.home)).unwrap().contains("TWO"));
    }

    #[test]
    fn real_age_round_trip() {
        if !on_path("age") || !on_path("age-keygen") {
            eprintln!("age not installed: skipped");
            return;
        }
        let d = PrivateDir::new("agert").unwrap();
        let (id, rec) = RealAge.keygen().unwrap();
        assert_eq!(RealAge.recipient_of(&id).unwrap(), rec);
        let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
        std::fs::write(&a, "secret data").unwrap();
        RealAge.encrypt(&rec, &a, &b).unwrap();
        assert_ne!(std::fs::read(&b).unwrap(), b"secret data");
        RealAge.decrypt(&id, &b, &c).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), b"secret data");
        let (other, _) = RealAge.keygen().unwrap();
        assert!(RealAge.decrypt(&other, &b, &d.path().join("d")).is_err());
    }

    #[test]
    fn run_lock_excludes_and_takes_over_stale() {
        let d = PrivateDir::new("rl").unwrap();
        let l = RunLock::take(d.path(), &|_| true).unwrap();
        assert!(RunLock::take(d.path(), &|_| true).is_err(), "live holder");
        drop(l);
        std::fs::write(d.path().join("backup-run.lock"), "999999\n").unwrap();
        assert!(RunLock::take(d.path(), &|_| false).is_ok(), "dead holder");
        assert!(!d.path().join("backup-run.lock").exists());
    }

    #[test]
    fn sweep_removes_only_dead_pid_dirs() {
        let d = PrivateDir::new("sw").unwrap();
        for n in ["tf-backup-111-0-5", "tf-restore-222-0-5", "tf-other-111-0-5", "keep"] {
            std::fs::create_dir(d.path().join(n)).unwrap();
        }
        let n = crate::adapters::exec::sweep_stale_tmp(d.path(), &|p| p == 222);
        assert_eq!(n, 1);
        assert!(!d.path().join("tf-backup-111-0-5").exists());
        assert!(d.path().join("tf-restore-222-0-5").exists());
        assert!(d.path().join("tf-other-111-0-5").exists());
    }

    #[test]
    fn apply_cleans_temp_on_failure() {
        let d = PrivateDir::new("ap").unwrap();
        let (home, ex) = (d.path().join("h"), d.path().join("x"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ex).unwrap();
        // the file is in the diff but missing in the extract: copy fails
        let df = Diff { added: vec![PathBuf::from("a.md")], ..Diff::default() };
        assert!(apply(&home, &ex, &df).is_err());
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    }
}
