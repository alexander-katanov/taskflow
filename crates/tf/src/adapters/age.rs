//! `age` / `age-keygen`. The identity secret goes through a 0600 file in a 0700 temp dir,
//! removed right after use; never argv.

use super::exec::{run, Invocation, PrivateDir};
use anyhow::{bail, Result};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub trait Age {
    /// (identity secret, recipient public key)
    fn keygen(&self) -> Result<(String, String)>;
    /// The public key of an identity (identity goes on stdin).
    fn recipient_of(&self, identity: &str) -> Result<String>;
    fn encrypt(&self, recipient: &str, input: &Path, output: &Path) -> Result<()>;
    fn decrypt(&self, identity: &str, input: &Path, output: &Path) -> Result<()>;
}

const MISSING: &str = "age not found: brew install age";

pub struct RealAge;

pub fn encrypt_args(recipient: &str, input: &Path, output: &Path) -> Vec<String> {
    vec!["-r".into(), recipient.into(), "-o".into(), output.display().to_string(), input.display().to_string()]
}

pub fn decrypt_args(identity_file: &Path, input: &Path, output: &Path) -> Vec<String> {
    vec![
        "-d".into(),
        "-i".into(),
        identity_file.display().to_string(),
        "-o".into(),
        output.display().to_string(),
        input.display().to_string(),
    ]
}

/// Pull the secret and public key out of `age-keygen` output.
pub fn parse_keygen(stdout: &str, stderr: &str) -> Result<(String, String)> {
    let secret = stdout.lines().map(str::trim).find(|l| l.starts_with("AGE-SECRET-KEY-"));
    let public = stderr
        .lines()
        .chain(stdout.lines())
        .find_map(|l| l.trim().strip_prefix("Public key: ").or_else(|| l.trim().strip_prefix("# public key: ")))
        .map(str::trim);
    match (secret, public) {
        (Some(s), Some(p)) => Ok((s.to_string(), p.to_string())),
        _ => bail!("unexpected age-keygen output"),
    }
}

fn plain(program: &str, args: Vec<String>) -> Invocation {
    Invocation { program: program.into(), args, stdin: vec![] }
}

fn fail(what: &str, stderr: &[u8]) -> anyhow::Error {
    anyhow::anyhow!("{what} failed: {}", String::from_utf8_lossy(stderr).trim())
}

impl Age for RealAge {
    fn keygen(&self) -> Result<(String, String)> {
        let out = run(&plain("age-keygen", vec![]), MISSING)?;
        if !out.status.success() {
            return Err(fail("age-keygen", &out.stderr));
        }
        parse_keygen(&String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))
    }

    fn recipient_of(&self, identity: &str) -> Result<String> {
        let inv = Invocation { program: "age-keygen".into(), args: vec!["-y".into()], stdin: format!("{identity}\n").into_bytes() };
        let out = run(&inv, MISSING)?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || !s.starts_with("age1") {
            bail!("not a valid age key");
        }
        Ok(s)
    }

    fn encrypt(&self, recipient: &str, input: &Path, output: &Path) -> Result<()> {
        let out = run(&plain("age", encrypt_args(recipient, input, output)), MISSING)?;
        if !out.status.success() {
            return Err(fail("age encrypt", &out.stderr));
        }
        Ok(())
    }

    fn decrypt(&self, identity: &str, input: &Path, output: &Path) -> Result<()> {
        use std::io::Write;
        let dir = PrivateDir::new("age")?;
        let idf = dir.path().join("identity");
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&idf)?;
        f.write_all(identity.as_bytes())?;
        f.write_all(b"\n")?;
        drop(f);
        let out = run(&plain("age", decrypt_args(&idf, input, output)), MISSING);
        let _ = std::fs::remove_file(&idf);
        let out = out?;
        if !out.status.success() {
            return Err(fail("age decrypt", &out.stderr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keygen_parse() {
        let (s, p) = parse_keygen("# created: x\n# public key: age1abc\nAGE-SECRET-KEY-1XYZ\n", "").unwrap();
        assert_eq!((s.as_str(), p.as_str()), ("AGE-SECRET-KEY-1XYZ", "age1abc"));
        let (_, p) = parse_keygen("AGE-SECRET-KEY-1Q\n", "Public key: age1zzz\n").unwrap();
        assert_eq!(p, "age1zzz");
        assert!(parse_keygen("nothing", "").is_err());
    }

    #[test]
    fn identity_never_in_argv() {
        let a = decrypt_args(Path::new("/t/identity"), Path::new("/i"), Path::new("/o"));
        assert!(a.iter().all(|x| !x.contains("AGE-SECRET-KEY")));
        assert_eq!(a[1], "-i");
    }

    #[test]
    fn missing_binary_message() {
        let inv = plain("definitely-not-a-program-xyz", vec![]);
        let e = run(&inv, MISSING).unwrap_err().to_string();
        assert_eq!(e, "age not found: brew install age");
    }
}
