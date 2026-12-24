//! Seam for the processes sessions start: the PTY child, the background server and the
//! `lsof`/`ps` probes.

use std::ffi::OsStr;
use std::io;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

pub trait Procs {
    /// Run `cmd args` with stdin and stderr closed; its stdout, or None if it could not run.
    fn output(&self, cmd: &str, args: &[&str]) -> Option<String>;
    /// Start `program`, letting `configure` set up the command (args, env, stdio, pre_exec).
    fn spawn_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Child>;
    /// Run `program` to completion, capturing its output; `configure` sets up the command.
    fn output_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Output>;
    /// Run `program` to completion with inherited/configured stdio and return its exit status.
    fn status_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<ExitStatus>;
}

pub struct RealProcs;

/// Unit tests never start, stop or restart the long-lived parts: `launchctl` reaches the user's
/// login agent whatever HOME says, and running the test binary as `tf` (`daemon run`, `server`,
/// `run`) runs the tests inside themselves. Does nothing in a real build.
pub(super) fn guard(program: &OsStr) -> io::Result<()> {
    #[cfg(test)]
    {
        let real = |p: &std::path::Path| p.canonicalize().ok();
        let own = std::env::current_exe().ok().and_then(|p| real(&p));
        let p = std::path::Path::new(program);
        if p.file_name() == Some(OsStr::new("launchctl")) || (own.is_some() && real(p) == own) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unit tests never start, stop or restart tf"));
        }
    }
    let _ = program;
    Ok(())
}

impl Procs for RealProcs {
    fn output(&self, cmd: &str, args: &[&str]) -> Option<String> {
        guard(cmd.as_ref()).ok()?;
        Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn spawn_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Child> {
        guard(program)?;
        let mut c = Command::new(program);
        configure(&mut c);
        c.spawn()
    }

    fn output_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Output> {
        guard(program)?;
        let mut c = Command::new(program);
        configure(&mut c);
        c.output()
    }

    fn status_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<ExitStatus> {
        guard(program)?;
        let mut c = Command::new(program);
        configure(&mut c);
        c.status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ClaudeRunner;

    // the arguments are harmless on purpose: they are what runs if the guard is ever lost
    #[test]
    fn tests_cannot_reach_launchctl_or_run_tf() {
        let refused = |e: io::Error| assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}");
        let quiet = |c: &mut Command| {
            c.stdout(Stdio::null()).stderr(Stdio::null());
        };
        let exe = std::env::current_exe().unwrap();
        for exe in [exe.clone(), exe.canonicalize().unwrap()] {
            let mut list = |c: &mut Command| {
                quiet(c);
                c.arg("--list");
            };
            refused(RealProcs.spawn_with(exe.as_os_str(), &mut list).map(|mut c| c.wait()).unwrap_err());
            refused(RealProcs.output_with(exe.as_os_str(), &mut list).unwrap_err());
        }
        refused(
            RealProcs
                .status_with("launchctl".as_ref(), &mut |c| {
                    quiet(c);
                    c.arg("help");
                })
                .unwrap_err(),
        );
        assert_eq!(RealProcs.output("launchctl", &["help"]), None);
        let null = std::fs::File::create("/dev/null").unwrap();
        let err = crate::adapters::RealClaude.spawn_detached(exe, &["--list".into()], null).unwrap_err();
        assert!(format!("{err:#}").contains("unit tests never"), "{err:#}");
    }
}
