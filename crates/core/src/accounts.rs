//! Account rules, pure: the config.yml text of the accounts, which account a new run gets, and where a
//! continued session may move. No files, no env, no clock; `home`, the limited set and the
//! round-robin counter come in as parameters. tf loads, saves and applies them.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Account {
    pub name: String,
    pub config_dir: String,
    pub chrome: bool,
    /// `keychain:<service>` for a token account (claude setup-token); empty for a config-dir account.
    pub token: String,
}

impl Account {
    pub fn is_token(&self) -> bool {
        !self.token.trim().is_empty()
    }

    /// The keychain service of a token account (`keychain:<service>`).
    pub fn keychain_service(&self) -> Option<&str> {
        self.token.trim().strip_prefix("keychain:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// Token accounts never have Chrome or connectors, whatever `chrome` says.
    pub fn can_chrome(&self) -> bool {
        self.chrome && !self.is_token()
    }

    /// Kind for lists: `token` or `config dir`.
    pub fn kind(&self) -> &'static str {
        if self.is_token() {
            "token"
        } else {
            "config dir"
        }
    }

    /// The default dir (`~/.claude` or empty): `CLAUDE_CONFIG_DIR` must stay unset.
    pub fn is_default_dir(&self, home: &str) -> bool {
        let d = self.config_dir.trim().trim_end_matches('/');
        d.is_empty() || d == "~/.claude" || d == "$HOME/.claude" || default_abs(home).is_some_and(|a| a == d)
    }

    /// `config_dir` with `~` expanded; None for the default dir.
    pub fn env_dir(&self, home: &str) -> Option<String> {
        if self.is_default_dir(home) {
            return None;
        }
        let d = self.config_dir.trim();
        Some(match d.strip_prefix("~/") {
            Some(rest) if !home.is_empty() => format!("{}/{}", home.trim_end_matches('/'), rest),
            _ => d.to_string(),
        })
    }
}

/// `<home>/.claude`; None when `home` is empty.
pub fn default_abs(home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    Some(format!("{}/.claude", home.trim_end_matches('/')))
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
                "token" => a.token = v,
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
            out.push_str(&format!("  - name: {}\n", a.name));
            if a.is_token() {
                out.push_str(&format!("    token: {}\n", a.token));
                if !a.config_dir.is_empty() {
                    out.push_str(&format!("    config_dir: {}\n", a.config_dir));
                }
            } else {
                out.push_str(&format!("    config_dir: {}\n", a.config_dir));
            }
            out.push_str(&format!("    chrome: {}\n", a.chrome));
        }
    }
    out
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
    let ok = |i: &usize| !limited.contains(i) && (!need_chrome || accs[*i].can_chrome());
    let all: Vec<usize> = (0..accs.len()).filter(|i| !need_chrome || accs[*i].can_chrome()).collect();
    let chosen = match strat {
        Strategy::First => all.iter().copied().find(ok),
        Strategy::Others => {
            let first = (0..accs.len()).next();
            let others: Vec<usize> = all.iter().copied().filter(|i| Some(*i) != first).collect();
            others.iter().copied().find(ok).or_else(|| all.iter().copied().filter(|i| Some(*i) == first).find(ok))
        }
        Strategy::Even => {
            let free: Vec<usize> = all.iter().copied().filter(ok).collect();
            if free.is_empty() {
                None
            } else {
                Some(free[rr % free.len()])
            }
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
pub fn pick_resume(
    strat: Strategy,
    accs: &[Account],
    limited: &HashSet<usize>,
    need_chrome: bool,
    rr: usize,
    prev: usize,
    visible: &dyn Fn(&Account) -> bool,
) -> Pick {
    if prev < accs.len() && !limited.contains(&prev) && (!need_chrome || accs[prev].can_chrome()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn acc(n: &str, dir: &str, chrome: bool) -> Account {
        Account { name: n.into(), config_dir: dir.into(), chrome, ..Default::default() }
    }
    fn three() -> Vec<Account> {
        vec![acc("a", "~/.claude", true), acc("b", "~/.claude-2", false), acc("c", "~/.claude-3", true)]
    }
    fn lim(v: &[usize]) -> HashSet<usize> {
        v.iter().copied().collect()
    }

    #[test]
    fn token_account_parses_and_never_takes_chrome() {
        let (a, _) = parse("accounts:\n  - name: main\n    config_dir: ~/.claude\n    chrome: true\n  - name: tok\n    token: keychain:svc-x\n    chrome: true\n");
        assert_eq!(a[1].keychain_service(), Some("svc-x"));
        assert!(a[1].config_dir.is_empty() && a[1].is_token() && !a[1].can_chrome());
        assert!(!a[0].is_token() && a[0].can_chrome());
        assert_eq!(parse(&write_text("", &a, Strategy::First)).0, a);
        let only_tok = vec![a[0].clone(), a[1].clone()];
        assert_eq!(pick(Strategy::Even, &only_tok, &lim(&[]), true, 1), Pick::Use(0));
        assert_eq!(pick(Strategy::Others, &only_tok, &lim(&[0]), true, 0), Pick::Wait);
        assert_eq!(pick_resume(Strategy::First, &only_tok, &lim(&[]), true, 0, 1, &|_| true), Pick::Use(0));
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
