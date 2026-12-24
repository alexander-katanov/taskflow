//! Several Claude accounts: the list and strategy from `<home>/config.yml`, the picker and the env.
//!
//! ```yaml
//! account_strategy: first   # first | others | even
//! accounts:
//!   - name: main
//!     config_dir: ~/.claude   # or empty: CLAUDE_CONFIG_DIR stays unset
//!     chrome: true
//!   - name: second
//!     config_dir: ~/.claude-2
//! ```
//! No list or one entry: nothing changes from before.
#![allow(dead_code)]

pub use tf_core::accounts::{parse, pick, pick_resume, write_text, Account, Pick, Strategy};

use crate::adapters::Procs;
use std::collections::HashSet;
use std::process::Command;

/// Load from `<home>/config.yml`; missing file means no accounts.
pub fn load() -> (Vec<Account>, Strategy) {
    std::fs::read_to_string(crate::stats::config_path()).map(|t| parse(&t)).unwrap_or_default()
}

pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// `CLAUDE_CONFIG_DIR` for the account (None = leave it unset).
pub fn env_dir(a: &Account) -> Option<String> {
    a.env_dir(&home_dir())
}

fn default_abs() -> Option<String> {
    tf_core::accounts::default_abs(&home_dir())
}

/// The token of a token account, read from the macOS Keychain through `procs`. None for a
/// config-dir account. Errors name the service, never the token.
pub fn read_token(a: &Account, procs: &dyn Procs) -> anyhow::Result<Option<String>> {
    if !a.is_token() {
        return Ok(None);
    }
    let Some(svc) = a.keychain_service() else {
        anyhow::bail!("account '{}': token must look like keychain:<service name>", a.name);
    };
    match procs.output("security", &["find-generic-password", "-w", "-s", svc]).map(|o| o.trim().to_string()) {
        Some(t) if !t.is_empty() => Ok(Some(t)),
        _ => anyhow::bail!("account '{}': no token in the keychain entry '{svc}' (security find-generic-password -s {svc})", a.name),
    }
}

/// Put the account into the command env: unset for the default dir, set otherwise. A token
/// account also gets `CLAUDE_CODE_OAUTH_TOKEN` (this command only).
pub fn apply_env(cmd: &mut Command, a: &Account, procs: &dyn Procs) -> anyhow::Result<()> {
    let token = read_token(a, procs)?;
    match env_dir(a) {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    match token {
        Some(t) => cmd.env("CLAUDE_CODE_OAUTH_TOKEN", t),
        // a config-dir account must not inherit a token from the parent env (it would turn Chrome off)
        None => cmd.env_remove("CLAUDE_CODE_OAUTH_TOKEN"),
    };
    Ok(())
}

/// Is the session file `<sid>.jsonl` under `<config_dir>/projects/*/` of this account?
pub fn session_visible(a: &Account, sid: &str) -> bool {
    let dir = env_dir(a).or_else(|| std::env::var("HOME").ok().map(|h| format!("{}/.claude", h.trim_end_matches('/'))));
    let Some(dir) = dir else { return false };
    let Ok(rd) = std::fs::read_dir(std::path::Path::new(&dir).join("projects")) else { return false };
    rd.flatten().any(|e| e.path().join(format!("{sid}.jsonl")).is_file())
}

/// Indexes of the accounts whose limit holds now.
pub fn limited_set(accs: &[Account]) -> HashSet<usize> {
    accs.iter().enumerate().filter(|(_, a)| crate::limit::active_for(&a.name).is_some()).map(|(i, _)| i).collect()
}

/// Round-robin counter for `even`, kept in `<home>/account_rr`.
pub fn next_rr() -> usize {
    let p = tf_core::store::home().join("account_rr");
    let n = std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(0);
    let _ = std::fs::write(&p, (n + 1).to_string());
    n
}

/// Why a lead cannot start now because of limits; None when it can. With 0/1 accounts this is the
/// old account-wide message. With several: only when no allowed account is free.
pub fn wait_reason(need_chrome: bool) -> Option<String> {
    let (accs, strat) = load();
    if accs.len() <= 1 {
        return crate::limit::reason();
    }
    let lim = limited_set(&accs);
    if pick(strat, &accs, &lim, need_chrome, 0) != Pick::Wait {
        return None;
    }
    let until = accs
        .iter()
        .enumerate()
        .filter(|(i, a)| lim.contains(i) && (!need_chrome || a.can_chrome()))
        .filter_map(|(_, a)| crate::limit::active_for(&a.name))
        .map(|l| l.until)
        .min()?;
    Some(format!("usage limit until {}", crate::limit::clock(until)))
}

/// Is any account limited (the single-account `limit::active().is_some()`)?
pub fn any_limited() -> bool {
    let (accs, _) = load();
    if accs.len() <= 1 {
        return crate::limit::active().is_some();
    }
    !limited_set(&accs).is_empty()
}

fn projects_dir(a: &Account) -> std::path::PathBuf {
    let dir = env_dir(a).or_else(default_abs).unwrap_or_default();
    let p = std::path::Path::new(&dir).join("projects");
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// Warnings when `<config_dir>/projects` is not the same folder for all accounts
/// (a session cannot continue on another account then). Empty with fewer than 2 accounts.
pub fn projects_warnings(accs: &[Account]) -> Vec<String> {
    if accs.len() < 2 {
        return vec![];
    }
    let first = projects_dir(&accs[0]);
    accs[1..]
        .iter()
        .filter(|a| projects_dir(a) != first)
        .map(|a| {
            format!(
                "account '{}': {}/projects is not the same folder as for '{}' ({}); sessions cannot continue across them. Fix: ln -s {} {}/projects",
                a.name,
                a.config_dir,
                accs[0].name,
                first.display(),
                first.display(),
                a.config_dir
            )
        })
        .collect()
}

/// Problems of token accounts: chrome: true on one, a bad `token:` value, a missing keychain entry.
/// The token itself is read only to see that it is not empty; it is never printed.
pub fn token_warnings(accs: &[Account], procs: &dyn Procs) -> Vec<String> {
    let mut w = vec![];
    for a in accs.iter().filter(|a| a.is_token()) {
        if a.chrome {
            w.push(format!("ERROR account '{}': chrome: true on a token account; tokens have no Claude in Chrome (remove it)", a.name));
        }
        if let Err(e) = read_token(a, procs) {
            w.push(format!("ERROR {e}"));
        }
    }
    w
}

/// `tf doctor`: print the findings; returns true when all is fine.
pub fn doctor() -> bool {
    let (accs, strat) = load();
    println!("accounts: {} (strategy {})", accs.len(), strat.name());
    let mut w = projects_warnings(&accs);
    w.extend(token_warnings(&accs, &crate::adapters::RealProcs));
    for l in &w {
        if l.starts_with("ERROR") {
            println!("{l}");
        } else {
            println!("WARN {l}");
        }
    }
    if w.is_empty() {
        println!("ok");
    }
    w.is_empty()
}

pub const HELP: &str = "\
tf help accounts: use several Claude accounts

tf spreads runs over several Claude accounts to get more limit. Each account is a
claude config dir with a full login, or a token account (`claude setup-token`).
Token accounts have no Claude in Chrome and no claude.ai connectors, so they never
take `needs: chrome` tasks. Do not use API keys.

For an agent: do the steps in order; run the check after each. STOP at step 2 and
ask the human to run the login (it opens a browser).

1. Create the config dir and share the session folder (tf does not do this):
     mkdir -p ~/.claude-2 && ln -s ~/.claude/projects ~/.claude-2/projects
   Check: readlink ~/.claude-2/projects   (must print the ~/.claude/projects path)
   Every account's <config_dir>/projects must be the same folder, so a session can
   continue on another account. `tf doctor` warns when it is not.

2. HUMAN STEP, agent must stop and ask: log in with the full login:
     CLAUDE_CONFIG_DIR=~/.claude-2 claude auth login
   Check: CLAUDE_CONFIG_DIR=~/.claude-2 claude auth status

3. Add the accounts to <home>/config.yml (keep other keys):
     accounts:
       - name: main
         config_dir: ~/.claude
         chrome: true
       - name: second
         config_dir: ~/.claude-2
     account_strategy: first
   chrome: true only for the account the Claude in Chrome extension is signed in
   to (same organization as /status shows). The first account is the main session.
   Check: tf doctor

Token account (more limit without a second full login). HUMAN STEP: run
`claude setup-token`, then store the printed token in the macOS Keychain:
     security add-generic-password -a $USER -s tf-claude-tok -w '<token>'
Check: security find-generic-password -w -s tf-claude-tok >/dev/null && echo ok
Config entry (config_dir is optional; chrome must stay off):
       - name: tok
         token: keychain:tf-claude-tok
tf reads the token at spawn and sets CLAUDE_CODE_OAUTH_TOKEN for that claude only.
`tf doctor` checks the keychain entry (without printing it) and rejects chrome: true.

account_strategy (also editable in the TUI settings):
  first   first account while it has limit left, then the next free one
  others  2nd, 3rd, ... while any has limit left; the first only when all are limited
  even    round-robin over accounts that are not limited

Browser tasks: a card with `needs: chrome` in its front matter, or `needs: chrome` in
PROJECT.md (default for every task of the project), runs only on accounts with
chrome: true and waits if all of those are limited.

Account managers (a `cca`-style tool) can prepare the dirs instead of steps 1-2.
With one account or none, nothing changes.
";

/// Saves `accounts` and `account_strategy` into `<home>/config.yml`; every other key stays.
pub fn save(accs: &[Account], strat: Strategy) -> anyhow::Result<()> {
    let p = crate::stats::config_path();
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    tf_core::store::write_private(&p, write_text(&old, accs, strat).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::fakes::FakeProcs;

    #[test]
    fn projects_warning_when_folders_differ() {
        let t = std::env::temp_dir().join(format!("tf-acc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (a, b, c) = (t.join("a"), t.join("b"), t.join("c"));
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(a.join("projects")).unwrap();
        std::fs::create_dir_all(c.join("projects")).unwrap();
        std::os::unix::fs::symlink(a.join("projects"), b.join("projects")).unwrap();
        let mk = |n: &str, d: &std::path::Path| Account { name: n.into(), config_dir: d.display().to_string(), ..Default::default() };
        let ok = [mk("a", &a), mk("b", &b)];
        assert!(projects_warnings(&ok).is_empty());
        let bad = [mk("a", &a), mk("b", &b), mk("c", &c)];
        let w = projects_warnings(&bad);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("'c'"));
        assert!(projects_warnings(&bad[..1]).is_empty());
        let _ = std::fs::remove_dir_all(&t);
    }

    fn acc(n: &str, dir: &str, chrome: bool) -> Account {
        Account { name: n.into(), config_dir: dir.into(), chrome, ..Default::default() }
    }

    #[test]
    fn default_dir_leaves_env_unset() {
        let mut c = Command::new("true");
        c.env("CLAUDE_CONFIG_DIR", "/x");
        apply_env(&mut c, &acc("a", "~/.claude", false), &FakeProcs::default()).unwrap();
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_none()));
        let mut c = Command::new("true");
        apply_env(&mut c, &acc("a", "", false), &FakeProcs::default()).unwrap();
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_none()));
        let mut c = Command::new("true");
        apply_env(&mut c, &acc("b", "/opt/c2", false), &FakeProcs::default()).unwrap();
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_some_and(|v| v == "/opt/c2")));
    }

    fn tok(chrome: bool) -> Account {
        Account { name: "tok".into(), token: "keychain:svc-t".into(), chrome, ..Default::default() }
    }

    #[test]
    fn token_account_gets_the_token_env_only_on_its_command() {
        let procs = FakeProcs::default().with("security", "sekret-value\n");
        let mut c = Command::new("true");
        apply_env(&mut c, &tok(false), &procs).unwrap();
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CODE_OAUTH_TOKEN" && v.is_some_and(|v| v == "sekret-value")));
        assert_eq!(procs.calls(), vec!["security find-generic-password -w -s svc-t".to_string()]);
        let mut other = Command::new("true");
        apply_env(&mut other, &acc("a", "/opt/c2", false), &procs).unwrap();
        assert!(!other.get_envs().any(|(k, v)| k == "CLAUDE_CODE_OAUTH_TOKEN" && v.is_some()));
        let mut inh = Command::new("true");
        inh.env("CLAUDE_CODE_OAUTH_TOKEN", "inherited");
        apply_env(&mut inh, &acc("a", "/opt/c2", false), &procs).unwrap();
        assert!(inh.get_envs().any(|(k, v)| k == "CLAUDE_CODE_OAUTH_TOKEN" && v.is_none()));
        assert_eq!(procs.calls().len(), 1, "config-dir account must not touch the keychain");
    }

    #[test]
    fn missing_token_error_and_doctor_never_show_the_token() {
        let e = read_token(&tok(false), &FakeProcs::default()).unwrap_err().to_string();
        assert!(e.contains("svc-t") && !e.contains("sekret"));
        let procs = FakeProcs::default().with("security", "sekret-value");
        let w = token_warnings(&[tok(true)], &procs);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("chrome: true") && !w[0].contains("sekret"));
        assert!(token_warnings(&[tok(false)], &procs).is_empty());
        assert_eq!(token_warnings(&[tok(false)], &FakeProcs::default()).len(), 1);
    }
}
