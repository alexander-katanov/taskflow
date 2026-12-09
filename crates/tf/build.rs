//! Sets TF_VERSION, the string `tf --version` prints.
//! The version lives in Cargo.toml; a tag vX.Y.Z is made from it, never the other way round.
//! Release builds (CI) pass TF_VERSION=vX.Y.Z: it must equal the Cargo.toml version (else the
//! build fails) and is printed as X.Y.Z.
//! Any other build says it is a local build, counted from the tag of the Cargo.toml version:
//!   "0.0.2 (local build, abc1234)"              on the tagged commit
//!   "0.0.2 + 3 commits (local build, abc1234)"  three commits after v0.0.2
//!   "0.0.3-dev (local build, abc1234)"          Cargo.toml version has no tag yet
//!   "…, uncommitted changes)"                   with changes not committed yet
//! Without git it is just "<Cargo.toml version> (local build)".
//! Tests: `rustc --test crates/tf/build.rs -o /tmp/tf-build-test && /tmp/tf-build-test`.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// The version of a release build: the tag's number, which must be the Cargo.toml version.
fn release_version(tf_version: &str, cargo: &str) -> Result<String, String> {
    let v = tf_version.trim();
    let v = v.strip_prefix('v').unwrap_or(v);
    if v == cargo {
        Ok(v.to_string())
    } else {
        Err(format!(
            "release tag v{v} does not match the version in Cargo.toml ({cargo}). \
             The version lives in Cargo.toml: bump it with a release PR \
             and tag from it; never tag a different number."
        ))
    }
}

/// `since_tag`: commits since the tag `v<cargo>`, None when that tag does not exist (or is not reachable).
fn format_local(cargo: &str, hash: Option<&str>, dirty: bool, since_tag: Option<u32>) -> String {
    let Some(hash) = hash else {
        return format!("{cargo} (local build)");
    };
    let base = match since_tag {
        Some(0) => cargo.to_string(),
        Some(1) => format!("{cargo} + 1 commit"),
        Some(n) => format!("{cargo} + {n} commits"),
        None => format!("{cargo}-dev"),
    };
    let dirty = if dirty { ", uncommitted changes" } else { "" };
    format!("{base} (local build, {hash}{dirty})")
}

fn main() {
    println!("cargo:rerun-if-env-changed=TF_VERSION");
    let cargo = std::env::var("CARGO_PKG_VERSION").unwrap();
    if let Some(v) = std::env::var("TF_VERSION").ok().filter(|v| !v.trim().is_empty()) {
        match release_version(&v, &cargo) {
            Ok(v) => println!("cargo:rustc-env=TF_VERSION={v}"),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    // Rebuild when sources change (for --dirty) or when HEAD / tags move.
    println!("cargo:rerun-if-changed=src");
    if let (Some(git_dir), Some(common)) = (
        git(&["rev-parse", "--absolute-git-dir"]),
        git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
    ) {
        let mut watch = vec![
            Path::new(&git_dir).join("HEAD"),
            Path::new(&common).join("packed-refs"),
            Path::new(&common).join("refs/tags"),
        ];
        if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
            watch.push(Path::new(&common).join(r));
        }
        for p in watch.iter().filter(|p| p.exists()) {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }

    let hash = git(&["rev-parse", "--short", "HEAD"]);
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some();
    let tag = format!("refs/tags/v{cargo}");
    // Commits since the tag; None if the tag is missing or not an ancestor of HEAD.
    let since_tag = git(&["rev-parse", "-q", "--verify", &format!("{tag}^{{commit}}")])
        .and_then(|_| git(&["rev-list", "--count", &format!("{tag}..HEAD")]))
        .and_then(|n| n.parse::<u32>().ok());
    println!("cargo:rustc-env=TF_VERSION={}", format_local(&cargo, hash.as_deref(), dirty, since_tag));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_commit() {
        assert_eq!(format_local("0.0.2", Some("abc1234"), false, Some(0)), "0.0.2 (local build, abc1234)");
    }

    #[test]
    fn commits_after_tag() {
        assert_eq!(format_local("0.0.2", Some("abc1234"), false, Some(3)), "0.0.2 + 3 commits (local build, abc1234)");
        assert_eq!(format_local("0.0.2", Some("abc1234"), false, Some(1)), "0.0.2 + 1 commit (local build, abc1234)");
    }

    #[test]
    fn untagged_cargo_version() {
        assert_eq!(format_local("0.0.3", Some("abc1234"), false, None), "0.0.3-dev (local build, abc1234)");
    }

    #[test]
    fn dirty() {
        assert_eq!(
            format_local("0.0.2", Some("abc1234"), true, Some(0)),
            "0.0.2 (local build, abc1234, uncommitted changes)"
        );
    }

    #[test]
    fn no_git() {
        assert_eq!(format_local("0.0.2", None, false, None), "0.0.2 (local build)");
    }

    #[test]
    fn release_matches() {
        assert_eq!(release_version("v0.0.2", "0.0.2").unwrap(), "0.0.2");
        assert_eq!(release_version("0.0.2", "0.0.2").unwrap(), "0.0.2");
    }

    #[test]
    fn release_mismatch_fails_clearly() {
        let e = release_version("v0.0.3", "0.0.2").unwrap_err();
        assert!(e.contains("v0.0.3") && e.contains("Cargo.toml (0.0.2)"), "{}", e);
    }
}
