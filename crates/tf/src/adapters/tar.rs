//! `tar`: pack a list of files under a home dir, unpack an archive.

use super::exec::{run, Invocation};
use anyhow::{bail, Result};
use std::path::Path;

pub trait Tar {
    fn create(&self, home: &Path, files: &[String], out: &Path) -> Result<()>;
    fn extract(&self, archive: &Path, dest: &Path) -> Result<()>;
}

pub struct RealTar;

/// File list goes on stdin (`-T -`), one relative path per line.
pub fn create_invocation(home: &Path, files: &[String], out: &Path) -> Invocation {
    let mut stdin = files.join("\n").into_bytes();
    stdin.push(b'\n');
    Invocation {
        program: "tar".into(),
        args: ["-czf", &out.display().to_string(), "-C", &home.display().to_string(), "-T", "-"].map(String::from).to_vec(),
        stdin,
    }
}

pub fn extract_invocation(archive: &Path, dest: &Path) -> Invocation {
    Invocation {
        program: "tar".into(),
        args: ["-xzf", &archive.display().to_string(), "-C", &dest.display().to_string()].map(String::from).to_vec(),
        stdin: vec![],
    }
}

fn exec(inv: Invocation, what: &str) -> Result<()> {
    let out = run(&inv, "tar not found")?;
    if !out.status.success() {
        bail!("{what} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

impl Tar for RealTar {
    fn create(&self, home: &Path, files: &[String], out: &Path) -> Result<()> {
        exec(create_invocation(home, files, out), "tar create")
    }
    fn extract(&self, archive: &Path, dest: &Path) -> Result<()> {
        exec(extract_invocation(archive, dest), "tar extract")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_on_stdin() {
        let i = create_invocation(Path::new("/h"), &["a/b".into(), "c".into()], Path::new("/o.tgz"));
        assert_eq!(i.stdin, b"a/b\nc\n");
        assert!(i.args.ends_with(&["-T".into(), "-".into()]));
    }

    #[test]
    fn roundtrip() {
        let d = super::super::exec::PrivateDir::new("tartest").unwrap();
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join("x")).unwrap();
        std::fs::write(home.join("x/f.txt"), "hi").unwrap();
        let arc = d.path().join("a.tar.gz");
        RealTar.create(&home, &["x/f.txt".into()], &arc).unwrap();
        let dest = d.path().join("dest");
        std::fs::create_dir(&dest).unwrap();
        RealTar.extract(&arc, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("x/f.txt")).unwrap(), "hi");
    }
}
