//! Usage / rate limit of the Claude account ("You've hit your 5-hour limit · resets 6:40pm
//! (Europe/Athens)"). It is account-wide, so one machine-wide record (`<home>/usage_limit.<account>`, json:
//! until, backoff, text) holds every lead back until it expires. A run whose result is the limit
//! message is not a "stopped without a hand-off"; the dispatcher starts nothing while the record holds.

use crate::adapters::{Procs, RealProcs};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use tf_core::store;

pub use tf_core::limit::{is_limit_text, Limit};

pub fn now() -> u64 {
    crate::phase::now()
}

/// Is this stream event the end of a run that failed on a usage / rate limit? Returns its text.
pub fn detect(v: &Value) -> Option<String> {
    if v.get("type").and_then(Value::as_str) != Some("result") || v.get("is_error").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let text = v.get("result").and_then(Value::as_str).unwrap_or("").to_string();
    let status = v.get("api_error_status").and_then(Value::as_u64);
    is_limit_text(&text, status).then_some(text)
}

/// UTC offset of a named zone ("Europe/Athens") via `date`; None for anything odd.
pub fn zone_offset(name: &str) -> Option<i32> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)) {
        return None;
    }
    let o = RealProcs
        .output_with("date".as_ref(), &mut |c| {
            c.arg("+%z").env("TZ", name);
        })
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if s.len() != 5 {
        return None;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let (h, m) = (s[1..3].parse::<i32>().ok()?, s[3..5].parse::<i32>().ok()?);
    Some(sign * (h * 3600 + m * 60))
}

fn local_offset() -> i32 {
    use chrono::Offset;
    chrono::Local::now().offset().fix().local_minus_utc()
}

pub fn clock(until: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(until as i64, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

/// Name used for the single implicit account when no `accounts` list is configured.
pub const DEFAULT_ACCOUNT: &str = "default";

/// The account the argument-less helpers mean: the first configured one, else "default".
pub fn default_account() -> String {
    crate::accounts::load().0.first().map(|a| a.name.clone()).unwrap_or_else(|| DEFAULT_ACCOUNT.into())
}

fn legacy_file(home: &Path) -> PathBuf {
    home.join("usage_limit")
}

/// `<home>/usage_limit.<account>`: one record per account.
fn file_in(home: &Path, account: &str) -> PathBuf {
    let safe: String = account.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    home.join(format!("usage_limit.{safe}"))
}

/// Reads the record of `account`. The old global `<home>/usage_limit` belongs to `first` (the first
/// account, or the default one): it is moved to that account's file when this account is `first`.
fn read_in(home: &Path, account: &str, first: &str) -> Option<Limit> {
    let f = file_in(home, account);
    if account == first && !f.exists() && legacy_file(home).is_file() {
        let _ = fs::rename(legacy_file(home), &f);
    }
    let v: Value = serde_json::from_str(&fs::read_to_string(f).ok()?).ok()?;
    Some(Limit {
        until: v.get("until")?.as_u64()?,
        backoff: v.get("backoff").and_then(Value::as_u64).unwrap_or(0),
        text: v.get("text").and_then(Value::as_str).unwrap_or("").into(),
    })
}

fn first_name() -> String {
    default_account()
}

fn read(account: &str) -> Option<Limit> {
    read_in(&store::home(), account, &first_name())
}

/// The limit of `account` while it still holds (until > now); None otherwise.
pub fn active_for(account: &str) -> Option<Limit> {
    read(account).filter(|l| l.until > now())
}

/// Same for the default (first) account: the single-account behaviour.
pub fn active() -> Option<Limit> {
    active_for(&default_account())
}

/// "usage limit until 18:40" for queues and start reports.
pub fn reason_for(account: &str) -> Option<String> {
    active_for(account).map(|l| format!("usage limit until {}", clock(l.until)))
}

pub fn reason() -> Option<String> {
    reason_for(&default_account())
}

/// Records a limit seen in a run on `account`. Returns true when this changed the record (new limit,
/// or a later moment), so History gets one line, not one per retry.
pub fn record_for(account: &str, text: &str) -> bool {
    record_in(&store::home(), account, &first_name(), text, now(), local_offset(), &zone_offset)
}

pub fn record_in(home: &Path, account: &str, first: &str, text: &str, now: u64, local: i32, zone: &dyn Fn(&str) -> Option<i32>) -> bool {
    let prev = read_in(home, account, first);
    let Some(l) = tf_core::limit::next_record(prev.as_ref(), text, now, local, zone) else { return false };
    let (until, backoff) = (l.until, l.backoff);
    let _ = fs::create_dir_all(home);
    let _ = fs::write(file_in(home, account), json!({"until": until, "backoff": backoff, "text": text}).to_string());
    true
}

/// A run on `account` ended without a limit: forget the back-off growth.
pub fn ok_for(account: &str) {
    let home = store::home();
    if read_in(&home, account, &first_name()).is_some_and(|l| l.until <= now()) {
        let _ = fs::remove_file(file_in(&home, account));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATH: i32 = 7200;
    fn z(n: &str) -> Option<i32> {
        (n == "Europe/Athens").then_some(ATH)
    }

    #[test]
    fn detects_the_limit_result() {
        let v =
            json!({"type":"result","is_error":true,"result":"You've hit your 5-hour limit · resets 6:40pm (Europe/Athens)","num_turns":1});
        assert!(detect(&v).is_some());
        assert!(detect(&json!({"type":"result","is_error":true,"result":"API Error: 529 overloaded_error"})).is_some());
        assert!(detect(&json!({"type":"result","is_error":true,"result":"x","api_error_status":429})).is_some());
        assert!(detect(&json!({"type":"result","is_error":false,"result":"You've hit your limit"})).is_none());
        assert!(detect(&json!({"type":"result","is_error":true,"result":"tests failed"})).is_none());
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-limit-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn rec(d: &Path, acc: &str, text: &str, at: u64) -> bool {
        record_in(d, acc, "a", text, at, 0, &z)
    }

    #[test]
    fn backoff_grows_and_retries_stay_quiet() {
        let dir = tmp("backoff");
        let n = now();
        assert!(rec(&dir, "a", "overloaded", n));
        assert_eq!(read_in(&dir, "a", "a").unwrap().until, n + tf_core::limit::BASE_BACKOFF);
        assert!(!rec(&dir, "a", "overloaded", n + 5), "retry inside the window: no new record");
        // after expiry the next hit doubles
        let later = n + tf_core::limit::BASE_BACKOFF + 1;
        assert!(rec(&dir, "a", "overloaded", later));
        assert_eq!(read_in(&dir, "a", "a").unwrap().backoff, tf_core::limit::BASE_BACKOFF * 2);
        // a parsed reset time wins
        assert!(rec(&dir, "a", "resets 6:40pm (Europe/Athens)", later + 86400));
        assert_eq!(read_in(&dir, "a", "a").unwrap().backoff, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn accounts_are_independent() {
        let dir = tmp("indep");
        let n = now();
        assert!(rec(&dir, "a", "overloaded", n));
        assert!(read_in(&dir, "b", "a").is_none());
        assert!(rec(&dir, "b", "overloaded", n), "b has its own record");
        fs::remove_file(file_in(&dir, "a")).unwrap();
        assert!(read_in(&dir, "b", "a").is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_record_moves_to_the_first_account() {
        let dir = tmp("migrate");
        fs::write(legacy_file(&dir), json!({"until": 99, "backoff": 0, "text": "old"}).to_string()).unwrap();
        assert!(read_in(&dir, "b", "a").is_none(), "other accounts do not take it");
        assert!(legacy_file(&dir).exists());
        let l = read_in(&dir, "a", "a").unwrap();
        assert_eq!((l.until, l.text.as_str()), (99, "old"));
        assert!(!legacy_file(&dir).exists());
        assert!(file_in(&dir, "a").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
