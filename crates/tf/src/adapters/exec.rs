//! Shared plumbing for the secret-handling adapters: run a program with bytes on stdin,
//! and a private (0700) temp dir that is removed on drop.

use anyhow::{anyhow, Result};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// What to run: argv (never holds a secret) and the bytes for stdin (may hold one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Vec<u8>,
}

/// Run `inv`. `missing` is the error text when the program is not installed.
pub fn run(inv: &Invocation, missing: &str) -> Result<Output> {
    let mut child =
        Command::new(&inv.program).args(&inv.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(
            |e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    anyhow!("{missing}")
                } else {
                    anyhow!("cannot run {}: {e}", inv.program)
                }
            },
        )?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let data = inv.stdin.clone();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output()?;
    let _ = writer.join();
    Ok(out)
}

/// True when `program` is found on PATH.
pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").map(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file())).unwrap_or(false)
}

pub struct PrivateDir(PathBuf);

impl PrivateDir {
    pub fn new(tag: &str) -> Result<Self> {
        // a per-process counter makes the name unique even when the clock is coarse
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let p = std::env::temp_dir().join(format!("tf-{tag}-{}-{seq}-{nanos}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&p)?;
        Ok(Self(p))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// Removes `tf-<tag>-<pid>-…` temp dirs in `tmp` whose process is gone (killed before its Drop ran).
/// Only the tags this tool makes; returns how many were removed.
pub fn sweep_stale_tmp(tmp: &Path, alive: &dyn Fn(u32) -> bool) -> usize {
    const TAGS: [&str; 6] = ["backup", "restore", "age", "hub", "trace", "tar"];
    let Ok(rd) = std::fs::read_dir(tmp) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("tf-") else { continue };
        let Some((tag, rest)) = rest.split_once('-') else { continue };
        if !TAGS.contains(&tag) {
            continue;
        }
        let Some(pid) = rest.split('-').next().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || alive(pid) || !e.path().is_dir() {
            continue;
        }
        if std::fs::remove_dir_all(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
