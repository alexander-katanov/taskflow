//! Every settings key of PROJECT.md and config.yml in one table, with the rules shared by the
//! readers, the CLI and the TUI: validation, effective value and source, set / unset that keep the
//! rest of the file, and masking of secrets. Pure: files are text, the caller loads and saves them.

use crate::archive;
use crate::front::{quote_if_needed, Front};
use anyhow::{bail, Result};

// ---------- built-in defaults and fixed choices (the readers use these too) ----------

pub const DEFAULT_WORKSPACE: &str = "in_place";
pub const DEFAULT_MAX_LEADS: usize = 1;
pub const DEFAULT_LEAD_MODEL: &str = "opus";
pub const DEFAULT_WORKER_MODEL: &str = "sonnet";
pub const DEFAULT_COPY_METHOD: &str = "worktree";
pub const DEFAULT_MAIN_CMD: &str = "claude";
pub const DEFAULT_LADDER: &str = "sonnet:low, sonnet:high, opus:medium, opus:high";
pub const DEFAULT_MAX_ROUNDS: u32 = 4;
pub const DEFAULT_UPDATE_REPO: &str = "alexander-katanov/taskflow";
pub const DEFAULT_BACKUP_DIR: &str = "~/.taskflow-backups";

/// Model aliases the TUI offers; full ids (`claude-…`) are accepted too.
pub const MODEL_ALIASES: &[&str] = &["opus", "sonnet", "haiku", "fable"];
/// Models and efforts an escalation ladder step may use, lowest first.
pub const MODEL_RANK: &[&str] = &["haiku", "sonnet", "opus", "fable"];
pub const EFFORT_RANK: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const EFFORTS: &[&str] = &["default", "low", "medium", "high", "xhigh", "max"];
const ON_OFF: &[&str] = &["on", "off"];

/// A lead can't work without these (tf runs through Bash, subagents through Agent, SendMessage continues a worker). ToolSearch:
/// turning it off loads every deferred tool into the context up front (measured +12k tokens).
pub const LEAD_PROTECTED: &[&str] = &["Bash", "Read", "Edit", "Write", "Grep", "Glob", "Agent", "ToolSearch", "SendMessage"];

/// Built-in value of a cell of the auto model matrix (`auto_<risk>_model` / `auto_<risk>_effort`).
pub fn cell_default(key: &str) -> Option<&'static str> {
    Some(match key {
        "auto_low_model" | "auto_medium_model" => "sonnet",
        "auto_high_model" => "opus",
        "auto_low_effort" => "low",
        "auto_medium_effort" | "auto_high_effort" => "medium",
        _ => return None,
    })
}

/// Hub rules: 1 to 64 of `A-Z a-z 0-9 . _ -`, starts with a letter or digit, no `..`.
pub fn valid_machine(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !n.contains("..")
}

// ---------- the table ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// config.yml only
    General,
    /// PROJECT.md only
    Project,
    /// general default in config.yml, a project can override it in PROJECT.md
    Override,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Choice(&'static [&'static str]),
    /// a model: an alias, `claude-…`, or one of the extra words
    Model(&'static [&'static str]),
    Number {
        min: u32,
        max: u32,
    },
    /// `off` or a number of working days
    Days,
    Text,
    /// comma separated names
    List,
    /// comma separated tool names; `lead`: the protected ones are refused
    Tools {
        lead: bool,
    },
    /// comma separated models
    Models,
    /// `off` or `model:effort, …`
    Ladder,
    /// `owner/name`
    Repo,
    Machine,
    /// the `accounts:` list
    Accounts,
}

impl Kind {
    pub fn is_list(self) -> bool {
        matches!(self, Kind::List | Kind::Tools { .. } | Kind::Models)
    }

    /// The allowed values, in words.
    pub fn allowed(self) -> String {
        let models = |extra: &[&str]| {
            let mut v: Vec<&str> = extra.to_vec();
            v.extend(MODEL_ALIASES);
            v.push("claude-<id>");
            v.join(" | ")
        };
        match self {
            Kind::Choice(c) => c.join(" | "),
            Kind::Model(extra) => models(extra),
            Kind::Number { min, max } => format!("a number {min}..{max}"),
            Kind::Days => "off | a number of working days".into(),
            Kind::Text => "one line of text".into(),
            Kind::List => "comma separated names".into(),
            Kind::Tools { lead: false } => "comma separated tool names".into(),
            Kind::Tools { lead: true } => format!("comma separated tool names, except {}", LEAD_PROTECTED.join(", ")),
            Kind::Models => format!("comma separated: {}", models(&[])),
            Kind::Ladder => format!("off | model:effort, … (models {}; efforts {})", MODEL_RANK.join("/"), EFFORT_RANK.join("/")),
            Kind::Repo => "owner/name".into(),
            Kind::Machine => "1 to 64 of letters, digits, . _ - (starts with a letter or digit, no ..)".into(),
            Kind::Accounts => "not editable here".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnly {
    No,
    /// never changed here; the reason
    Always(&'static str),
    /// read-only while `hub_url` is set
    WhileHub,
}

#[derive(Debug, Clone, Copy)]
pub struct Spec {
    /// `delivery.x` is the key `x` of the nested `delivery:` block
    pub key: &'static str,
    pub scope: Scope,
    pub kind: Kind,
    /// built-in value; None = unset
    pub default: Option<&'static str>,
    pub help: &'static str,
    pub read_only: ReadOnly,
}

const fn spec(key: &'static str, scope: Scope, kind: Kind, default: Option<&'static str>, help: &'static str) -> Spec {
    Spec { key, scope, kind, default, help, read_only: ReadOnly::No }
}

const fn locked(mut s: Spec, why: ReadOnly) -> Spec {
    s.read_only = why;
    s
}

use Kind::{Choice, Days, List, Model, Number, Text, Tools};
use Scope::{General as G, Override as O, Project as P};

const REVIEWER_EFFORTS: &[&str] = &["worker", "default", "low", "medium", "high", "xhigh", "max"];

#[rustfmt::skip]
pub const SETTINGS: &[Spec] = &[
    // general default, a project can override
    spec("pr_watch", O, Choice(ON_OFF), Some("on"), "watch open PRs for review comments and CI"),
    spec("escalate", O, Kind::Ladder, Some(DEFAULT_LADDER), "model/effort ladder for sent-back tasks"),
    spec("models_unavailable", O, Kind::Models, None, "ladder steps with these models are skipped"),
    spec("escalate_max_rounds", O, Number { min: 0, max: 100 }, Some("4"), "send-backs before a human is asked"),
    spec("lead_tools_off", O, Tools { lead: true }, None, "built-in tools turned off for leads"),
    spec("lead_skills", O, Choice(ON_OFF), Some("on"), "skills for leads"),
    spec("worker_tools_off", O, Tools { lead: false }, None, "built-in tools turned off for workers"),
    spec("worker_skills", O, Choice(ON_OFF), Some("on"), "skills for workers"),
    spec("reviewer_tools_off", O, Tools { lead: false }, None, "built-in tools turned off for reviewers (unset: as workers)"),
    spec("reviewer_skills", O, Choice(ON_OFF), Some("on"), "skills for reviewers (unset: as workers)"),
    // general only
    locked(spec("accounts", G, Kind::Accounts, None, "Claude accounts for runs"),
        ReadOnly::Always("add and edit accounts in the TUI or in config.yml (tf help accounts)")),
    spec("account_strategy", G, Choice(&["first", "others", "even"]), Some("first"), "which account a new run gets"),
    spec("stats_repo", G, Text, None, "git repo that tool stats are pushed to"),
    spec("update_check", G, Choice(ON_OFF), Some("on"), "look for new tf releases"),
    spec("update_repo", G, Kind::Repo, Some(DEFAULT_UPDATE_REPO), "repo the releases come from"),
    spec("backup_dir", G, Text, Some(DEFAULT_BACKUP_DIR), "folder for backup files"),
    spec("backup_auto", G, Choice(ON_OFF), Some("on"), "daily backup"),
    locked(spec("machine", G, Kind::Machine, None, "name of this machine (unset: hostname)"), ReadOnly::WhileHub),
    locked(spec("hub_url", G, Text, None, "tf hub address"), ReadOnly::Always("managed by tf hub login / tf hub logout")),
    // project only
    spec("workspace", P, Choice(&["in_place", "copy"]), Some(DEFAULT_WORKSPACE), "edit the project folder or a copy per task"),
    spec("repos", P, List, None, "repos inside the project folder (unset: found automatically)"),
    spec("max_leads", P, Number { min: 1, max: 9 }, Some("1"), "tasks worked on at the same time (in_place: 1)"),
    spec("lead_model", P, Model(&[]), Some(DEFAULT_LEAD_MODEL), "model of task leads"),
    spec("lead_effort", P, Choice(EFFORTS), Some("default"), "effort of task leads"),
    spec("lead_model_auto", P, Choice(ON_OFF), Some("off"), "pick the lead's model by task risk"),
    spec("auto_low_model", P, Model(&["default"]), Some("sonnet"), "auto model: low risk"),
    spec("auto_low_effort", P, Choice(EFFORTS), Some("low"), "auto effort: low risk"),
    spec("auto_medium_model", P, Model(&["default"]), Some("sonnet"), "auto model: medium risk"),
    spec("auto_medium_effort", P, Choice(EFFORTS), Some("medium"), "auto effort: medium risk"),
    spec("auto_high_model", P, Model(&["default"]), Some("opus"), "auto model: high risk"),
    spec("auto_high_effort", P, Choice(EFFORTS), Some("medium"), "auto effort: high risk"),
    spec("worker_model", P, Model(&[]), Some(DEFAULT_WORKER_MODEL), "model of workers"),
    spec("worker_effort", P, Choice(EFFORTS), Some("default"), "effort of workers"),
    spec("reviewer_model", P, Model(&["worker"]), Some("worker"), "model of reviewers"),
    spec("reviewer_effort", P, Choice(REVIEWER_EFFORTS), Some("worker"), "effort of reviewers"),
    spec("lead_advisor", P, Model(&["off"]), Some("off"), "a model the lead consults"),
    spec("pr", P, Choice(ON_OFF), Some("on"), "the lead opens a PR when files changed"),
    spec("browser", P, Choice(&["off", "chrome"]), Some("off"), "browser for leads"),
    spec("needs", P, Choice(&["chrome"]), None, "leads must run on a chrome account"),
    spec("archive_after", P, Days, Some("3"), "archive closed tasks after N working days"),
    spec("favorite", P, Choice(ON_OFF), Some("off"), "listed first in the TUI, under FAVORITES"),
    spec("copy_files", P, List, None, "files copied into a task's workspace"),
    spec("copy_method", P, Choice(&[DEFAULT_COPY_METHOD]), Some(DEFAULT_COPY_METHOD), "how a workspace copy is made"),
    spec("main_cmd", P, Text, Some(DEFAULT_MAIN_CMD), "command of the project's main session"),
    spec("delivery.before_review", P, List, None, "steps before Review"),
    spec("delivery.after_accept", P, List, None, "steps after Accept"),
    // project identity
    locked(spec("name", P, Text, None, "project name"), ReadOnly::Always("set when the project is created")),
    // changed only by `ops::apply_folder` (CLI: `path=<folder>`), never written as plain text
    locked(spec("path", P, Text, None, "project folder"), ReadOnly::Always("change it with tf project settings path=<folder>")),
    locked(spec("archived", P, Text, None, "date the project was archived"), ReadOnly::Always("use tf project archive / restore")),
];

pub fn find(key: &str) -> Option<&'static Spec> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// The keys of the general screen (`project` false) or of a project's screen.
pub fn keys_for(project: bool) -> impl Iterator<Item = &'static Spec> {
    SETTINGS.iter().filter(move |s| s.scope == Scope::Override || (s.scope == Scope::Project) == project)
}

/// Why `key` cannot be changed now; `config` is the text of config.yml.
pub fn read_only(s: &Spec, config: &str) -> Option<&'static str> {
    match s.read_only {
        ReadOnly::No => None,
        ReadOnly::Always(why) => Some(why),
        ReadOnly::WhileHub => config_value(config, "hub_url").map(|_| "the hub knows this machine by this name; tf hub logout frees it"),
    }
}

/// The spec of `key` for a screen, or an error listing the keys (the key is echoed only when it
/// looks like one: it may be a pasted secret).
pub fn lookup_spec(key: &str, project: bool) -> Result<&'static Spec> {
    if let Some(s) = keys_for(project).find(|s| s.key == key) {
        return Ok(s);
    }
    let looks_like_key = key.len() <= 32 && key.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c == '.');
    let shown = if looks_like_key { format!(" {key}") } else { String::new() };
    let other = match find(key) {
        Some(_) if project => " (a general setting: tf settings)",
        Some(_) => " (a project setting: tf project settings)",
        None => "",
    };
    let all: Vec<&str> = keys_for(project).map(|s| s.key).collect();
    bail!("unknown setting{shown}{other}; allowed: {}", all.join(", "))
}

// ---------- validation ----------

/// Items of `a, b` or `[a, b]`, without quotes and repeats.
pub fn parse_list(v: &str) -> Vec<String> {
    let v = v.trim().trim_start_matches('[').trim_end_matches(']');
    let mut out: Vec<String> = Vec::new();
    for s in v.split(',') {
        let s = s.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn is_model(v: &str) -> bool {
    MODEL_ALIASES.contains(&v)
        || v.strip_prefix("claude-").is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || "-._[]".contains(c)))
}

fn is_step(e: &str) -> bool {
    e.split_once(':').is_some_and(|(m, f)| MODEL_RANK.contains(&m.trim()) && EFFORT_RANK.contains(&f.trim()))
}

/// Checks a value being set and returns it in the form to store (lists as `[a, b]`). Existing
/// files are not checked. The error never repeats the value.
pub fn validate(key: &str, value: &str) -> Result<String> {
    let Some(s) = find(key) else { bail!("unknown setting") };
    let bad = || anyhow::anyhow!("{key}: bad value; allowed: {}", s.kind.allowed());
    if value.contains(['\n', '\r']) {
        bail!("{key}: the value must be one line");
    }
    let v = value.trim();
    if s.kind.is_list() {
        // `[` `]` only around the whole list
        let inner = v.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(v);
        if inner.contains(['#', '"', '\'', '[', ']']) && !matches!(s.kind, Kind::Models) {
            return Err(bad());
        }
        let items = parse_list(v);
        match s.kind {
            Kind::Models if !items.iter().all(|m| is_model(m)) => return Err(bad()),
            Kind::Tools { lead } => {
                if items.iter().any(|t| t.contains(char::is_whitespace) && !t.contains('(')) {
                    return Err(bad());
                }
                if lead && items.iter().any(|t| LEAD_PROTECTED.contains(&t.as_str())) {
                    return Err(bad());
                }
            }
            _ => {}
        }
        return Ok(format!("[{}]", items.join(", ")));
    }
    if v.is_empty() {
        bail!("{key}: empty value; --unset {key} goes back to the default");
    }
    let ok = match s.kind {
        Kind::Choice(c) => c.contains(&v),
        Kind::Model(extra) => extra.contains(&v) || is_model(v),
        Kind::Number { min, max } => v.parse::<u32>().is_ok_and(|n| n >= min && n <= max),
        Kind::Days => v == "off" || v.parse::<u32>().is_ok(),
        Kind::Text => true,
        Kind::Ladder => v == "off" || v.trim_start_matches('[').trim_end_matches(']').split(',').all(|e| is_step(e.trim())),
        Kind::Repo => {
            let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c));
            v.split_once('/').is_some_and(|(o, n)| part(o) && part(n))
        }
        Kind::Machine => valid_machine(v),
        Kind::Accounts => false,
        Kind::List | Kind::Tools { .. } | Kind::Models => unreachable!("lists are handled above"),
    };
    if ok {
        Ok(v.to_string())
    } else {
        Err(bad())
    }
}

// ---------- reading ----------

/// A `key: value` of config.yml (comments and quotes allowed); an empty value counts as unset.
pub fn config_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.split('#').next().unwrap_or("");
        let (k, v) = l.split_once(':')?;
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
        (k.trim() == key && !v.is_empty()).then(|| v.to_string())
    })
}

/// The value written in PROJECT.md (`delivery.x` reads the nested block).
pub fn project_value(front: &Front, key: &str) -> Option<String> {
    match key.split_once('.') {
        Some((block, k)) => front.get_nested(block, k),
        None => front.get(key),
    }
}

fn has_line(front: &Front, key: &str) -> bool {
    let pfx = format!("{key}:");
    front.lines().iter().any(|l| l.starts_with(&pfx))
}

/// `pr_watch`: the project wins over the general default; an empty project line falls through.
pub fn pr_watch_on(project: Option<&str>, general: Option<&str>) -> bool {
    let v = project.filter(|v| !v.is_empty()).or(general).unwrap_or("on");
    !matches!(v.trim().to_lowercase().as_str(), "off" | "no" | "false" | "0")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Project,
    General,
    Default,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Project => "project",
            Source::General => "general",
            Source::Default => "default",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// unmasked; None = unset
    pub value: Option<String>,
    pub source: Source,
    /// the value comes from this other key (reviewer → worker)
    pub via: Option<String>,
}

/// The value configured for `key`: the project (when given) wins over the general default.
/// None = nothing is configured. `general` reads config.yml.
pub fn configured(front: Option<&Front>, general: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<Effective> {
    let scope = find(key).map_or(Scope::Override, |s| s.scope);
    let found = |value: String, source| Some(Effective { value: Some(value), source, via: None });
    if scope != Scope::General {
        if let Some(f) = front {
            match scope {
                // for these a line that is there wins even when empty
                Scope::Override if key != "pr_watch" => {
                    if has_line(f, key) {
                        return found(f.get(key).unwrap_or_default(), Source::Project);
                    }
                }
                _ => {
                    if let Some(v) = project_value(f, key).filter(|v| !v.is_empty()) {
                        return found(v, Source::Project);
                    }
                }
            }
        }
    }
    if scope != Scope::Project {
        if let Some(v) = general(key) {
            return found(v, Source::General);
        }
    }
    // the reviewer follows the worker's tools and skills when its own keys are unset
    let worker = match key {
        "reviewer_tools_off" => "worker_tools_off",
        "reviewer_skills" => "worker_skills",
        _ => return None,
    };
    configured(front, general, worker).map(|e| Effective { via: Some(worker.into()), ..e })
}

/// Value and source of `key`, the built-in default included. `front` None = the general view;
/// `config` is the text of config.yml.
pub fn effective(key: &str, front: Option<&Front>, config: &str) -> Effective {
    let general = |k: &str| config_value(config, k);
    configured(front, &general, key).unwrap_or_else(|| Effective {
        value: find(key).and_then(|s| s.default).map(String::from),
        source: Source::Default,
        via: None,
    })
}

/// `archive_after` as the readers understand it, for display.
pub fn archive_label(v: &str) -> String {
    let mut f = Front::default();
    f.set_raw("archive_after", &quote_if_needed(v));
    archive::threshold_of(&f).map_or("off".into(), |n| n.to_string())
}

/// The value as the CLI and the TUI show it: secrets masked, `-` for unset.
pub fn display_value(s: &Spec, e: &Effective) -> String {
    match e.value.as_deref() {
        Some("") if s.kind == Kind::Ladder => "off".into(),
        Some(v) if s.key == "archive_after" => archive_label(v),
        Some(v) if !v.is_empty() => mask(v),
        _ => "-".into(),
    }
}

// ---------- writing ----------

/// Writes an already validated value into PROJECT.md's front. Refused when it would not read back.
pub fn project_set(front: &mut Front, key: &str, value: &str) -> Result<()> {
    let is_list = find(key).is_some_and(|s| s.kind.is_list());
    let raw = if is_list { value.to_string() } else { quote_if_needed(value) };
    match key.split_once('.') {
        Some((block, k)) => front.set_nested(block, k, &raw),
        None => front.set_raw(key, &raw),
    }
    let back = project_value(front, key);
    if back.as_deref() != Some(value) && !(value.is_empty() && back.is_none()) {
        bail!("{key}: this value cannot be stored in PROJECT.md");
    }
    Ok(())
}

/// Removes the line(s) of `key` from PROJECT.md's front.
pub fn project_unset(front: &mut Front, key: &str) {
    match key.split_once('.') {
        Some((block, k)) => front.remove_nested(block, k),
        None => {
            while has_line(front, key) {
                front.remove(key);
            }
        }
    }
}

/// New config.yml text with the top-level `key` set to `value` (None removes it). Other keys,
/// comments (the one after the value too) and order stay.
pub fn config_set(old: &str, key: &str, value: Option<&str>) -> String {
    let mut out = String::new();
    let mut done = false;
    for l in old.lines() {
        let top = !(l.starts_with(' ') || l.starts_with('\t') || l.trim_start().starts_with('#'));
        if top && l.split(':').next().map(str::trim) == Some(key) && l.contains(':') {
            if let (Some(v), false) = (value, done) {
                let comment = l.find(" #").map(|i| &l[l[..i].trim_end().len()..]).unwrap_or("");
                out.push_str(&format!("{key}: {v}{comment}\n"));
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

/// [`config_set`] for a validated value, refused when it would not read back (`#`, quotes).
pub fn general_set(old: &str, key: &str, value: &str) -> Result<String> {
    let new = config_set(old, key, Some(value));
    if value.contains(['#', '\n', '\r']) || config_value(&new, key).as_deref() != Some(value) {
        bail!("{key}: this value cannot be stored in config.yml (no `#`, no surrounding quotes)");
    }
    Ok(new)
}

// ---------- secrets ----------

/// `user:password@` in URLs, `…TOKEN=` / `…KEY=` / `…SECRET=` / `…PASSWORD=` values, the value
/// after a `--token` / `--*-key` / `--*-secret` / `--*-password` flag and after `Bearer` as `***`.
pub fn mask(v: &str) -> String {
    mask_words(&mask_assignments(&mask_urls(v)))
}

/// Does the next word hold a secret?
fn announces_secret(word: &str) -> bool {
    let w = word.trim_start_matches(['"', '\'']).to_ascii_lowercase();
    w == "bearer"
        || w.strip_prefix("--")
            .is_some_and(|f| ["token", "key", "secret", "password"].iter().any(|s| f == *s || f.ends_with(&format!("-{s}"))))
}

fn mask_words(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    let mut secret = false;
    while !rest.is_empty() {
        let gap = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
        out.push_str(&rest[..gap]);
        rest = &rest[gap..];
        let mut end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        // a flag or `-…` after the flag is not its value
        if secret && !rest.is_empty() && !rest.starts_with('-') {
            end = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].find(q).map_or(rest.len(), |p| p + 2),
                // a closing quote of the surrounding argument stays
                _ => rest[..end].find(['"', '\'']).unwrap_or(end),
            };
            out.push_str("***");
            secret = false;
        } else {
            secret = announces_secret(&rest[..end]);
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out
}

fn mask_urls(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find("://") {
        let http = rest[..i].to_ascii_lowercase().ends_with("http") || rest[..i].to_ascii_lowercase().ends_with("https");
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        let end = rest.find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'').unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            if http || rest[..at].contains(':') {
                out.push_str("***");
                rest = &rest[at..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn mask_assignments(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find('=') {
        let head = &rest[..i];
        let name_at = head
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .map_or(0, |p| p + head[p..].chars().next().map_or(1, char::len_utf8));
        let name = head[name_at..].to_ascii_uppercase();
        out.push_str(&rest[..=i]);
        rest = &rest[i + 1..];
        if ["TOKEN", "KEY", "SECRET", "PASSWORD"].iter().any(|w| name.contains(w)) {
            let end = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].find(q).map_or(rest.len(), |p| p + 2),
                _ => rest.find(char::is_whitespace).unwrap_or(rest.len()),
            };
            if end > 0 {
                out.push_str("***");
                rest = &rest[end..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
