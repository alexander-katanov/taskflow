use anyhow::{bail, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// git, non-interactive and bounded in time.
pub trait Git: Sync {
    #[track_caller]
    fn run(&self, dir: &Path, args: &[&str], limit: std::time::Duration) -> Result<String>;
}

pub struct RealGit;

impl Git for RealGit {
    #[track_caller]
    fn run(&self, dir: &Path, args: &[&str], limit: std::time::Duration) -> Result<String> {
        let mut sp = tf_core::trace::command("git", args, dir);
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("GIT_PAGER", "cat")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_ASKPASS", "true");
        let (ok, out, err) = run_bounded(c, limit).map_err(|e| {
            if format!("{e}").contains("timed out") {
                sp.timeout()
            } else {
                sp.fail()
            }
            anyhow::anyhow!("git {}: {e}", args.join(" "))
        })?;
        if !ok {
            // `rev-parse --verify --quiet <ref>` exits 1 with no message when the ref is absent: a normal answer
            if !(err.trim().is_empty() && args.contains(&"--verify") && args.contains(&"--quiet")) {
                sp.fail();
            }
            bail!("git {}: {}", args.join(" "), err.trim());
        }
        Ok(out.trim().to_string())
    }
}

/// Runs `cmd` without ever waiting on a person: stdin closed, output captured, killed after
/// `limit`. Returns (success, stdout, stderr).
pub fn run_bounded(mut cmd: Command, limit: std::time::Duration) -> Result<(bool, String, String)> {
    use std::io::Read;
    use std::time::Instant;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = Instant::now();
    let ok = loop {
        if let Some(st) = child.try_wait()? {
            break st.success();
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out after {}s", limit.as_secs());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    Ok((ok, out.join().unwrap_or_default(), err.join().unwrap_or_default()))
}
