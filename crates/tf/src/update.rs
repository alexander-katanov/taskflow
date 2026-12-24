//! Update check (tells the user that a newer tf release exists) and `tf update` (installs it, only on request).
//! Source: the latest GitHub Release of `update_repo` (default: the public repo). At most one
//! request a day per machine, in a background thread; the answer is cached in
//! `~/.taskflow/update.json`. Network errors are silent (retry tomorrow).
//! Off: `update_check: off` in `~/.taskflow/config.yml`, or env `TF_UPDATE_CHECK=off`.

use crate::adapters::{Gh, Procs, RealProcs};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use tf_core::store::home;

pub const DEFAULT_REPO: &str = tf_core::settings::DEFAULT_UPDATE_REPO;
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
    Cache {
        checked_at: v.get("checked_at").and_then(Value::as_u64).unwrap_or(0),
        latest: s("latest"),
        url: s("url"),
        title: s("title"),
        dismissed: s("dismissed"),
    }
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
    (!c.latest.is_empty() && is_newer(&c.latest, current)).then(|| Release {
        version: c.latest.trim_start_matches('v').to_string(),
        url: c.url.clone(),
        title: c.title.clone(),
    })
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
        "  tf update".into(),
        "  tf restart".into(),
        String::new(),
        format!("Or: curl -fsSL https://raw.githubusercontent.com/{repo}/main/install.sh | TF_VERSION=v{v} sh"),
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
    crate::dispatch_events::gh_call("gh: checking for a new tf release", None, None, None, None);
    let gh = crate::adapters::RealGh;
    let out = match crate::stats::config_get("update_repo") {
        Some(repo) => {
            if !gh.auth_ok()? {
                return None;
            }
            gh.api(&[format!("repos/{repo}/releases/latest")]).ok()?
        }
        None => RealProcs
            .output_with("curl".as_ref(), &mut |c| {
                c.args([
                    "-fsSL",
                    "-m",
                    "10",
                    "-H",
                    &format!("User-Agent: taskflow/{}", current().split_whitespace().next().unwrap_or("")),
                    "-H",
                    "Accept: application/vnd.github+json",
                ])
                .arg(format!("https://api.github.com/repos/{DEFAULT_REPO}/releases/latest"))
                .stderr(Stdio::null());
            })
            .ok()?,
    };
    out.status.success().then(|| parse_release(&String::from_utf8_lossy(&out.stdout))).flatten()
}

/// Does GitHub answer 404 for the latest release (the repo has none yet)? Only asked after a failed check.
fn no_release_yet() -> bool {
    match crate::stats::config_get("update_repo") {
        Some(repo) => crate::adapters::RealGh
            .api(&[format!("repos/{repo}/releases/latest")])
            .map(|o| !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("404"))
            .unwrap_or(false),
        None => RealProcs
            .output_with("curl".as_ref(), &mut |c| {
                c.args(["-sL", "-m", "10", "-o", "/dev/null", "-w", "%{http_code}", "-H", "User-Agent: taskflow"])
                    .arg(format!("https://api.github.com/repos/{DEFAULT_REPO}/releases/latest"));
            })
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
    let checked_at = read_cache().checked_at;
    if !force && checked_at != 0 && now < checked_at + DAY {
        return false;
    }
    let release = fetch();
    // read again: the request takes seconds, and a dismiss made meanwhile must survive
    let mut c = read_cache();
    c.checked_at = now;
    if let Some(r) = release {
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
    // unit tests build Apps, whose refresh lands here: a background thread would call GitHub and
    // rewrite update.json in whichever TASKFLOW_HOME another test has set by then
    if cfg!(test) || !enabled() || RUNNING.swap(true, Ordering::SeqCst) {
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
        None if c.latest.is_empty() => {
            println!("{}", if no_release_yet() { "no release published yet" } else { "could not reach the release page" })
        }
        None => println!("tf is up to date (latest release {}, you have {})", c.latest, current()),
    }
}

const TARGET: &str = "aarch64-apple-darwin";

/// Is this a build from source (not a release asset)?
pub fn is_local_build(current: &str) -> bool {
    current.contains("local build")
}

/// `tf update` refuses a local build unless `--force`.
pub fn check_installable(current: &str, force: bool) -> Result<(), String> {
    if is_local_build(current) && !force {
        return Err(format!(
            "this tf ({current}) was built from source, so a release would overwrite your own build.\nUpdate it with git pull + cargo install, or run `tf update --force` to replace it with the release anyway."
        ));
    }
    Ok(())
}

/// Checks `file` against the first field of a `.sha256` file's text.
pub fn verify_sha256(file: &std::path::Path, sha_text: &str) -> Result<(), String> {
    let want = sha_text.split_whitespace().next().unwrap_or("").to_lowercase();
    if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the .sha256 file is not a sha256 checksum".into());
    }
    let out = RealProcs
        .output_with("shasum".as_ref(), &mut |c| {
            c.args(["-a", "256"]).arg(file);
        })
        .map_err(|e| format!("shasum is required: {e}"))?;
    let got = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or("").to_lowercase();
    if got != want {
        return Err(format!("sha256 check FAILED (expected {want}, got {got}); nothing was installed"));
    }
    Ok(())
}

/// Replaces the binary `exe` (following symlinks, so ~/.local/bin/tf -> ~/.cargo/bin/tf replaces the
/// target) with `new`, atomically: copy next to it, then rename over it.
pub fn replace_binary(exe: &std::path::Path, new: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let target = std::fs::canonicalize(exe).map_err(|e| format!("cannot resolve {}: {e}", exe.display()))?;
    let tmp = target.with_file_name(format!(".tf.new.{}", std::process::id()));
    let res = std::fs::copy(new, &tmp)
        .and_then(|_| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&tmp, &target));
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", target.display()));
    }
    let _ = RealProcs.status_with("xattr".as_ref(), &mut |c| {
        c.args(["-d", "com.apple.quarantine"]).arg(&target).stderr(Stdio::null());
    });
    Ok(target)
}

fn curl_to(url: &str, out: &std::path::Path) -> Result<(), String> {
    let ok = RealProcs
        .status_with("curl".as_ref(), &mut |c| {
            c.args(["-fsSL", "-m", "300", "-H", "User-Agent: taskflow", "-o"]).arg(out).arg(url).stderr(Stdio::null());
        })
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err(format!("could not download {url}"))
    }
}

/// Where the release assets come from: `update_repo` (through `gh`, works for private repos) or the public repo (curl).
#[derive(Debug, PartialEq)]
enum Source {
    Gh(String),
    Public(String),
}

fn source_for(update_repo: Option<String>) -> Source {
    match update_repo {
        Some(r) => Source::Gh(r),
        None => Source::Public(DEFAULT_REPO.into()),
    }
}

fn download_assets(src: &Source, tag: &str, archive: &str, dir: &std::path::Path) -> Result<(), String> {
    match src {
        Source::Gh(repo) => {
            if !crate::adapters::RealGh.release_download(repo, tag, archive, dir) {
                return Err(format!("could not download {archive} from {repo} with gh"));
            }
            std::fs::rename(dir.join(format!("{archive}.sha256")), dir.join("sum")).map_err(|e| e.to_string())
        }
        Source::Public(repo) => {
            let base = format!("https://github.com/{repo}/releases/download/{tag}");
            curl_to(&format!("{base}/{archive}"), &dir.join(archive))?;
            curl_to(&format!("{base}/{archive}.sha256"), &dir.join("sum"))
        }
    }
}

fn install_latest(current: &str) -> Result<(), String> {
    let r = fetch().ok_or("could not reach the release page (no network, or no release published yet)")?;
    if !is_newer(&r.version, current) {
        println!("tf is up to date (latest release {}, you have {current})", r.version);
        return Ok(());
    }
    let src = source_for(crate::stats::config_get("update_repo"));
    let tag = format!("v{}", r.version);
    let archive = format!("tf-{tag}-{TARGET}.tar.gz");
    let dir = std::env::temp_dir().join(format!("tf-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let result = (|| {
        println!("Downloading tf {} ...", r.version);
        download_assets(&src, &tag, &archive, &dir)?;
        let sum = std::fs::read_to_string(dir.join("sum")).map_err(|e| e.to_string())?;
        verify_sha256(&dir.join(&archive), &sum)?;
        println!("sha256 ok");
        let ok = RealProcs
            .status_with("tar".as_ref(), &mut |c| {
                c.arg("-xzf").arg(dir.join(&archive)).arg("-C").arg(&dir).arg("tf");
            })
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err(format!("could not unpack {archive}"));
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        replace_binary(&exe, &dir.join("tf"))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    let target = result?;
    println!("Installed {}", target.display());
    println!("tf {} -> {}", current.split_whitespace().next().unwrap_or(current), r.version);
    println!("Run `tf restart` to switch the dispatcher and session server to the new version.");
    Ok(())
}

/// `tf update`: install the latest release; `--check`: only say whether there is one.
pub fn run_update(check: bool, force: bool) -> Result<(), String> {
    if check {
        run_cli();
        return Ok(());
    }
    check_installable(current(), force)?;
    install_latest(current())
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
    fn download_source_follows_update_repo() {
        assert_eq!(source_for(None), Source::Public(DEFAULT_REPO.into()));
        assert_eq!(source_for(Some("me/private".into())), Source::Gh("me/private".into()));
    }

    #[test]
    fn local_build_refused_without_force() {
        let local = "0.1.1 + 2 commits (local build, abc1234)";
        assert!(check_installable(local, false).unwrap_err().contains("built from source"));
        assert!(check_installable(local, true).is_ok());
        assert!(check_installable("0.1.1", false).is_ok());
    }

    #[test]
    fn sha256_match_and_mismatch() {
        let dir = std::env::temp_dir().join(format!("tf-sha-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.bin");
        std::fs::write(&f, b"hello\n").unwrap();
        // sha256 of "hello\n"
        let good = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03  a.bin";
        assert!(verify_sha256(&f, good).is_ok());
        let bad = format!("{}  a.bin", "0".repeat(64));
        assert!(verify_sha256(&f, &bad).unwrap_err().contains("FAILED"));
        assert!(verify_sha256(&f, "nonsense").is_err());
        // replace follows a symlink and replaces its target
        let real = dir.join("real");
        let link = dir.join("link");
        std::fs::write(&real, b"old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        replace_binary(&link, &f).unwrap();
        assert_eq!(std::fs::read(&real).unwrap(), b"hello\n");
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&dir);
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
        assert!(
            i.contains("https://example.test/r")
                && i.contains("tf update")
                && i.contains("install.sh")
                && i.contains("TF_VERSION=v0.1.1")
                && i.contains("tf restart")
        );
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
        let _home = crate::test_env::home_lock();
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

        // a dismiss made while the request runs survives, with a release and without one
        for (now, answer) in [(10, Some(rel("10.0.0"))), (11, None)] {
            dismiss("");
            check_with(true, true, now, || {
                dismiss("10.0.0");
                answer
            });
            assert_eq!((read_cache().dismissed.as_str(), read_cache().checked_at), ("10.0.0", now));
            assert!(to_show().is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
