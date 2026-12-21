//! `tf hub login|logout|status`: the tf-hub token lives only in the keychain; the config keeps
//! `hub_url` and `machine`. Also the ask-once machine name used by `tf backup` without a hub.

use crate::adapters::hub::{Hub, RealHub};
use crate::adapters::secrets::{RealSecrets, Secrets};
use crate::stats::config_path;
use anyhow::{bail, Result};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

pub const SERVICE: &str = "taskflow-hub";

#[derive(clap::Subcommand)]
pub enum HubCmd {
    /// Store the client key (tfc_...) for a tf-hub (asked on the terminal, kept in the keychain; internal tfi_ keys are refused)
    Login {
        /// Public hub address, for example https://hub.example.com
        url: String,
    },
    /// Forget the token and the hub address
    Logout,
    /// Show the hub address, machine name and whether the token works
    Status,
}

pub fn run(cmd: &HubCmd) -> Result<()> {
    let mut out = std::io::stdout();
    match cmd {
        HubCmd::Login { url } => {
            let token = read_secret("Client key (tfc_...): ")?;
            let m = login(&RealSecrets, &RealHub, url, &token, &config_path())?;
            writeln!(out, "logged in as machine {m}")?;
        }
        HubCmd::Logout => {
            logout(&RealSecrets, &config_path())?;
            writeln!(out, "logged out")?;
        }
        HubCmd::Status => write!(out, "{}", status(&RealSecrets, &RealHub, &config_path()))?,
    }
    Ok(())
}

// ---- config.yml editing ----

/// New config text with top-level `key` set to `value` (None removes it). Other keys, comments
/// and order stay.
pub fn config_set(old: &str, key: &str, value: Option<&str>) -> String {
    let mut out = String::new();
    let mut done = false;
    for l in old.lines() {
        let top = !(l.starts_with(' ') || l.starts_with('\t') || l.trim_start().starts_with('#'));
        if top && l.split(':').next().map(str::trim) == Some(key) && l.contains(':') {
            if let (Some(v), false) = (value, done) {
                out.push_str(&format!("{key}: {v}\n"));
            }
            done = true;
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    if let (Some(v), false) = (value, done) {
        out.push_str(&format!("{key}: {v}\n"));
    }
    out
}

fn save_key(cfg: &Path, key: &str, value: Option<&str>) -> Result<()> {
    let old = std::fs::read_to_string(cfg).unwrap_or_default();
    tf_core::store::write_atomic(cfg, &config_set(&old, key, value))
}

fn cfg_get(cfg: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(cfg).ok()?;
    text.lines().find_map(|l| {
        let l = l.split('#').next().unwrap_or("");
        let (k, v) = l.split_once(':')?;
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
        (k.trim() == key && !v.is_empty()).then(|| v.to_string())
    })
}

// ---- commands, on traits ----

pub fn login(secrets: &dyn Secrets, hub: &dyn Hub, url: &str, token: &str, cfg: &Path) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(|c: char| c.is_whitespace() || c == '#' || c == '@') {
        bail!("hub address must look like https://hub.example.com");
    }
    let token = token.trim();
    if token.is_empty() {
        bail!("no token given");
    }
    if token.starts_with("tfi_") {
        bail!("this is an internal key (tfi_); tf needs a client key (tfc_). Internal keys are for hub operators and are never stored");
    }
    if !token.starts_with("tfc_") {
        bail!("not a client key: tf needs a key that starts with tfc_");
    }
    let machine = hub.whoami(url, token)?;
    secrets.set(SERVICE, token)?;
    save_key(cfg, "hub_url", Some(url))?;
    save_key(cfg, "machine", Some(&machine))?;
    Ok(machine)
}

pub fn logout(secrets: &dyn Secrets, cfg: &Path) -> Result<()> {
    secrets.delete(SERVICE)?;
    save_key(cfg, "hub_url", None)
}

pub fn status(secrets: &dyn Secrets, hub: &dyn Hub, cfg: &Path) -> String {
    let mut s = String::new();
    let Some(url) = cfg_get(cfg, "hub_url") else {
        s.push_str("hub: not logged in (tf hub login <url>)\n");
        return s;
    };
    s.push_str(&format!("hub: {url}\n"));
    s.push_str(&format!("machine: {}\n", cfg_get(cfg, "machine").unwrap_or_else(|| "(unset)".into())));
    match hub.health(&url) {
        Ok(()) => s.push_str("health: ok\n"),
        Err(e) => s.push_str(&format!("health: error: {e}\n")),
    }
    match secrets.get(SERVICE) {
        Ok(Some(t)) => match hub.whoami(&url, &t) {
            Ok(m) => s.push_str(&format!("token: ok (machine {m})\n")),
            Err(e) => s.push_str(&format!("token: error: {e}\n")),
        },
        Ok(None) => s.push_str("token: missing from keychain (tf hub login)\n"),
        Err(e) => s.push_str(&format!("token: error: {e}\n")),
    }
    s
}

// ---- machine name ----

/// Hub rules: 1 to 64 of `A-Z a-z 0-9 . _ -`, starts with a letter or digit, no `..`.
pub fn valid_machine(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !n.contains("..")
}

/// The machine name; when `machine:` is unset and we are on a terminal, ask once and save it.
/// Without a terminal it is the hostname fallback and nothing is saved.
pub fn ensure_machine_with(cfg: &Path, tty: bool, ask: &mut dyn FnMut() -> Option<String>) -> String {
    if let Some(m) = cfg_get(cfg, "machine") {
        return m;
    }
    if tty {
        for _ in 0..3 {
            match ask() {
                Some(a) if a.trim().is_empty() => break,
                Some(a) if valid_machine(a.trim()) => {
                    let _ = save_key(cfg, "machine", Some(a.trim()));
                    return a.trim().to_string();
                }
                Some(_) => continue,
                None => break,
            }
        }
    }
    crate::stats::machine()
}

pub fn ensure_machine() -> String {
    let tty = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    ensure_machine_with(&config_path(), tty, &mut || {
        eprint!("Short name for this machine (letters, digits, . _ -; Enter for hostname): ");
        let _ = std::io::stderr().flush();
        let mut l = String::new();
        std::io::stdin().lock().read_line(&mut l).ok()?;
        Some(l)
    })
}

// ---- reading the token ----

/// Read a line from the terminal without echo; from stdin as is when it is not a terminal.
fn read_secret(prompt: &str) -> Result<String> {
    let fd = 0;
    let tty = unsafe { libc::isatty(fd) } == 1;
    let mut line = String::new();
    if !tty {
        std::io::stdin().lock().read_line(&mut line)?;
        return Ok(line.trim().to_string());
    }
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
        bail!("cannot read the terminal settings");
    }
    let mut quiet = old;
    quiet.c_lflag &= !libc::ECHO;
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
    let r = std::io::stdin().lock().read_line(&mut line);
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    eprintln!();
    r?;
    Ok(line.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::fakes::{FakeHub, FakeSecrets};

    fn cfg(tag: &str, text: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("tf-hubcmd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("config.yml");
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn config_set_keeps_other_lines() {
        let old = "# my config\nfoo: 1\nmachine: old\naccounts:\n  - name: a\n";
        let n = config_set(old, "machine", Some("new"));
        assert_eq!(n, "# my config\nfoo: 1\nmachine: new\naccounts:\n  - name: a\n");
        assert_eq!(config_set(old, "machine", None), "# my config\nfoo: 1\naccounts:\n  - name: a\n");
        assert!(config_set("a: 1\n", "hub_url", Some("https://h")).ends_with("hub_url: https://h\n"));
        // nested keys of the same name are not touched
        assert_eq!(config_set("x:\n  machine: n\n", "machine", None), "x:\n  machine: n\n");
    }

    #[test]
    fn login_stores_token_only_in_keychain() {
        let p = cfg("login", "foo: 1 # keep\n");
        let sec = FakeSecrets::default();
        let hub = FakeHub { machine: "box-1".into(), ..Default::default() };
        let m = login(&sec, &hub, "https://hub.test/", "tfc_SECRET", &p).unwrap();
        assert_eq!(m, "box-1");
        assert_eq!(sec.get(SERVICE).unwrap().as_deref(), Some("tfc_SECRET"));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("tfc_SECRET"));
        assert!(text.contains("hub_url: https://hub.test\n") && text.contains("machine: box-1\n") && text.contains("foo: 1 # keep"));
        let st = status(&sec, &hub, &p);
        assert!(st.contains("health: ok") && st.contains("token: ok (machine box-1)"));
        assert!(!st.contains("tfc_SECRET"));
        logout(&sec, &p).unwrap();
        assert!(sec.get(SERVICE).unwrap().is_none());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("hub_url") && text.contains("machine: box-1"));
        assert!(status(&sec, &hub, &p).contains("not logged in"));
    }

    #[test]
    fn failed_login_changes_nothing() {
        let p = cfg("fail", "foo: 1\n");
        let sec = FakeSecrets::default();
        let hub = FakeHub { fail: Some("hub 401 unauthorized".into()), ..Default::default() };
        assert!(login(&sec, &hub, "https://h", "tfc_bad", &p).is_err());
        assert!(sec.get(SERVICE).unwrap().is_none());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "foo: 1\n");
        for bad in ["tfi_abc", "plain"] {
            assert!(login(&sec, &hub, "https://h", bad, &p).is_err());
        }
        assert!(sec.get(SERVICE).unwrap().is_none());
        assert!(login(&sec, &hub, "ftp://h", "t", &p).is_err());
    }

    #[test]
    fn machine_names() {
        assert!(valid_machine("mac-mini.1"));
        assert!(!valid_machine("-x") && !valid_machine("a..b") && !valid_machine("a b") && !valid_machine(""));
        assert!(!valid_machine(&"a".repeat(65)));
    }

    #[test]
    fn ask_once_saves_valid_name() {
        let p = cfg("ask", "foo: 1\n");
        let mut answers = vec!["bad name".to_string(), "desk".to_string()].into_iter();
        let n = ensure_machine_with(&p, true, &mut || answers.next());
        assert_eq!(n, "desk");
        assert!(std::fs::read_to_string(&p).unwrap().contains("machine: desk"));
        // already set: no question
        assert_eq!(ensure_machine_with(&p, true, &mut || panic!("asked twice")), "desk");
    }

    #[test]
    fn no_tty_does_not_ask_or_save() {
        let p = cfg("notty", "foo: 1\n");
        let _ = ensure_machine_with(&p, false, &mut || panic!("asked without tty"));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "foo: 1\n");
    }
}
