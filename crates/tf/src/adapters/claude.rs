use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// Starts the `claude` lead process and the detached `tf run` process.
pub trait ClaudeRunner {
    /// The bare command that runs claude (arguments and environment are added by the caller).
    fn command(&self) -> Command;
    /// Starts a prepared command.
    fn spawn(&self, cmd: &mut Command) -> std::io::Result<Child>;
    /// Starts `exe args` in the background in its own process group, stdout discarded,
    /// stderr to `err`. Returns the pid.
    fn spawn_detached(&self, exe: PathBuf, args: &[String], err: std::fs::File) -> Result<u32>;
}

pub struct RealClaude;

impl ClaudeRunner for RealClaude {
    fn command(&self) -> Command {
        Command::new("claude")
    }

    fn spawn(&self, cmd: &mut Command) -> std::io::Result<Child> {
        cmd.spawn()
    }

    fn spawn_detached(&self, exe: PathBuf, args: &[String], err: std::fs::File) -> Result<u32> {
        use std::os::unix::process::CommandExt;
        super::procs::guard(exe.as_os_str()).context("failed to start tf run")?;
        let child = Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .process_group(0)
            .spawn()
            .context("failed to start tf run")?;
        Ok(child.id())
    }
}
