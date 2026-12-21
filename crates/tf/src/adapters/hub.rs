//! tf-hub client over `curl` (contract: taskflow-hub/API.md). The bearer token goes only
//! through `curl -K -` (config on stdin), never argv, and never into an error message.

use super::exec::{run, Invocation, PrivateDir};
use super::sha256::sha256_file;
use anyhow::{anyhow, bail, Result};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupMeta {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub created_at: i64,
}

pub trait Hub {
    fn health(&self, url: &str) -> Result<()>;
    /// The machine name the token belongs to.
    fn whoami(&self, url: &str, token: &str) -> Result<String>;
    fn upload(&self, url: &str, token: &str, name: &str, file: &Path, sha256: &str) -> Result<BackupMeta>;
    /// Upload a debug trace blob (`POST /api/public/v1/trace/{name}`); write-only on the hub.
    fn upload_trace(&self, url: &str, token: &str, name: &str, file: &Path, sha256: &str) -> Result<BackupMeta>;
    fn list(&self, url: &str, token: &str) -> Result<Vec<BackupMeta>>;
    fn download(&self, url: &str, token: &str, name: &str, out: &Path) -> Result<()>;
}

pub struct RealHub;

fn cfg_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What one request looks like. `token` is None for the unauthenticated health route.
pub struct Req<'a> {
    pub method: &'a str,
    pub url: String,
    pub token: Option<&'a str>,
    pub headers: Vec<String>,
    pub upload: Option<&'a Path>,
    pub body_out: &'a Path,
    pub headers_out: Option<&'a Path>,
}

/// Pure: argv (no token) plus the curl config on stdin (token). Prints the HTTP status.
pub fn build(r: &Req) -> Invocation {
    let mut args: Vec<String> = ["-sS", "--max-time", "300", "-X", r.method, "-o", &r.body_out.display().to_string(), "-w", "%{http_code}"]
        .map(String::from)
        .to_vec();
    if let Some(h) = r.headers_out {
        args.push("-D".into());
        args.push(h.display().to_string());
    }
    for h in &r.headers {
        args.push("-H".into());
        args.push(h.clone());
    }
    if let Some(f) = r.upload {
        args.push("--data-binary".into());
        args.push(format!("@{}", f.display()));
    }
    args.push("-K".into());
    args.push("-".into());
    let mut cfg = format!("url = {}\n", cfg_quote(&r.url));
    if let Some(t) = r.token {
        cfg.push_str(&format!("header = {}\n", cfg_quote(&format!("Authorization: Bearer {t}"))));
    }
    Invocation { program: "curl".into(), args, stdin: cfg.into_bytes() }
}

/// Every hub route lives under the public API prefix (client keys only).
pub const API_PREFIX: &str = "/api/public/v1";

pub fn api_url(url: &str, path: &str) -> String {
    format!("{}{API_PREFIX}{path}", url.trim_end_matches('/'))
}

/// Readable error for a non-2xx answer. Uses the hub's {error,message} when present.
pub fn http_error(status: u16, body: &[u8]) -> anyhow::Error {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let field = |k: &str| parsed.as_ref().and_then(|v| v.get(k)).and_then(|v| v.as_str()).map(str::to_string);
    let hint = match status {
        401 => "key is wrong, revoked or not a client key (tfc_...); re-run tf hub login",
        403 => "this token may not do that",
        404 => "not found on the hub",
        409 => "a backup with this name already exists",
        413 => "upload too large for the hub",
        422 => "checksum mismatch, upload corrupted",
        429 => "rate limited, try again later",
        _ => "",
    };
    match (field("error"), field("message")) {
        (Some(e), Some(m)) => anyhow!("hub {status} {e}: {m}"),
        (Some(e), None) => anyhow!("hub {status} {e}"),
        _ if !hint.is_empty() => anyhow!("hub {status}: {hint}"),
        _ => anyhow!("hub answered HTTP {status}"),
    }
}

pub fn parse_meta(v: &serde_json::Value) -> Result<BackupMeta> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    match (s("name"), v.get("size").and_then(|x| x.as_u64()), s("sha256"), v.get("created_at").and_then(|x| x.as_i64())) {
        (Some(name), Some(size), Some(sha256), Some(created_at)) => Ok(BackupMeta { name, size, sha256, created_at }),
        _ => bail!("hub sent an unexpected backup record"),
    }
}

pub fn parse_list(body: &[u8]) -> Result<Vec<BackupMeta>> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| anyhow!("hub sent invalid JSON"))?;
    v.get("backups").and_then(|b| b.as_array()).ok_or_else(|| anyhow!("hub sent an unexpected list"))?.iter().map(parse_meta).collect()
}

/// Value of header `name` (case-insensitive) in a curl `-D` dump; last response wins.
pub fn header_value(dump: &str, name: &str) -> Option<String> {
    dump.lines().rev().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

/// Run one request; Ok((status, body)). Transport errors never mention the token.
fn call(r: &Req) -> Result<(u16, Vec<u8>)> {
    let inv = build(r);
    let out = run(&inv, "curl not found: install curl")?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        bail!("cannot reach hub: {}", e.trim());
    }
    let status: u16 = String::from_utf8_lossy(&out.stdout).trim().parse().map_err(|_| anyhow!("no HTTP status from curl"))?;
    Ok((status, std::fs::read(r.body_out).unwrap_or_default()))
}

fn json_get(url: &str, token: Option<&str>, path: &str) -> Result<Vec<u8>> {
    let dir = PrivateDir::new("hub")?;
    let body = dir.path().join("body");
    let r = Req { method: "GET", url: api_url(url, path), token, headers: vec![], upload: None, body_out: &body, headers_out: None };
    let (st, b) = call(&r)?;
    if !(200..300).contains(&st) {
        return Err(http_error(st, &b));
    }
    Ok(b)
}

impl Hub for RealHub {
    fn health(&self, url: &str) -> Result<()> {
        json_get(url, None, "/health").map(|_| ())
    }

    fn whoami(&self, url: &str, token: &str) -> Result<String> {
        let b = json_get(url, Some(token), "/whoami")?;
        let v: serde_json::Value = serde_json::from_slice(&b).map_err(|_| anyhow!("hub sent invalid JSON"))?;
        v.get("machine").and_then(|m| m.as_str()).map(str::to_string).ok_or_else(|| anyhow!("hub sent no machine name"))
    }

    fn upload(&self, url: &str, token: &str, name: &str, file: &Path, sha256: &str) -> Result<BackupMeta> {
        upload_kind("backup", url, token, name, file, sha256)
    }

    fn upload_trace(&self, url: &str, token: &str, name: &str, file: &Path, sha256: &str) -> Result<BackupMeta> {
        upload_kind("trace", url, token, name, file, sha256)
    }

    fn list(&self, url: &str, token: &str) -> Result<Vec<BackupMeta>> {
        parse_list(&json_get(url, Some(token), "/backup")?)
    }

    fn download(&self, url: &str, token: &str, name: &str, out: &Path) -> Result<()> {
        download_impl(url, token, name, out)
    }
}

fn upload_kind(kind: &str, url: &str, token: &str, name: &str, file: &Path, sha256: &str) -> Result<BackupMeta> {
    {
        let dir = PrivateDir::new("hub")?;
        let body = dir.path().join("body");
        let r = Req {
            method: "POST",
            url: api_url(url, &format!("/{kind}/{name}")),
            token: Some(token),
            headers: vec!["Content-Type: application/octet-stream".into(), format!("X-Content-SHA256: {sha256}")],
            upload: Some(file),
            body_out: &body,
            headers_out: None,
        };
        let (st, b) = call(&r)?;
        if st != 201 {
            return Err(http_error(st, &b));
        }
        parse_meta(&serde_json::from_slice(&b).map_err(|_| anyhow!("hub sent invalid JSON"))?)
    }
}

fn download_impl(url: &str, token: &str, name: &str, out: &Path) -> Result<()> {
    {
        let dir = PrivateDir::new("hub")?;
        let hdrs = dir.path().join("headers");
        let r = Req {
            method: "GET",
            url: api_url(url, &format!("/backup/{name}")),
            token: Some(token),
            headers: vec![],
            upload: None,
            body_out: out,
            headers_out: Some(&hdrs),
        };
        let (st, b) = call(&r)?;
        if st != 200 {
            // body_out holds the error JSON, not a backup: do not leave it behind
            let _ = std::fs::remove_file(out);
            return Err(http_error(st, &b));
        }
        let want = header_value(&std::fs::read_to_string(&hdrs).unwrap_or_default(), "X-Content-SHA256")
            .ok_or_else(|| anyhow!("hub sent no X-Content-SHA256"))?;
        let got = sha256_file(out)?;
        if !want.eq_ignore_ascii_case(&got) {
            let _ = std::fs::remove_file(out);
            bail!("download corrupted: checksum mismatch");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_only_on_stdin() {
        let body = Path::new("/t/body");
        let f = Path::new("/t/f");
        let r = Req {
            method: "POST",
            url: "https://h/api/public/v1/backup/x".into(),
            token: Some("tok-123"),
            headers: vec!["X-Content-SHA256: ab".into()],
            upload: Some(f),
            body_out: body,
            headers_out: None,
        };
        let i = build(&r);
        assert!(i.args.iter().all(|a| !a.contains("tok-123")));
        assert!(i.args.windows(2).any(|w| w == ["-K", "-"]));
        let cfg = String::from_utf8(i.stdin).unwrap();
        assert!(cfg.contains("header = \"Authorization: Bearer tok-123\""));
        assert!(cfg.contains("url = \"https://h/api/public/v1/backup/x\""));
    }

    #[test]
    fn paths_use_public_v1() {
        assert_eq!(api_url("https://h/", "/backup/x"), "https://h/api/public/v1/backup/x");
        assert_eq!(api_url("https://h", "/health"), "https://h/api/public/v1/health");
    }

    #[test]
    fn health_has_no_auth() {
        let r = Req {
            method: "GET",
            url: "https://h/api/public/v1/health".into(),
            token: None,
            headers: vec![],
            upload: None,
            body_out: Path::new("/t/b"),
            headers_out: None,
        };
        assert!(!String::from_utf8(build(&r).stdin).unwrap().contains("Authorization"));
    }

    #[test]
    fn errors_readable_without_token() {
        let e = http_error(409, br#"{"error":"conflict","message":"already exists"}"#).to_string();
        assert_eq!(e, "hub 409 conflict: already exists");
        assert!(http_error(401, b"").to_string().contains("not a client key"));
        assert!(http_error(500, b"<html>").to_string().contains("HTTP 500"));
    }

    #[test]
    fn list_and_headers() {
        let l = parse_list(br#"{"backups":[{"name":"x.tar","kind":"backup","size":5,"sha256":"aa","created_at":1700000000}]}"#).unwrap();
        assert_eq!(l, vec![BackupMeta { name: "x.tar".into(), size: 5, sha256: "aa".into(), created_at: 1700000000 }]);
        assert!(parse_list(b"{}").is_err());
        let d = "HTTP/1.1 200 OK\r\nx-content-sha256: abc\r\n\r\n";
        assert_eq!(header_value(d, "X-Content-SHA256").as_deref(), Some("abc"));
    }
}
