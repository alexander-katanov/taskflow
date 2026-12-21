//! The dispatcher's side of backups: the restore lock (pauses the tick during a restore) and the
//! once-a-day automatic backup. Logs never carry secrets: only names and error texts from adapters.

use crate::adapters::age::RealAge;
use crate::adapters::hub::RealHub;
use crate::adapters::secrets::{RealSecrets, Secrets};
use crate::adapters::tar::RealTar;
use crate::backup::{backup, Ctx, KEY_SERVICE};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

const LOCK_TTL: i64 = 3600;

pub fn lock_path(home: &Path) -> PathBuf {
    home.join("backup-restore.lock")
}

pub fn write_lock(home: &Path, pid: u32, now: i64) -> anyhow::Result<()> {
    tf_core::store::write_atomic(&lock_path(home), &format!("{pid} {now}\n"))
}

pub fn remove_lock(home: &Path) {
    let _ = std::fs::remove_file(lock_path(home));
}

#[derive(Debug, PartialEq, Eq)]
pub enum Lock {
    None,
    Active,
    /// A leftover: its process is gone and it is older than an hour.
    Stale,
}

/// State of the restore lock. Active while its pid is alive; a lock with no readable pid counts
/// for an hour. A dead pid (restore killed) frees the dispatcher at once.
pub fn lock_state(home: &Path, now: i64, alive: &dyn Fn(u32) -> bool) -> Lock {
    let Ok(t) = std::fs::read_to_string(lock_path(home)) else { return Lock::None };
    let mut it = t.split_whitespace();
    let pid: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let at: i64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let active = if pid != 0 { alive(pid) } else { now - at < LOCK_TTL };
    if active {
        Lock::Active
    } else {
        Lock::Stale
    }
}

/// For the dispatcher tick: true while a restore is running. A stale lock is logged and ignored.
pub fn restore_in_progress() -> bool {
    let home = tf_core::store::home();
    match lock_state(&home, chrono::Utc::now().timestamp(), &|p| crate::run::pid_alive(p)) {
        Lock::None => false,
        Lock::Active => true,
        Lock::Stale => {
            crate::daemon::log_line("removing a stale restore lock (backup-restore.lock): its restore is gone");
            remove_lock(&home);
            false
        }
    }
}

// ---- daily backup ----

#[derive(Debug, PartialEq, Eq)]
pub enum Auto {
    Skip,
    NoKey,
    Run,
}

/// Decide for this tick. `last_day` = UTC day of the last attempt by this process.
pub fn decide(now: i64, last_day: i64, backup_auto: Option<&str>, has_key: bool, restoring: bool) -> Auto {
    if backup_auto.is_some_and(|v| v.eq_ignore_ascii_case("off")) || restoring || now.div_euclid(86400) == last_day {
        return Auto::Skip;
    }
    if has_key {
        Auto::Run
    } else {
        Auto::NoKey
    }
}

static LAST_DAY: AtomicI64 = AtomicI64::new(-1);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Once per UTC day, in the background; returns at once. Never makes the key.
pub fn spawn_daily() {
    if RUNNING.load(Ordering::SeqCst) {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    // the keychain is asked at most once a day, not on every tick
    if now.div_euclid(86400) == LAST_DAY.load(Ordering::SeqCst) {
        return;
    }
    let auto = crate::stats::config_get("backup_auto");
    if auto.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("off")) {
        return;
    }
    let has_key = RealSecrets.get(KEY_SERVICE).ok().flatten().is_some();
    match decide(now, LAST_DAY.load(Ordering::SeqCst), auto.as_deref(), has_key, restore_in_progress()) {
        Auto::Skip => {}
        Auto::NoKey => {
            LAST_DAY.store(now.div_euclid(86400), Ordering::SeqCst);
            crate::daemon::log_line("daily backup skipped: no backup key yet; run tf backup once to make it");
        }
        Auto::Run => {
            LAST_DAY.store(now.div_euclid(86400), Ordering::SeqCst);
            if RUNNING.swap(true, Ordering::SeqCst) {
                return;
            }
            std::thread::spawn(move || {
                run_once(now);
                RUNNING.store(false, Ordering::SeqCst);
            });
        }
    }
}

fn run_once(now: i64) {
    let (secrets, age, tar, hubc) = (RealSecrets, RealAge, RealTar, RealHub);
    let hub = match crate::backup::hub_login(&secrets) {
        Ok(h) => h,
        Err(e) => {
            crate::daemon::log_line(&format!("daily backup failed: {e}"));
            return;
        }
    };
    let ctx = Ctx {
        home: tf_core::store::home(),
        backup_dir: crate::backup::backup_dir(),
        machine: crate::stats::machine(),
        hub,
        now,
        secrets: &secrets,
        age: &age,
        tar: &tar,
        hubc: &hubc,
    };
    let mut out = Vec::new();
    let r = backup(&ctx, &mut out);
    for l in String::from_utf8_lossy(&out).lines() {
        crate::daemon::log_line(&format!("daily backup: {l}"));
    }
    if let Err(e) = r {
        crate::daemon::log_line(&format!("daily backup failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::exec::PrivateDir;

    #[test]
    fn decide_rules() {
        let now = 1_800_000_000;
        let day = now / 86400;
        assert_eq!(decide(now, -1, None, true, false), Auto::Run);
        assert_eq!(decide(now, day, None, true, false), Auto::Skip);
        assert_eq!(decide(now, day - 1, None, true, false), Auto::Run);
        assert_eq!(decide(now, -1, Some("off"), true, false), Auto::Skip);
        assert_eq!(decide(now, -1, None, false, false), Auto::NoKey);
        assert_eq!(decide(now, -1, None, true, true), Auto::Skip);
    }

    #[test]
    fn lock_lifecycle() {
        let d = PrivateDir::new("lock").unwrap();
        let h = d.path();
        let (dead, alive) = (|_: u32| false, |_: u32| true);
        assert_eq!(lock_state(h, 1000, &dead), Lock::None);
        write_lock(h, 42, 1000).unwrap();
        assert_eq!(lock_state(h, 1100, &alive), Lock::Active, "pid alive");
        assert_eq!(lock_state(h, 1000 + LOCK_TTL + 1, &alive), Lock::Active, "pid alive, old");
        assert_eq!(lock_state(h, 1100, &dead), Lock::Stale, "restore killed: free at once");
        std::fs::write(lock_path(h), "garbage\n").unwrap();
        assert_eq!(lock_state(h, 1100, &dead), Lock::Active, "no pid: counts for an hour");
        assert_eq!(lock_state(h, LOCK_TTL + 1, &dead), Lock::Stale);
        remove_lock(h);
        assert_eq!(lock_state(h, 1000, &dead), Lock::None);
    }
}
