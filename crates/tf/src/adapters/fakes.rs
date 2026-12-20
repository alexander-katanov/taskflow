//! Test-only fakes for the adapter traits: they record what was asked and run harmless
//! stand-ins (`sh -c <script>`, `true`) instead of the real programs.

use super::{ClaudeRunner, Gh, Git, Procs};
use anyhow::Result;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

/// What `FakeClaude::spawn` saw of the prepared command.
#[derive(Debug, Clone, Default)]
pub struct Spawned {
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Some(v) = set, None = removed
    pub env: HashMap<String, Option<String>>,
}

impl Spawned {
    pub fn env(&self, k: &str) -> Option<&str> {
        self.env.get(k).and_then(|v| v.as_deref())
    }
    pub fn arg_after(&self, flag: &str) -> Option<&str> {
        self.args.iter().position(|a| a == flag).and_then(|i| self.args.get(i + 1)).map(String::as_str)
    }
}

/// A claude that is `sh -c <script>`: the script prints canned stream-json lines and exits.
pub struct FakeClaude {
    script: String,
    fail_spawn: bool,
    pub spawned: RefCell<Vec<Spawned>>,
    pub detached: RefCell<Vec<(PathBuf, Vec<String>)>>,
}

impl FakeClaude {
    pub fn new(script: &str) -> Self {
        FakeClaude { script: script.into(), fail_spawn: false, spawned: RefCell::default(), detached: RefCell::default() }
    }
    /// `spawn` fails, as when `claude` is not on PATH.
    pub fn failing() -> Self {
        FakeClaude { fail_spawn: true, ..Self::new("true") }
    }
}

impl ClaudeRunner for FakeClaude {
    fn command(&self) -> Command {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&self.script).arg("fake-claude");
        c
    }

    fn spawn(&self, cmd: &mut Command) -> io::Result<Child> {
        // skip sh's own `-c <script> fake-claude`
        let args: Vec<String> = cmd.get_args().skip(3).map(|a| a.to_string_lossy().into_owned()).collect();
        let env = cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        self.spawned.borrow_mut().push(Spawned { args, cwd: cmd.get_current_dir().map(PathBuf::from), env });
        if self.fail_spawn {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file: claude"));
        }
        cmd.spawn()
    }

    fn spawn_detached(&self, exe: PathBuf, args: &[String], _err: std::fs::File) -> Result<u32> {
        self.detached.borrow_mut().push((exe, args.to_vec()));
        Ok(4242)
    }
}

/// Canned `output` per program; `spawn_with` runs `true` and records the requested program.
#[derive(Default)]
pub struct FakeProcs {
    outputs: HashMap<String, String>,
    calls: RefCell<Vec<String>>,
}

impl FakeProcs {
    pub fn with(mut self, cmd: &str, out: &str) -> Self {
        self.outputs.insert(cmd.into(), out.into());
        self
    }
    /// `"<cmd> <args…>"` for output, `"spawn <program> <args…>"` for spawn_with.
    pub fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl Procs for FakeProcs {
    fn output(&self, cmd: &str, args: &[&str]) -> Option<String> {
        self.calls.borrow_mut().push(format!("{cmd} {}", args.join(" ")));
        self.outputs.get(cmd).cloned()
    }

    fn spawn_with(&self, program: &OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<Child> {
        let mut c = Command::new("true");
        c.stdin(Stdio::null());
        configure(&mut c);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        self.calls.borrow_mut().push(format!("spawn {} {}", program.to_string_lossy(), args.join(" ")).trim_end().to_string());
        c.spawn()
    }

    fn output_with(&self, program: &OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<std::process::Output> {
        let mut c = Command::new("true");
        configure(&mut c);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        self.calls.borrow_mut().push(format!("{} {}", program.to_string_lossy(), args.join(" ")).trim_end().to_string());
        Command::new("true").output()
    }

    fn status_with(&self, program: &OsStr, configure: &mut dyn FnMut(&mut Command)) -> io::Result<std::process::ExitStatus> {
        self.output_with(program, configure).map(|o| o.status)
    }
}

/// Canned gh: `api` answers with `stdout` and exit code `code`; everything is recorded.
#[derive(Default)]
pub struct FakeGh {
    pub logged_in: bool,
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    calls: RefCell<Vec<String>>,
}

impl FakeGh {
    pub fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl Gh for FakeGh {
    fn auth_ok(&self) -> Option<bool> {
        self.calls.borrow_mut().push("auth status".into());
        Some(self.logged_in)
    }

    fn api(&self, args: &[String]) -> io::Result<Output> {
        use std::os::unix::process::ExitStatusExt;
        self.calls.borrow_mut().push(format!("api {}", args.join(" ")));
        Ok(Output {
            status: std::process::ExitStatus::from_raw(self.code << 8),
            stdout: self.stdout.clone().into_bytes(),
            stderr: self.stderr.clone().into_bytes(),
        })
    }

    fn api_with_headers(&self, args: &[String], _limit: std::time::Duration) -> Option<Vec<u8>> {
        self.calls.borrow_mut().push(format!("api -i {}", args.join(" ")));
        Some(self.stdout.clone().into_bytes())
    }

    fn release_download(&self, repo: &str, tag: &str, archive: &str, _dir: &std::path::Path) -> bool {
        self.calls.borrow_mut().push(format!("release download {tag} -R {repo} {archive}"));
        self.logged_in
    }
}

/// Canned git: answers by the joined args (`"rev-parse --verify --quiet refs/remotes/origin/main"`);
/// an arg string without an answer fails. Every call is recorded.
#[derive(Default)]
pub struct FakeGit {
    pub answers: HashMap<String, String>,
    calls: std::sync::Mutex<Vec<String>>,
}

impl FakeGit {
    pub fn with(answers: &[(&str, &str)]) -> FakeGit {
        FakeGit { answers: answers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), ..Default::default() }
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Git for FakeGit {
    fn run(&self, _dir: &std::path::Path, args: &[&str], _limit: std::time::Duration) -> Result<String> {
        let key = args.join(" ");
        self.calls.lock().unwrap().push(key.clone());
        self.answers.get(&key).cloned().ok_or_else(|| anyhow::anyhow!("git {key}: no such answer"))
    }
}
