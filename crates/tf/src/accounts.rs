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

use std::collections::HashSet;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Account {
    pub name: String,
    pub config_dir: String,
    pub chrome: bool,
}

impl Account {
    /// The default dir (`~/.claude` or empty): `CLAUDE_CONFIG_DIR` must stay unset.
    pub fn is_default_dir(&self) -> bool {
        let d = self.config_dir.trim().trim_end_matches('/');
        d.is_empty() || d == "~/.claude" || d == "$HOME/.claude" || default_abs().is_some_and(|a| a == d)
    }

    /// `config_dir` with `~` expanded; None for the default dir.
    pub fn env_dir(&self) -> Option<String> {
        if self.is_default_dir() {
            return None;
        }
        let d = self.config_dir.trim();
        let home = std::env::var("HOME").unwrap_or_default();
        Some(match d.strip_prefix("~/") {
            Some(rest) if !home.is_empty() => format!("{}/{}", home.trim_end_matches('/'), rest),
            _ => d.to_string(),
        })
    }
}

fn default_abs() -> Option<String> {
    let h = std::env::var("HOME").ok()?;
    Some(format!("{}/.claude", h.trim_end_matches('/')))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    #[default]
    First,
    Others,
    Even,
}

impl Strategy {
    pub fn parse(s: &str) -> Strategy {
        match s.trim().to_ascii_lowercase().as_str() {
            "others" => Strategy::Others,
            "even" => Strategy::Even,
            _ => Strategy::First,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Strategy::First => "first",
            Strategy::Others => "others",
            Strategy::Even => "even",
        }
    }
}

fn unq(v: &str) -> String {
    v.split(" #").next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// Accounts and strategy from the text of config.yml.
pub fn parse(text: &str) -> (Vec<Account>, Strategy) {
    let mut accs: Vec<Account> = Vec::new();
    let mut strat = Strategy::First;
    let mut in_list = false;
    for raw in text.lines() {
        let l = raw.trim_end();
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        // a list item may sit at the key's own indent ("accounts:\n- name: a")
        let indented = l.starts_with(' ') || l.starts_with('\t') || (in_list && (l == "-" || l.starts_with("- ")));
        if !indented {
            in_list = false;
            if let Some((k, v)) = l.split_once(':') {
                match k.trim() {
                    "accounts" => in_list = true,
                    "account_strategy" => strat = Strategy::parse(&unq(v)),
                    _ => {}
                }
            }
            continue;
        }
        if !in_list {
            continue;
        }
        let mut t = l.trim_start();
        if let Some(rest) = t.strip_prefix('-') {
            accs.push(Account::default());
            t = rest.trim_start();
        }
        if let (Some((k, v)), Some(a)) = (t.split_once(':'), accs.last_mut()) {
            let v = unq(v);
            match k.trim() {
                "name" => a.name = v,
                "config_dir" => a.config_dir = v,
                "chrome" => a.chrome = matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on"),
                _ => {}
            }
        }
    }
    for (i, a) in accs.iter_mut().enumerate() {
        if a.name.is_empty() {
            a.name = if a.config_dir.is_empty() { format!("account-{}", i + 1) } else { a.config_dir.clone() };
        }
    }
    (accs, strat)
}

/// Load from `<home>/config.yml`; missing file means no accounts.
pub fn load() -> (Vec<Account>, Strategy) {
    std::fs::read_to_string(crate::stats::config_path()).map(|t| parse(&t)).unwrap_or_default()
}

/// New config.yml text with `accounts` and `account_strategy` replaced; all other keys, comments
/// and order stay as they are.
pub fn write_text(old: &str, accs: &[Account], strat: Strategy) -> String {
    let mut out = String::new();
    let mut skipping = false;
    // blank / comment lines seen while skipping the list: dropped only if more list follows
    let mut held: Vec<&str> = Vec::new();
    for l in old.lines() {
        let item = l == "-" || l.starts_with("- ");
        let blank = l.trim().is_empty() || l.trim_start().starts_with('#');
        let top = !(l.starts_with(' ') || l.starts_with('\t') || blank || (skipping && item));
        if top {
            skipping = false;
            for h in held.drain(..) {
                out.push_str(h);
                out.push('\n');
            }
            let key = l.split(':').next().unwrap_or("").trim();
            if key == "accounts" {
                skipping = true;
                continue;
            }
            if key == "account_strategy" {
                continue;
            }
        } else if skipping {
            if blank && !l.starts_with(' ') && !l.starts_with('\t') {
                held.push(l);
            } else {
                held.clear();
            }
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    for h in held.drain(..) {
        out.push_str(h);
        out.push('\n');
    }
    if !accs.is_empty() {
        out.push_str(&format!("account_strategy: {}\naccounts:\n", strat.name()));
        for a in accs {
            out.push_str(&format!("  - name: {}\n    config_dir: {}\n    chrome: {}\n", a.name, a.config_dir, a.chrome));
        }
    }
    out
}

/// Put the account into the command env: unset for the default dir, set otherwise.
pub fn apply_env(cmd: &mut Command, a: &Account) {
    match a.env_dir() {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Index into the accounts list.
    Use(usize),
    /// No allowed account is free.
    Wait,
}

/// Choose the account for a new run. `limited` holds indexes of limited accounts; `rr` is the
/// round-robin counter (`even`). Needing chrome restricts to chrome accounts. With 0 or 1
/// accounts the only one is used (index 0) regardless of limits, as before.
pub fn pick(strat: Strategy, accs: &[Account], limited: &HashSet<usize>, need_chrome: bool, rr: usize) -> Pick {
    if accs.len() <= 1 && !need_chrome {
        return if accs.is_empty() { Pick::Use(0) } else { free_or_wait(accs, limited, &[0], false) };
    }
    let ok = |i: &usize| !limited.contains(i) && (!need_chrome || accs[*i].chrome);
    let all: Vec<usize> = (0..accs.len()).filter(|i| !need_chrome || accs[*i].chrome).collect();
    let chosen = match strat {
        Strategy::First => all.iter().copied().find(ok),
        Strategy::Others => {
            let first = (0..accs.len()).next();
            let others: Vec<usize> = all.iter().copied().filter(|i| Some(*i) != first).collect();
            others.iter().copied().find(ok).or_else(|| all.iter().copied().filter(|i| Some(*i) == first).find(ok))
        }
        Strategy::Even => {
            let free: Vec<usize> = all.iter().copied().filter(ok).collect();
            if free.is_empty() { None } else { Some(free[rr % free.len()]) }
        }
    };
    chosen.map_or(Pick::Wait, Pick::Use)
}

fn free_or_wait(_a: &[Account], limited: &HashSet<usize>, idx: &[usize], _c: bool) -> Pick {
    match idx.iter().find(|i| !limited.contains(i)) {
        Some(i) => Pick::Use(*i),
        None => Pick::Wait,
    }
}

/// Pick for a continued session (`--resume`): it stays on its own account `prev` while that one is
/// free; when `prev` is limited it may move only to an account that sees the session file.
pub fn pick_resume(strat: Strategy, accs: &[Account], limited: &HashSet<usize>, need_chrome: bool, rr: usize, prev: usize, visible: &dyn Fn(&Account) -> bool) -> Pick {
    if prev < accs.len() && !limited.contains(&prev) && (!need_chrome || accs[prev].chrome) {
        return Pick::Use(prev);
    }
    let mut l = limited.clone();
    for (i, a) in accs.iter().enumerate() {
        if i != prev && !visible(a) {
            l.insert(i);
        }
    }
    pick(strat, accs, &l, need_chrome, rr)
}

/// Is the session file `<sid>.jsonl` under `<config_dir>/projects/*/` of this account?
pub fn session_visible(a: &Account, sid: &str) -> bool {
    let dir = a.env_dir().or_else(|| std::env::var("HOME").ok().map(|h| format!("{}/.claude", h.trim_end_matches('/'))));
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
    let until = accs.iter().enumerate().filter(|(i, a)| lim.contains(i) && (!need_chrome || a.chrome)).filter_map(|(_, a)| crate::limit::active_for(&a.name)).map(|l| l.until).min()?;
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
    let dir = a.env_dir().or_else(default_abs).unwrap_or_default();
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

/// `tf doctor`: print the findings; returns true when all is fine.
pub fn doctor() -> bool {
    let (accs, strat) = load();
    println!("accounts: {} (strategy {})", accs.len(), strat.name());
    let w = projects_warnings(&accs);
    for l in &w {
        println!("WARN {l}");
    }
    if w.is_empty() {
        println!("ok");
    }
    w.is_empty()
}

pub const HELP: &str = "\
tf help accounts: use several Claude accounts

tf spreads runs over several Claude accounts to get more limit. Each account is a
claude config dir with a full login. Do NOT use `claude setup-token` or API keys:
they disable Claude in Chrome and the claude.ai connectors.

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

#[cfg(test)]
mod tests {
    use super::*;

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
        let mk = |n: &str, d: &std::path::Path| Account { name: n.into(), config_dir: d.display().to_string(), chrome: false };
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
        Account { name: n.into(), config_dir: dir.into(), chrome }
    }
    fn three() -> Vec<Account> {
        vec![acc("a", "~/.claude", true), acc("b", "~/.claude-2", false), acc("c", "~/.claude-3", true)]
    }
    fn lim(v: &[usize]) -> HashSet<usize> {
        v.iter().copied().collect()
    }

    #[test]
    fn first_uses_first_then_next_free() {
        let a = three();
        assert_eq!(pick(Strategy::First, &a, &lim(&[]), false, 5), Pick::Use(0));
        assert_eq!(pick(Strategy::First, &a, &lim(&[0]), false, 0), Pick::Use(1));
        assert_eq!(pick(Strategy::First, &a, &lim(&[0, 1]), false, 0), Pick::Use(2));
    }

    #[test]
    fn others_keeps_first_for_main() {
        let a = three();
        assert_eq!(pick(Strategy::Others, &a, &lim(&[]), false, 0), Pick::Use(1));
        assert_eq!(pick(Strategy::Others, &a, &lim(&[1]), false, 0), Pick::Use(2));
        assert_eq!(pick(Strategy::Others, &a, &lim(&[1, 2]), false, 0), Pick::Use(0));
        assert_eq!(pick(Strategy::Others, &a, &lim(&[0, 1, 2]), false, 0), Pick::Wait);
    }

    #[test]
    fn even_round_robin_skips_limited() {
        let a = three();
        let got: Vec<_> = (0..4).map(|r| pick(Strategy::Even, &a, &lim(&[]), false, r)).collect();
        assert_eq!(got, vec![Pick::Use(0), Pick::Use(1), Pick::Use(2), Pick::Use(0)]);
        assert_eq!(pick(Strategy::Even, &a, &lim(&[1]), false, 1), Pick::Use(2));
        assert_eq!(pick(Strategy::Even, &a, &lim(&[1]), false, 2), Pick::Use(0));
    }

    #[test]
    fn chrome_only_on_chrome_accounts() {
        let a = three();
        assert_eq!(pick(Strategy::Others, &a, &lim(&[]), true, 0), Pick::Use(2));
        assert_eq!(pick(Strategy::First, &a, &lim(&[0]), true, 0), Pick::Use(2));
        // chrome accounts limited: wait although b is free
        assert_eq!(pick(Strategy::First, &a, &lim(&[0, 2]), true, 0), Pick::Wait);
        assert_eq!(pick(Strategy::Even, &a, &lim(&[0, 2]), true, 0), Pick::Wait);
    }

    #[test]
    fn resume_stays_unless_own_account_limited_and_session_visible() {
        let a = three();
        let all = |_: &Account| true;
        let none = |x: &Account| x.name == "b";
        assert_eq!(pick_resume(Strategy::Even, &a, &lim(&[]), false, 1, 0, &all), Pick::Use(0));
        assert_eq!(pick_resume(Strategy::First, &a, &lim(&[0]), false, 0, 0, &all), Pick::Use(1));
        assert_eq!(pick_resume(Strategy::First, &a, &lim(&[0]), false, 0, 0, &none), Pick::Use(1));
        assert_eq!(pick_resume(Strategy::First, &a, &lim(&[0, 1]), false, 0, 0, &none), Pick::Wait);
        assert_eq!(pick_resume(Strategy::First, &a, &lim(&[0]), true, 0, 0, &all), Pick::Use(2));
    }

    #[test]
    fn all_limited_waits() {
        let a = three();
        for s in [Strategy::First, Strategy::Others, Strategy::Even] {
            assert_eq!(pick(s, &a, &lim(&[0, 1, 2]), false, 0), Pick::Wait);
        }
    }

    #[test]
    fn single_or_no_account_as_today() {
        assert_eq!(pick(Strategy::Even, &[], &lim(&[]), false, 3), Pick::Use(0));
        let one = vec![acc("a", "", false)];
        assert_eq!(pick(Strategy::Others, &one, &lim(&[]), false, 3), Pick::Use(0));
        assert_eq!(pick(Strategy::Others, &one, &lim(&[0]), false, 3), Pick::Wait);
    }

    #[test]
    fn default_dir_leaves_env_unset() {
        let mut c = Command::new("true");
        c.env("CLAUDE_CONFIG_DIR", "/x");
        apply_env(&mut c, &acc("a", "~/.claude", false));
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_none()));
        let mut c = Command::new("true");
        apply_env(&mut c, &acc("a", "", false));
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_none()));
        let mut c = Command::new("true");
        apply_env(&mut c, &acc("b", "/opt/c2", false));
        assert!(c.get_envs().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_some_and(|v| v == "/opt/c2")));
    }

    #[test]
    fn parse_and_write_keep_unknown_keys() {
        let text = "machine: m1\naccount_strategy: even\naccounts:\n  - name: a\n    config_dir: ~/.claude\n    chrome: true\n  - name: b # x\n    config_dir: \"~/.claude-2\"\nstats_repo: git@x:y\n";
        let (accs, s) = parse(text);
        assert_eq!(s, Strategy::Even);
        assert_eq!(accs.len(), 2);
        assert!(accs[0].chrome && !accs[1].chrome);
        assert_eq!(accs[1].name, "b");
        assert_eq!(accs[1].config_dir, "~/.claude-2");
        let out = write_text(text, &accs, Strategy::Others);
        assert!(out.contains("machine: m1\n") && out.contains("stats_repo: git@x:y\n"));
        let (accs2, s2) = parse(&out);
        assert_eq!((accs2, s2), (accs, Strategy::Others));
        assert_eq!(out.matches("accounts:").count(), 1);
    }

    #[test]
    fn list_at_key_indent_and_comments_after_the_list() {
        let text = "machine: m1\naccounts:\n- name: a\n  config_dir: /x\n- name: b\n  config_dir: /y\n  chrome: true\n\n# about stats\nstats_repo: s\n";
        let (accs, _) = parse(text);
        assert_eq!(accs.len(), 2);
        assert!(accs[1].chrome);
        let out = write_text(text, &accs[..1], Strategy::First);
        assert_eq!(out.matches("accounts:").count(), 1, "{out}");
        assert!(out.contains("\n\n# about stats\nstats_repo: s\n"), "{out}");
        assert_eq!(parse(&out).0.len(), 1);
    }

    #[test]
    fn no_list_is_empty_first() {
        assert_eq!(parse("machine: x\n"), (vec![], Strategy::First));
    }
}

/// Saves `accounts` and `account_strategy` into `<home>/config.yml`; every other key stays.
pub fn save(accs: &[Account], strat: Strategy) -> anyhow::Result<()> {
    let p = crate::stats::config_path();
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    tf_core::store::write_atomic(&p, &write_text(&old, accs, strat))
}
