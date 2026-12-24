//! `tf settings` (config.yml, all projects) and `tf project settings` (one project's PROJECT.md).
//! The keys and their rules are in `tf_core::settings`; here: arguments, files and output.

use crate::{ops, run, stats};
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;
use tf_core::accounts;
use tf_core::settings::{self, Kind, Scope, Source, Spec};
use tf_core::store::{self, Project};
use tf_core::Card;

pub fn run_general(args: &[String], unset: &[String], out: &mut dyn Write) -> Result<()> {
    general(&stats::config_path(), args, unset, out)
}

/// Asks before running sessions are stopped: (refusal without a terminal, question).
pub type Confirm<'a> = &'a dyn Fn(&str, &str) -> Result<()>;

/// `args`: the project name (optional, first) and `key=value` pairs. `project`: the `-p` flag.
pub fn run_project(
    args: &[String],
    unset: &[String],
    project: Option<&str>,
    who: &str,
    confirm: Option<Confirm>,
    out: &mut dyn Write,
) -> Result<()> {
    let (name, pairs) = match args.split_first() {
        Some((first, rest)) if !first.contains('=') => (Some(first.as_str()), rest),
        _ => (None, args),
    };
    let p = match name {
        Some(n) => tf_core::find_any_project(n)?,
        None => tf_core::find_project(project)?,
    };
    let (paths, pairs): (Vec<String>, Vec<String>) =
        pairs.iter().cloned().partition(|a| a.split_once('=').is_some_and(|(k, _)| k.trim() == "path"));
    let cfg = stats::config_path();
    let Some(input) = paths.last().and_then(|a| a.split_once('=')).map(|(_, v)| v) else {
        return project_settings(&p, &cfg, &pairs, unset, out);
    };
    // everything is checked and confirmed before anything is written
    changes(&pairs, unset, true, &read_config(&cfg)?)?;
    let cwd = std::env::current_dir().context("current folder")?;
    let running = crate::session::running_in(&p.name);
    let plan = ops::plan_folder(&p, input, &cwd, &tf_core::list_all_projects()?, running, &crate::session::config_bases())?;
    let Some(plan) = plan else {
        writeln!(out, "folder of {} is already that: nothing changed", p.name)?;
        if pairs.is_empty() && unset.is_empty() {
            return Ok(());
        }
        return project_settings(&p, &cfg, &pairs, unset, out);
    };
    change_folder(
        &plan,
        who,
        confirm,
        &crate::session::stop_project,
        &mut |out| {
            if pairs.is_empty() && unset.is_empty() {
                return Ok(());
            }
            project_settings(&p, &cfg, &pairs, unset, out)
        },
        out,
    )
}

/// Shows the plan, asks when something runs (`confirm` None: `--yes`), then writes the other
/// settings (`others`) and the folder.
fn change_folder(
    plan: &ops::FolderPlan,
    who: &str,
    confirm: Option<Confirm>,
    stop: &dyn Fn(&str),
    others: &mut dyn FnMut(&mut dyn Write) -> Result<()>,
    out: &mut dyn Write,
) -> Result<()> {
    for l in plan.lines() {
        writeln!(out, "{l}")?;
    }
    if let Some(confirm) = confirm.filter(|_| plan.running() > 0) {
        out.flush()?;
        confirm(
            &format!(
                "{} session(s) and {} terminal(s) of this project are running and would stop; pass --yes to confirm",
                plan.sessions, plan.terminals
            ),
            "Change the folder and stop them?",
        )?;
    }
    others(out)?;
    // typed in the project's own terminal, stopping it hangs this process up: keep going
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    // the output may be gone once the caller's own session stopped: report, never fail on it
    let applied = ops::apply_folder(plan, who, stop)?;
    for l in applied.done {
        let _ = writeln!(out, "{l}");
    }
    for p in applied.problems {
        let _ = writeln!(out, "warning: {p}");
    }
    let _ = writeln!(out, "project {} now uses {}", plan.project.name, plan.new.display());
    Ok(())
}

/// The changes asked for, each checked against the screen's keys and read-only rules.
/// None = unset. Errors never repeat a value.
fn changes(args: &[String], unset: &[String], project: bool, config: &str) -> Result<Vec<(&'static Spec, Option<String>)>> {
    let check = |key: &str| -> Result<&'static Spec> {
        let s = settings::lookup_spec(key, project)?;
        if let Some(why) = settings::read_only(s, config) {
            bail!("{} is read-only: {why}", s.key);
        }
        Ok(s)
    };
    let mut out = Vec::new();
    for a in args {
        let Some((k, v)) = a.split_once('=') else { bail!("expected key=value (--unset key removes a setting)") };
        let s = check(k.trim())?;
        out.push((s, Some(settings::validate(s.key, v)?)));
    }
    for k in unset {
        out.push((check(k.trim())?, None));
    }
    Ok(out)
}

fn read_config(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn general(cfg: &Path, args: &[String], unset: &[String], out: &mut dyn Write) -> Result<()> {
    let old = read_config(cfg)?;
    let todo = changes(args, unset, false, &old)?;
    let mut new = old.clone();
    for (s, v) in &todo {
        new = match v {
            Some(v) => settings::general_set(&new, s.key, v)?,
            None => settings::config_set(&new, s.key, None),
        };
    }
    if new != old {
        store::write_private(cfg, new.as_bytes())?;
    }
    writeln!(out, "General settings (all projects): {}", cfg.display())?;
    if todo.is_empty() {
        for s in settings::keys_for(false) {
            show(s, None, &new, out)?;
        }
    } else {
        for (s, _) in &todo {
            show(s, None, &new, out)?;
        }
    }
    Ok(())
}

fn project_settings(p: &Project, cfg: &Path, args: &[String], unset: &[String], out: &mut dyn Write) -> Result<()> {
    let config = read_config(cfg)?;
    let todo = changes(args, unset, true, &config)?;
    let pm = p.dir.join("PROJECT.md");
    // re-read, so an edit made since the project was listed survives
    let text = fs::read_to_string(&pm).with_context(|| format!("read {}", pm.display()))?;
    let mut card = Card::parse(pm.clone(), &text)?;
    let before = card.front.lines().to_vec();
    for (s, v) in &todo {
        match v {
            Some(v) => settings::project_set(&mut card.front, s.key, v)?,
            None => settings::project_unset(&mut card.front, s.key),
        }
    }
    if card.front.lines() != before {
        store::write_atomic(&pm, &card.render())?;
    }
    writeln!(out, "Project settings: {} (this project only): {}", p.name, pm.display())?;
    if todo.is_empty() {
        for s in settings::keys_for(true) {
            show(s, Some(&card), &config, out)?;
        }
    } else {
        for (s, _) in &todo {
            show(s, Some(&card), &config, out)?;
        }
    }
    if todo.iter().any(|(s, v)| s.key == "workspace" && v.as_deref() == Some("copy")) {
        let p = Project { name: p.name.clone(), dir: p.dir.clone(), path: p.path.clone(), card };
        if let Err(e) = run::copy_check(&p) {
            writeln!(out, "warning: workspace is copy, but tasks will not start: {e:#}")?;
        }
    }
    Ok(())
}

/// One setting: `key = value  [source]  help`.
fn show(s: &Spec, project: Option<&Card>, config: &str, out: &mut dyn Write) -> Result<()> {
    let e = settings::effective(s.key, project.map(|c| &c.front), config);
    let ro = settings::read_only(s, config).map(|why| format!(" (read-only: {why})")).unwrap_or_default();
    if s.kind == Kind::Accounts {
        writeln!(out, "  accounts:  # {}{ro}", s.help)?;
        let (accs, _) = accounts::parse(config);
        for a in &accs {
            let what = if a.is_token() { "token: set".to_string() } else { format!("config_dir: {}", settings::mask(&a.config_dir)) };
            writeln!(out, "    - {} ({what}, chrome: {})", settings::mask(&a.name), if a.can_chrome() { "yes" } else { "no" })?;
        }
        if accs.is_empty() {
            writeln!(out, "    (none: runs use the default claude login)")?;
        }
        return Ok(());
    }
    let value = settings::display_value(s, &e);
    let mut source = e.source.label().to_string();
    if let Some(via) = &e.via {
        source.push_str(&format!(", from {via}"));
    }
    let note = match s.scope {
        Scope::Override if project.is_none() => "; a project can override",
        Scope::Override if e.source != Source::Project => "; a project override is possible",
        _ => "",
    };
    writeln!(out, "  {} = {value}  [{source}]  # {}{note}{ro}", s.key, s.help)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rig(tag: &str, front: &str, cfg: &str) -> (Project, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("tf-settings-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let pm = d.join("PROJECT.md");
        fs::write(&pm, format!("---\n{front}---\n\nbody\n")).unwrap();
        fs::write(d.join("config.yml"), cfg).unwrap();
        let card = Card::parse(pm, &format!("---\n{front}---\n\nbody\n")).unwrap();
        (Project { name: "p".into(), dir: d.clone(), path: None, card }, d.join("config.yml"))
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn proj(p: &Project, cfg: &Path, args: &[&str], unset: &[&str]) -> Result<String> {
        let mut out = Vec::new();
        project_settings(p, cfg, &strs(args), &strs(unset), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    fn gen(cfg: &Path, args: &[&str], unset: &[&str]) -> Result<String> {
        let mut out = Vec::new();
        general(cfg, &strs(args), &strs(unset), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    const CFG: &str = "# mine\nfoo: 1\npr_watch: off\naccounts:\n  - name: a\n    token: sk-raw-SECRET\n";

    #[test]
    fn show_and_change_with_sources() {
        let (p, cfg) = rig("change", "name: p\n# c\nother: 2\n", CFG);
        let all = proj(&p, &cfg, &[], &[]).unwrap();
        assert!(all.contains("this project only") && all.contains("pr_watch = off  [general]"), "{all}");
        assert!(all.contains("max_leads = 1  [default]") && all.contains("name = p  [project]"), "{all}");
        let out = proj(&p, &cfg, &["pr_watch=on", "max_leads=3"], &[]).unwrap();
        assert!(out.contains("pr_watch = on  [project]") && out.contains("max_leads = 3  [project]"), "{out}");
        let out = proj(&p, &cfg, &[], &["pr_watch"]).unwrap();
        assert!(out.contains("pr_watch = off  [general]"), "{out}");
        let text = fs::read_to_string(p.dir.join("PROJECT.md")).unwrap();
        assert_eq!(text, "---\nname: p\n# c\nother: 2\nmax_leads: 3\n---\n\nbody\n");

        let out = gen(&cfg, &["account_strategy=even", "lead_skills=off"], &["pr_watch"]).unwrap();
        assert!(out.contains("account_strategy = even  [general]") && out.contains("pr_watch = on  [default]"), "{out}");
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.starts_with("# mine\nfoo: 1\naccounts:\n  - name: a\n    token: sk-raw-SECRET\n"), "{text}");
        assert!(gen(&cfg, &[], &[]).unwrap().contains("General settings (all projects)"));
    }

    #[test]
    fn saved_settings_keep_config_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_, cfg) = rig("mode", "", "foo: 1\n");
        let mode = || fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
        gen(&cfg, &["pr_watch=off"], &[]).unwrap();
        assert_eq!(mode(), 0o600);
        fs::remove_file(&cfg).unwrap();
        gen(&cfg, &["pr_watch=off"], &[]).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn refusals_write_nothing() {
        let (p, cfg) = rig("refuse", "name: p\n", "hub_url: https://h\nmachine: m\n");
        for bad in ["name=q", "nope=1", "stats_repo=x", "max_leads=99", "lead_tools_off=Bash", "max_leads"] {
            let e = proj(&p, &cfg, &["max_leads=2", bad], &[]).unwrap_err().to_string();
            assert!(!e.is_empty(), "{bad}");
        }
        assert!(!fs::read_to_string(p.dir.join("PROJECT.md")).unwrap().contains("max_leads"));
        for bad in ["machine=other", "hub_url=https://x", "accounts=x", "lead_model=opus", "update_check=maybe"] {
            assert!(gen(&cfg, &["backup_auto=off", bad], &[]).is_err(), "{bad}");
        }
        assert!(gen(&cfg, &[], &["machine"]).is_err());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "hub_url: https://h\nmachine: m\n");
        assert!(gen(&cfg, &[], &[]).unwrap().contains("tf hub logout frees it"));
        fs::write(&cfg, "").unwrap();
        assert!(gen(&cfg, &["machine=box-1"], &[]).unwrap().contains("machine = box-1"));
        let e = gen(&cfg, &["sk-raw-SECRET"], &[]).unwrap_err().to_string();
        assert!(!e.contains("SECRET"), "{e}");
    }

    #[test]
    fn folder_change_asks_only_when_something_runs() {
        let (p, _) = rig("folder", "name: p\n", "");
        let plan = |sessions| ops::FolderPlan {
            project: p.clone(),
            old: None,
            new: p.dir.clone(),
            warnings: vec![],
            sessions,
            terminals: 0,
            memory: Default::default(),
        };
        let no_tty = |refusal: &str, _: &str| -> Result<()> { bail!("{refusal}") };
        let change =
            |sessions, confirm: Option<Confirm>| change_folder(&plan(sessions), "you", confirm, &|_| {}, &mut |_| Ok(()), &mut Vec::new());
        let pm = || fs::read_to_string(p.dir.join("PROJECT.md")).unwrap();
        let e = change(1, Some(&no_tty)).unwrap_err().to_string();
        assert!(e.contains("--yes") && !pm().contains("path:"), "{e}");
        change(1, None).unwrap();
        assert!(pm().contains("path:"));
        change(0, Some(&no_tty)).unwrap();
        let e = changes(&[], &strs(&["path"]), true, "").unwrap_err().to_string();
        assert!(e.contains("read-only"), "{e}");
    }

    #[test]
    fn secrets_are_not_printed() {
        let front = "name: p\nmain_cmd: \"API_KEY=hunter2 claude --proxy http://u:pa55@h\"\n";
        let (p, cfg) = rig("secret", front, &format!("{CFG}stats_repo: https://u:pa55@h/r.git\n"));
        let mut all = proj(&p, &cfg, &[], &[]).unwrap() + &gen(&cfg, &[], &[]).unwrap();
        all += &proj(&p, &cfg, &["main_cmd=GH_TOKEN=hunter2 claude"], &[]).unwrap();
        for secret in ["hunter2", "pa55", "sk-raw"] {
            assert!(!all.contains(secret), "{secret}: {all}");
        }
        assert!(all.contains("token: set") && all.contains("API_KEY=***") && all.contains("https://***@h/r.git"), "{all}");
    }
}
