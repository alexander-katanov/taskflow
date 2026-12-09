//! Update check: tells the user that a newer tf release exists; never installs anything.
//! Source: the latest GitHub Release of `update_repo` (default: the public repo). At most one
//! request a day per machine, in a background thread; the answer is cached in
//! `~/.taskflow/update.json`. Network errors are silent (retry tomorrow).
//! Off: `update_check: off` in `~/.taskflow/config.yml`, or env `TF_UPDATE_CHECK=off`.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use tf_core::store::home;

pub const DEFAULT_REPO: &str = "alexander-katanov/taskflow";
const DAY: u64 = 24 * 3600;

/// What the cache holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cache {
    pub checked_at: u64,
    pub latest: String,
    pub url: String,
    pub title: String,
    /// the version the user said "don't show again" for
    pub dismissed: String,
}

/// A release as the check sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub title: String,
}

pub fn current() -> &'static str {
    env!("TF_VERSION")
}

fn cache_path() -> PathBuf {
    home().join("update.json")
}

pub fn read_cache() -> Cache {
    let v: Value = std::fs::read_to_string(cache_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Cache { checked_at: v.get("checked_at").and_then(Value::as_u64).unwrap_or(0), latest: s("latest"), url: s("url"), title: s("title"), dismissed: s("dismissed") }
}

fn write_cache(c: &Cache) {
    let v = json!({"checked_at": c.checked_at, "latest": c.latest, "url": c.url, "title": c.title, "dismissed": c.dismissed});
    let _ = std::fs::create_dir_all(home());
    let _ = std::fs::write(cache_path(), serde_json::to_string_pretty(&v).unwrap_or_default());
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Is the check switched on (config and env)?
pub fn enabled() -> bool {
    let off = |v: &str| matches!(v.trim().to_lowercase().as_str(), "off" | "false" | "0" | "no");
    if std::env::var("TF_UPDATE_CHECK").map(|v| off(&v)).unwrap_or(false) {
        return false;
    }
    !crate::stats::config_get("update_check").map(|v| off(&v)).unwrap_or(false)
}

/// (major, minor, patch, is_dev) of "v0.1.1", "0.0.2 + 3 commits (local build, abc)", "0.0.3-dev (…)".
pub fn parse_version(s: &str) -> Option<(u64, u64, u64, bool)> {
    let tok = s.trim().trim_start_matches('v').split_whitespace().next()?;
    let (num, pre) = match tok.split_once('-') {
        Some((n, p)) => (n, Some(p)),
        None => (tok, None),
    };
    let mut it = num.split('.').map(|p| p.parse::<u64>().ok());
    let (a, b, c) = (it.next()??, it.next()??, it.next()??);
    if it.next().is_some() {
        return None;
    }
    Some((a, b, c, pre.is_some_and(|p| p.starts_with("dev"))))
}

/// Is `latest` newer than `current`? Local builds compare by their base version (`0.0.2 + 3 commits`
/// is 0.0.2); `X-dev` is older than the release X.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(l), Some(c)) = (parse_version(latest), parse_version(current)) else { return false };
    (l.0, l.1, l.2) > (c.0, c.1, c.2) || ((l.0, l.1, l.2) == (c.0, c.1, c.2) && c.3 && !l.3)
}

/// The newest release in the cache when it is newer than this build (dismissed or not).
pub fn newer_in(c: &Cache, current: &str) -> Option<Release> {
    (!c.latest.is_empty() && is_newer(&c.latest, current)).then(|| Release { version: c.latest.trim_start_matches('v').to_string(), url: c.url.clone(), title: c.title.clone() })
}

/// The release to tell the user about: newer, check on.
pub fn available() -> Option<Release> {
    if !enabled() {
        return None;
    }
    newer_in(&read_cache(), current())
}

/// Same, but not when the user dismissed that version (for the TUI banner).
pub fn to_show() -> Option<Release> {
    let r = available()?;
    (read_cache().dismissed.trim_start_matches('v') != r.version).then_some(r)
}

pub fn dismiss(version: &str) {
    let mut c = read_cache();
    c.dismissed = version.to_string();
    write_cache(&c);
}

/// The banner line.
pub fn banner_text(r: &Release, current: &str) -> String {
    let have = current.split_whitespace().next().unwrap_or(current);
    format!("⬆ tf {} is out (you have {have}) — U: how to update", r.version)
}

/// The info page: notes title, URL, install commands (as in RELEASE.md).
pub fn info_lines(r: &Release, current: &str) -> Vec<String> {
    let v = &r.version;
    let mut l = vec![format!("tf {v} is out (this build: {current})"), String::new()];
    if !r.title.is_empty() {
        l.push(format!("Release: {}", r.title));
    }
    l.push(format!("Notes:   {}", r.url));
    let repo = crate::stats::config_get("update_repo").unwrap_or_else(|| DEFAULT_REPO.into());
    l.extend([
        String::new(),
        "To update (macOS arm64):".into(),
        format!("  curl -fsSL https://raw.githubusercontent.com/{repo}/main/install.sh | TF_VERSION=v{v} sh"),
        "  tf restart".into(),
        String::new(),
        "tf never installs anything by itself.".into(),
    ]);
    l
}

/// Parses the GitHub "latest release" answer.
pub fn parse_release(json_text: &str) -> Option<Release> {
    let v: Value = serde_json::from_str(json_text).ok()?;
    let tag = v.get("tag_name")?.as_str()?;
    parse_version(tag)?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Some(Release { version: tag.trim_start_matches('v').to_string(), url: s("html_url"), title: s("name") })
}

/// Asks GitHub. With `update_repo` set: through `gh` (if installed and logged in), else a plain
/// request to the public repo. None on any failure.
fn fetch() -> Option<Release> {
    let out = match crate::stats::config_get("update_repo") {
        Some(repo) => {
            let ok = Command::new("gh").args(["auth", "status"]).stdout(Stdio::null()).stderr(Stdio::null()).status().ok()?.success();
            if !ok {
                return None;
            }
            Command::new("gh").args(["api", &format!("repos/{repo}/releases/latest")]).stderr(Stdio::null()).output().ok()?
        }
        None => Command::new("curl")
            .args(["-fsSL", "-m", "10", "-H", &format!("User-Agent: taskflow/{}", current().split_whitespace().next().unwrap_or("")), "-H", "Accept: application/vnd.github+json"])
            .arg(format!("https://api.github.com/repos/{DEFAULT_REPO}/releases/latest"))
            .stderr(Stdio::null())
            .output()
            .ok()?,
    };
    out.status.success().then(|| parse_release(&String::from_utf8_lossy(&out.stdout))).flatten()
}

/// Does GitHub answer 404 for the latest release (the repo has none yet)? Only asked after a failed check.
fn no_release_yet() -> bool {
    match crate::stats::config_get("update_repo") {
        Some(repo) => Command::new("gh")
            .args(["api", &format!("repos/{repo}/releases/latest")])
            .output()
            .map(|o| !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("404"))
            .unwrap_or(false),
        None => Command::new("curl")
            .args(["-sL", "-m", "10", "-o", "/dev/null", "-w", "%{http_code}", "-H", "User-Agent: taskflow"])
            .arg(format!("https://api.github.com/repos/{DEFAULT_REPO}/releases/latest"))
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "404")
            .unwrap_or(false),
    }
}

/// The check, with the network and the clock injected. Returns true when a request was made.
/// The day is used up even when the request fails (retry tomorrow); `force` ignores the day.
pub fn check_with(enabled: bool, force: bool, now: u64, fetch: impl FnOnce() -> Option<Release>) -> bool {
    if !enabled {
        return false;
    }
    let mut c = read_cache();
    if !force && c.checked_at != 0 && now < c.checked_at + DAY {
        return false;
    }
    c.checked_at = now;
    if let Some(r) = fetch() {
        c.latest = r.version;
        c.url = r.url;
        c.title = r.title;
    }
    write_cache(&c);
    true
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Starts the once-a-day check in the background; returns at once.
pub fn spawn_check() {
    if !enabled() || RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let c = read_cache();
    if c.checked_at != 0 && now_secs() < c.checked_at + DAY {
        RUNNING.store(false, Ordering::SeqCst);
        return;
    }
    std::thread::spawn(|| {
        check_with(true, false, now_secs(), fetch);
        RUNNING.store(false, Ordering::SeqCst);
    });
}

/// `tf update-check`: check now and print the answer.
pub fn run_cli() {
    if !enabled() {
        println!("update check is off (update_check: off in config.yml, or TF_UPDATE_CHECK=off)");
        return;
    }
    check_with(true, true, now_secs(), fetch);
    let c = read_cache();
    match newer_in(&c, current()) {
        Some(r) => println!("tf {} is out (you have {}): {}", r.version, current(), r.url),
        None if c.latest.is_empty() => println!("{}", if no_release_yet() { "no release published yet" } else { "could not reach the release page" }),
        None => println!("tf is up to date (latest release {}, you have {})", c.latest, current()),
    }
}

/// ` (0.1.1 available)` for `tf -V`, or "".
pub fn version_suffix() -> String {
    available().map(|r| format!(" ({} available)", r.version)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn rel(v: &str) -> Release {
        Release { version: v.into(), url: "https://example.test/r".into(), title: "T".into() }
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"), "equal");
        assert!(!is_newer("0.1.0", "0.1.1"), "newer local");
        assert!(!is_newer("0.0.2", "0.0.2 + 3 commits (local build, abc1234)"), "local + commits counts as its base");
        assert!(is_newer("0.0.3", "0.0.2 + 3 commits (local build, abc1234)"));
        assert!(is_newer("0.0.3", "0.0.3-dev (local build, abc1234)"), "-dev is older than its release");
        assert!(!is_newer("0.0.2", "0.0.3-dev (local build, abc1234)"));
        assert!(is_newer("0.10.0", "0.9.9"), "numeric, not text");
        assert!(!is_newer("garbage", "0.1.0"));
    }

    #[test]
    fn parses_release_json() {
        let r = parse_release(r#"{"tag_name":"v0.1.1","html_url":"https://x/y","name":"Fixes"}"#).unwrap();
        assert_eq!((r.version.as_str(), r.url.as_str(), r.title.as_str()), ("0.1.1", "https://x/y", "Fixes"));
        assert!(parse_release("not json").is_none());
        assert!(parse_release(r#"{"tag_name":"nightly"}"#).is_none());
    }

    #[test]
    fn banner_and_info_text() {
        let t = banner_text(&rel("0.1.1"), "0.1.0 (local build)");
        assert_eq!(t, "⬆ tf 0.1.1 is out (you have 0.1.0) — U: how to update");
        let i = info_lines(&rel("0.1.1"), "0.1.0").join("\n");
        assert!(i.contains("https://example.test/r") && i.contains("install.sh") && i.contains("TF_VERSION=v0.1.1") && i.contains("tf restart"));
        assert!(!i.contains("gh release"));
    }

    // install.sh downloads what the Pack step of publish.yml builds: keep the two in sync
    #[test]
    fn install_sh_matches_publish_workflow() {
        let sh = include_str!("../../../install.sh");
        let yml = include_str!("../../../.github/workflows/publish.yml");
        assert!(sh.contains("TARGET=\"aarch64-apple-darwin\"") && yml.contains("TARGET: aarch64-apple-darwin"));
        assert!(sh.contains("archive=\"tf-$tag-$TARGET.tar.gz\"") && yml.contains("archive=\"tf-${NAME}-${TARGET}.tar.gz\""));
        assert!(sh.contains("\"$archive.sha256\"") && yml.contains("\"$archive.sha256\""));
        assert!(yml.contains("format('v{0}'"), "the tag in the asset name is v<version>");
    }

    // cache, off switch, dismiss: one test, since they share TASKFLOW_HOME and the environment
    #[test]
    fn cache_once_a_day_errors_off_switch_dismiss() {
        let dir = std::env::temp_dir().join(format!("tf-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("TASKFLOW_HOME", &dir);
        std::env::remove_var("TF_UPDATE_CHECK");
        let calls = Cell::new(0);
        let f = |r: Option<Release>| {
            calls.set(calls.get() + 1);
            r
        };

        // off: no request, no cache file
        assert!(!check_with(false, true, 1000, || f(Some(rel("9.9.9")))));
        assert_eq!(calls.get(), 0);
        assert!(!cache_path().exists());
        std::env::set_var("TF_UPDATE_CHECK", "off");
        assert!(!enabled());
        assert!(available().is_none());
        std::env::remove_var("TF_UPDATE_CHECK");
        assert!(enabled());

        // network error: day used up, nothing cached, nothing to show
        assert!(check_with(true, false, 1000, || f(None)));
        assert_eq!(read_cache().latest, "");
        assert!(newer_in(&read_cache(), "0.1.0").is_none());
        // same day: no second request
        assert!(!check_with(true, false, 1000 + DAY - 1, || f(Some(rel("9.9.9")))));
        assert_eq!(calls.get(), 1);
        // next day: asks again and caches
        assert!(check_with(true, false, 1000 + DAY, || f(Some(rel("9.9.9")))));
        assert_eq!(calls.get(), 2);
        assert_eq!(read_cache().latest, "9.9.9");
        // a later failure keeps the known release
        assert!(check_with(true, false, 1000 + 2 * DAY, || f(None)));
        assert_eq!(read_cache().latest, "9.9.9");
        // force ignores the day
        assert!(check_with(true, true, 1000 + 2 * DAY, || f(Some(rel("9.9.9")))));

        // banner shows until dismissed; a newer version shows again
        assert_eq!(to_show().map(|r| r.version), Some("9.9.9".into()));
        dismiss("9.9.9");
        assert!(to_show().is_none());
        assert!(available().is_some(), "-V still says so");
        check_with(true, true, 5, || Some(rel("10.0.0")));
        assert_eq!(to_show().map(|r| r.version), Some("10.0.0".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
