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

/// In-memory keychain.
#[derive(Default)]
pub struct FakeSecrets {
    pub map: RefCell<HashMap<String, String>>,
}

impl super::secrets::Secrets for FakeSecrets {
    fn get(&self, service: &str) -> Result<Option<String>> {
        Ok(self.map.borrow().get(service).cloned())
    }
    fn set(&self, service: &str, value: &str) -> Result<()> {
        self.map.borrow_mut().insert(service.into(), value.into());
        Ok(())
    }
    fn delete(&self, service: &str) -> Result<()> {
        self.map.borrow_mut().remove(service);
        Ok(())
    }
}

/// "Encryption" that copies the file; records recipients and identities used.
#[derive(Default)]
pub struct FakeAge {
    pub calls: RefCell<Vec<String>>,
}

impl super::age::Age for FakeAge {
    fn keygen(&self) -> Result<(String, String)> {
        Ok(("AGE-SECRET-KEY-FAKE".into(), "age1fake".into()))
    }
    fn recipient_of(&self, identity: &str) -> Result<String> {
        if identity.starts_with("AGE-SECRET-KEY-") {
            Ok("age1fake".into())
        } else {
            Err(anyhow::anyhow!("not a valid age key"))
        }
    }
    fn encrypt(&self, recipient: &str, input: &std::path::Path, output: &std::path::Path) -> Result<()> {
        self.calls.borrow_mut().push(format!("encrypt {recipient}"));
        std::fs::copy(input, output)?;
        Ok(())
    }
    fn decrypt(&self, identity: &str, input: &std::path::Path, output: &std::path::Path) -> Result<()> {
        self.calls.borrow_mut().push(format!("decrypt {identity}"));
        std::fs::copy(input, output)?;
        Ok(())
    }
}

/// Records tar calls; `create` writes the joined file list as the "archive".
#[derive(Default)]
pub struct FakeTar {
    pub calls: RefCell<Vec<String>>,
}

impl super::tar::Tar for FakeTar {
    fn create(&self, _home: &std::path::Path, files: &[String], out: &std::path::Path) -> Result<()> {
        self.calls.borrow_mut().push(format!("create {}", files.join(",")));
        std::fs::write(out, files.join("\n"))?;
        Ok(())
    }
    fn extract(&self, _archive: &std::path::Path, dest: &std::path::Path) -> Result<()> {
        self.calls.borrow_mut().push(format!("extract {}", dest.display()));
        Ok(())
    }
}

/// Canned hub: uploads are stored by name; `fail` makes every call return that error.
#[derive(Default)]
pub struct FakeHub {
    pub machine: String,
    pub fail: Option<String>,
    pub stored: RefCell<Vec<(super::hub::BackupMeta, Vec<u8>)>>,
    pub traces: RefCell<Vec<(super::hub::BackupMeta, Vec<u8>)>>,
}

impl FakeHub {
    fn check(&self) -> Result<()> {
        match &self.fail {
            Some(m) => Err(anyhow::anyhow!("{m}")),
            None => Ok(()),
        }
    }
}

impl super::hub::Hub for FakeHub {
    fn health(&self, _url: &str) -> Result<()> {
        self.check()
    }
    fn whoami(&self, _url: &str, _token: &str) -> Result<String> {
        self.check()?;
        Ok(self.machine.clone())
    }
    fn upload(&self, _u: &str, _t: &str, name: &str, file: &std::path::Path, sha256: &str) -> Result<super::hub::BackupMeta> {
        self.check()?;
        let bytes = std::fs::read(file)?;
        let meta = super::hub::BackupMeta { name: name.into(), size: bytes.len() as u64, sha256: sha256.into(), created_at: 0 };
        self.stored.borrow_mut().push((meta.clone(), bytes));
        Ok(meta)
    }
    fn upload_trace(&self, _u: &str, _t: &str, name: &str, file: &std::path::Path, sha256: &str) -> Result<super::hub::BackupMeta> {
        self.check()?;
        let bytes = std::fs::read(file)?;
        let meta = super::hub::BackupMeta { name: name.into(), size: bytes.len() as u64, sha256: sha256.into(), created_at: 0 };
        self.traces.borrow_mut().push((meta.clone(), bytes));
        Ok(meta)
    }
    fn list(&self, _u: &str, _t: &str) -> Result<Vec<super::hub::BackupMeta>> {
        self.check()?;
        Ok(self.stored.borrow().iter().map(|(m, _)| m.clone()).collect())
    }
    fn download(&self, _u: &str, _t: &str, name: &str, out: &std::path::Path) -> Result<()> {
        self.check()?;
        let s = self.stored.borrow();
        let (_, b) = s.iter().find(|(m, _)| m.name == name).ok_or_else(|| anyhow::anyhow!("hub 404 not_found"))?;
        std::fs::write(out, b)?;
        Ok(())
    }
}
