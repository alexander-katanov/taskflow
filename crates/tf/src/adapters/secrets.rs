//! OS keychain: macOS `security`, Linux `secret-tool`. No plaintext fallback.
//! Secret values travel on stdin only, never in argv.
#![cfg_attr(feature = "e2e-file-secrets", allow(dead_code, unused_imports))]

use super::exec::{on_path, run, Invocation};
use anyhow::{bail, Result};

pub trait Secrets {
    fn get(&self, service: &str) -> Result<Option<String>>;
    fn set(&self, service: &str, value: &str) -> Result<()>;
    fn delete(&self, service: &str) -> Result<()>;
}

const ACCOUNT: &str = "taskflow";
const NO_KEYCHAIN: &str = "no keychain: install libsecret-tools (secret-tool)";

pub struct RealSecrets;

fn mac() -> bool {
    cfg!(target_os = "macos")
}

/// Quote for the `security -i` command language (double quotes, backslash escapes).
fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn set_invocation(mac: bool, service: &str, value: &str) -> Invocation {
    if mac {
        Invocation {
            program: "security".into(),
            args: vec!["-i".into()],
            stdin: format!("add-generic-password -U -s {} -a {ACCOUNT} -w {}\n", q(service), q(value)).into_bytes(),
        }
    } else {
        Invocation {
            program: "secret-tool".into(),
            args: ["store", "--label", service, "service", service, "account", ACCOUNT].map(String::from).to_vec(),
            stdin: value.as_bytes().to_vec(),
        }
    }
}

pub fn get_invocation(mac: bool, service: &str) -> Invocation {
    let (program, args): (&str, Vec<&str>) = if mac {
        ("security", vec!["find-generic-password", "-w", "-s", service, "-a", ACCOUNT])
    } else {
        ("secret-tool", vec!["lookup", "service", service, "account", ACCOUNT])
    };
    Invocation { program: program.into(), args: args.into_iter().map(String::from).collect(), stdin: vec![] }
}

pub fn delete_invocation(mac: bool, service: &str) -> Invocation {
    let (program, args): (&str, Vec<&str>) = if mac {
        ("security", vec!["delete-generic-password", "-s", service, "-a", ACCOUNT])
    } else {
        ("secret-tool", vec!["clear", "service", service, "account", ACCOUNT])
    };
    Invocation { program: program.into(), args: args.into_iter().map(String::from).collect(), stdin: vec![] }
}

fn check_tool() -> Result<()> {
    if !mac() && !on_path("secret-tool") {
        bail!("{NO_KEYCHAIN}");
    }
    Ok(())
}

/// Test-only backend (feature `e2e-file-secrets`): one 0600 file per service in `$TASKFLOW_HOME/e2e-secrets`.
#[cfg(feature = "e2e-file-secrets")]
mod file_backend {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    fn path(service: &str) -> Result<std::path::PathBuf> {
        let Ok(home) = std::env::var("TASKFLOW_HOME") else { bail!("e2e-file-secrets needs TASKFLOW_HOME") };
        Ok(std::path::PathBuf::from(home).join("e2e-secrets").join(service))
    }

    impl Secrets for RealSecrets {
        fn get(&self, service: &str) -> Result<Option<String>> {
            Ok(std::fs::read_to_string(path(service)?).ok().map(|s| s.trim_end_matches('\n').to_string()).filter(|s| !s.is_empty()))
        }
        fn set(&self, service: &str, value: &str) -> Result<()> {
            use std::io::Write;
            let p = path(service)?;
            std::fs::create_dir_all(p.parent().unwrap())?;
            let _ = std::fs::remove_file(&p);
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(value.as_bytes())?;
            Ok(())
        }
        fn delete(&self, service: &str) -> Result<()> {
            let _ = std::fs::remove_file(path(service)?);
            Ok(())
        }
    }
}

#[cfg(not(feature = "e2e-file-secrets"))]
impl Secrets for RealSecrets {
    fn get(&self, service: &str) -> Result<Option<String>> {
        check_tool()?;
        let out = run(&get_invocation(mac(), service), NO_KEYCHAIN)?;
        if !out.status.success() {
            return Ok(None);
        }
        let s = String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string();
        Ok(if s.is_empty() { None } else { Some(s) })
    }

    fn set(&self, service: &str, value: &str) -> Result<()> {
        check_tool()?;
        let out = run(&set_invocation(mac(), service, value), NO_KEYCHAIN)?;
        // `security -i` reports errors on stderr; its exit code can be 0.
        let err = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() || err.contains("security:") {
            bail!("keychain write failed: {}", err.replace(value, "***").trim());
        }
        Ok(())
    }

    fn delete(&self, service: &str) -> Result<()> {
        check_tool()?;
        run(&delete_invocation(mac(), service), NO_KEYCHAIN)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_only_on_stdin() {
        for m in [true, false] {
            let i = set_invocation(m, "svc", "s3cret");
            assert!(i.args.iter().all(|a| !a.contains("s3cret")));
            assert!(String::from_utf8(i.stdin).unwrap().contains("s3cret"));
        }
        let i = set_invocation(true, "svc", "a\"b");
        assert!(String::from_utf8(i.stdin).unwrap().contains(r#"-w "a\"b""#));
    }

    #[test]
    fn get_has_no_stdin() {
        assert!(get_invocation(true, "svc").args.contains(&"-w".to_string()));
        assert_eq!(get_invocation(false, "svc").args[0], "lookup");
        assert_eq!(delete_invocation(false, "svc").args[0], "clear");
    }
}
