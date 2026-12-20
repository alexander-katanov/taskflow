use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// The `gh` CLI.
pub trait Gh {
    /// Is gh installed and logged in? None when it cannot be started.
    fn auth_ok(&self) -> Option<bool>;
    /// `gh api <args>`, waited for; the exit code is the caller's to read.
    fn api(&self, args: &[String]) -> std::io::Result<Output>;
    /// `gh api -i <args>`: stdout (status line, headers, body); None when it cannot start or
    /// does not finish in `limit` (killed). The exit code is not looked at (304 / 4xx exit non-zero).
    fn api_with_headers(&self, args: &[String], limit: Duration) -> Option<Vec<u8>>;
    /// Downloads a release's archive and its `.sha256` into `dir`; true on success.
    fn release_download(&self, repo: &str, tag: &str, archive: &str, dir: &Path) -> bool;
}

pub struct RealGh;

impl Gh for RealGh {
    fn auth_ok(&self) -> Option<bool> {
        Some(Command::new("gh").args(["auth", "status"]).stdout(Stdio::null()).stderr(Stdio::null()).status().ok()?.success())
    }

    fn api(&self, args: &[String]) -> std::io::Result<Output> {
        Command::new("gh").arg("api").args(args).output()
    }

    fn api_with_headers(&self, args: &[String], limit: Duration) -> Option<Vec<u8>> {
        let mut cmd = Command::new("gh");
        cmd.arg("api").arg("-i").args(args);
        run_timeout(cmd, limit)
    }

    fn release_download(&self, repo: &str, tag: &str, archive: &str, dir: &Path) -> bool {
        Command::new("gh")
            .args(["release", "download", tag, "-R", repo, "-p", archive, "-p", &format!("{archive}.sha256"), "-D"])
            .arg(dir)
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Runs `cmd`, returns its stdout; None when it cannot start or does not finish in `limit` (killed).
/// gh exits non-zero for 304 / 4xx but still prints the headers, so the exit code is not looked at.
pub(crate) fn run_timeout(mut cmd: Command, limit: Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = vec![];
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok(),
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fakes::FakeGh;
    use super::*;

    #[test]
    fn the_fake_records_and_answers() {
        let mut gh = FakeGh::default();
        (gh.logged_in, gh.stdout, gh.code) = (true, "{}".into(), 1);
        assert_eq!(gh.auth_ok(), Some(true));
        let o = gh.api(&["repos/a/b".to_string()]).unwrap();
        assert!(!o.status.success());
        assert_eq!(o.stdout, b"{}");
        assert_eq!(gh.calls(), ["auth status", "api repos/a/b"]);
    }
}
