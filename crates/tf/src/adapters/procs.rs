//! Seam for the processes sessions start: the PTY child, the background server and the
//! `lsof`/`ps` probes.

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

impl Procs for RealProcs {
    fn output(&self, cmd: &str, args: &[&str]) -> Option<String> {
        Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn spawn_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Child> {
        let mut c = Command::new(program);
        configure(&mut c);
        c.spawn()
    }

    fn output_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Output> {
        let mut c = Command::new(program);
        configure(&mut c);
        c.output()
    }

    fn status_with(&self, program: &std::ffi::OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<ExitStatus> {
        let mut c = Command::new(program);
        configure(&mut c);
        c.status()
    }
}
