mod accounts;
mod adapters;
mod auto;
mod backup;
mod backup_auto;
mod browser;
mod daemon;
mod diag;
mod dispatch_events;
mod escalate;
mod handoff;
mod hub;
mod limit;
mod ops;
mod origin;
mod phase;
mod prwatch;
mod restart;
mod run;
mod session;
mod settings_cli;
mod stats;
#[cfg(test)]
mod test_env;
#[cfg(test)]
#[path = "../../core/src/test_home.rs"]
mod test_home;
mod tools;
mod tui;
mod update;
mod usage;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use ops::{change_status, hist};
use std::io::{Read, Write};
use tf_core::model::{self, ATTENTION};
use tf_core::store::{self, normalize_id, now_short, progress};
use tf_core::{find_project, list_all_projects, list_projects, Card, NewTask, Tracker};

#[derive(Parser)]
#[command(name = "tf", version = env!("TF_VERSION"), about = "Taskflow: task tracker for Claude leads and workers (no command: open the TUI)")]
struct Cli {
    /// Project (else $TF_PROJECT, the project containing cwd, or the only project)
    #[arg(short, long, global = true)]
    project: Option<String>,
    /// Author of entries: you, main, lead, worker(sonnet) T-1.2 … (else $TF_AS, default: you)
    #[arg(long = "as", global = true)]
    author: Option<String>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum ProjectCmd {
    /// Hide a project: its sessions stop, no leads start, its data stays where it is (undo: restore)
    Archive {
        name: String,
        /// Don't ask
        #[arg(short, long)]
        yes: bool,
    },
    /// Bring an archived project back
    Restore { name: String },
    /// Show or change one project's settings: tf project settings [name] [key=value…]
    Settings {
        /// Project name (optional), then key=value pairs
        args: Vec<String>,
        /// Remove a setting: back to the general or built-in default
        #[arg(long)]
        unset: Vec<String>,
        /// With path=: don't ask before stopping the project's sessions
        #[arg(long)]
        yes: bool,
    },
    /// Remove a project from tf: its sessions stop and its tf data moves to $TASKFLOW_HOME/removed/ (the repo folder is untouched)
    Remove {
        name: String,
        /// Don't ask
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a project: tf init <name> <path>
    Init { name: String, path: String },
    /// List projects
    Projects {
        /// List only archived projects, with the date
        #[arg(long)]
        archived: bool,
    },
    /// Manage projects: tf project settings | archive | restore | remove
    Project {
        #[command(subcommand)]
        action: ProjectCmd,
    },
    /// Show or change the general settings (all projects): tf settings [key=value…]
    Settings {
        args: Vec<String>,
        /// Remove a setting: back to the built-in default
        #[arg(long)]
        unset: Vec<String>,
    },
    /// New task (into Backlog) or subtask (--parent)
    New {
        title: String,
        /// Description; "-" reads stdin
        #[arg(short, long, default_value = "", allow_hyphen_values = true)]
        desc: String,
        #[arg(long)]
        parent: Option<String>,
        /// Comma-separated blockers: T-1,T-2
        #[arg(long, value_delimiter = ',')]
        blocked_by: Vec<String>,
        /// Initial status (default backlog; todo for subtasks)
        #[arg(long)]
        status: Option<String>,
        /// Lead model (task) or worker model (subtask)
        #[arg(long)]
        model: Option<String>,
        /// Task during which this one was found
        #[arg(long)]
        found_in: Option<String>,
        /// Branch the work starts from and the PR targets (unset = the repo's default branch)
        #[arg(long)]
        base: Option<String>,
        /// Comma-separated repos of the project this task works in (default: all of them)
        #[arg(long, value_delimiter = ',')]
        repos: Vec<String>,
    },
    /// Project board
    Ls {
        /// Show Backlog and closed tasks in full
        #[arg(short, long)]
        all: bool,
        /// List only archived tasks (closed more than archive_after working days ago)
        #[arg(long)]
        archived: bool,
    },
    /// Bring an archived task back into the lists
    Unarchive { id: String },
    /// Task card
    Show { id: String },
    /// Approximate cost and tokens of lead runs, per task and in total
    Usage,
    /// Check the setup (several accounts: shared <config_dir>/projects); `tf help accounts` explains it
    Doctor,
    /// Timing trace: slowest operations, totals, and the tree of the slowest one
    Trace {
        /// Only the last … (500ms, 30s, 15m, 2h, 1d)
        #[arg(long, default_value = "1h")]
        since: String,
        /// Only operations at least this slow
        #[arg(long, default_value = "100ms")]
        slow: String,
        /// Only this operation (accept, reject, git.fetch, …)
        #[arg(long)]
        op: Option<String>,
    },
    /// Help for diagnosing problems
    Debug {
        #[command(subcommand)]
        action: DebugCmd,
    },
    /// Tool usage by role (lead, workers, other subagents, delivery)
    Stats {
        #[command(subcommand)]
        action: StatsCmd,
    },
    /// Backlog → ToDo
    Todo { ids: Vec<String> },
    /// Pause: a running lead stops at a safe point, then the task goes to Backlog (resume: tf todo)
    Pause { ids: Vec<String> },
    /// Change status: tf mv T-1 review [--note "…"]. Targets: backlog, todo, in_progress, needs_input,
    /// impediment, review, done, failed, cancelled (case-insensitive; "In progress" works); also
    /// accept, reject, close, pause, reopen. Uses the same rules as `tf todo/pause/accept/reject/close/reopen`.
    #[command(visible_alias = "move")]
    Mv {
        id: String,
        status: String,
        #[arg(long)]
        note: Option<String>,
        /// Skip the transition check
        #[arg(long)]
        force: bool,
    },
    /// Ask the human a question (lead): → Needs input
    Ask {
        id: String,
        #[arg(allow_hyphen_values = true)]
        question: String,
    },
    /// Hand the task to a Chrome account (lead): write the Hand-off section first, then stop
    NeedChrome {
        id: String,
        /// why the browser is needed, and which sites
        #[arg(allow_hyphen_values = true)]
        why: String,
    },
    /// Answer questions: Needs input → In Progress
    Answer {
        id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Accept a review: → Done (outcome success) or Failed (outcome failed)
    Accept { id: String },
    /// Close a task without doing it: → Cancelled (not from In Progress: pause it first)
    Close {
        id: String,
        /// why (goes to History)
        #[arg(long, allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// Reopen a Done / Failed / Cancelled task: → Review (default; Cancelled: Backlog), ToDo or Backlog
    Reopen {
        id: String,
        #[arg(long)]
        to: Option<String>,
        /// What to do next / why (goes to History, the lead reads it)
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove a closed task's copy (workspace: copy); the branch tf/T-N is kept
    Cleanup {
        id: String,
        #[arg(long)]
        force: bool,
    },
    /// Create the copies (worktrees) of the repos chosen with `tf set T-N repos=a,b` and print the work path
    Workspace { id: String },
    /// Send back from review to ToDo with comments
    Reject {
        id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Add a line to History
    Note {
        id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Add a line to Decisions
    Decide {
        id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Frontmatter fields: tf set T-1 risk=medium outcome=success
    Set {
        id: String,
        #[arg(required = true)]
        pairs: Vec<String>,
    },
    /// Edit a task: tf edit T-1 [--title ..] [--desc .. ("-" reads stdin)] [--model opus|sonnet|haiku] [--effort default|low|medium|high|xhigh|max]
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// New Description text (model and effort: only in Backlog / ToDo)
        #[arg(long, allow_hyphen_values = true)]
        desc: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// Base branch: the work starts from origin/<base> and the PR targets it ("" = the repo's default branch)
        #[arg(long)]
        base: Option<String>,
        /// Browser for the lead: off | chrome (Claude in Chrome); "" = the project's setting
        #[arg(long)]
        browser: Option<String>,
    },
    /// Replace a card section: tf section T-1 Acceptance "- [ ] …" ("-" reads stdin)
    Section {
        id: String,
        name: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Tasks ready for a lead (ToDo, all blockers Done)
    Ready,
    /// Run the task's lead now (headless claude -p), streaming what it does
    Run {
        id: String,
        /// Delivery phase: run delivery.after_accept for an accepted task
        #[arg(long)]
        deliver: bool,
        /// Lead model (default: the task's lead_model)
        #[arg(long)]
        model: Option<String>,
        /// Run even if the status or blockers say there is nothing to do
        #[arg(long)]
        force: bool,
        /// Print the claude command instead of running it
        #[arg(long)]
        dry_run: bool,
        /// Don't stream events (the log is written anyway)
        #[arg(short, long)]
        quiet: bool,
        /// Start a new lead session instead of continuing the task's last one
        #[arg(long)]
        fresh: bool,
    },
    /// Encrypted backup of ~/.taskflow (to the hub when logged in, else a local folder)
    Backup(backup::BackupArgs),
    /// tf-hub: log in with a machine token, log out, show status
    Hub {
        #[command(subcommand)]
        action: hub::HubCmd,
    },
    /// Check now whether a newer tf release exists (also done once a day in the background)
    UpdateCheck,
    /// Install the latest release (checks its sha256, replaces this binary); then run `tf restart`
    Update {
        /// Only check whether a newer release exists
        #[arg(long)]
        check: bool,
        /// Replace a build made from source
        #[arg(long)]
        force: bool,
    },
    /// After installing a new tf: restart the dispatcher and the session server so they run it
    Restart {
        /// Only print what would be done
        #[arg(long)]
        dry_run: bool,
        /// Shut the session server down even if a session is busy (background commands stop too)
        #[arg(long)]
        force: bool,
        /// Shut it down although sessions run background commands (those stop for good); busy sessions still skip it
        #[arg(long)]
        stop_background: bool,
    },
    /// The dispatcher: starts leads when tasks are ready
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
    /// Main sessions (interactive claude per project, kept alive by tf server)
    Session {
        #[command(subcommand)]
        action: SessionCmd,
    },
    /// The background server that holds main sessions (started by the TUI on demand)
    #[command(hide = true)]
    Server,
    /// Readable log of a lead run: who (lead / which subagent) did what
    Log {
        id: String,
        /// Run number (default: the last)
        #[arg(long)]
        run: Option<usize>,
        /// Print the raw .jsonl path only
        #[arg(long)]
        raw: bool,
    },
}

#[derive(Subcommand)]
enum DebugCmd {
    /// One .tar.gz to send: trace slice, version, OS, settings (no card text, prompts or arguments)
    Bundle {
        /// How much of the trace to include
        #[arg(long, default_value = "2h")]
        since: String,
        /// Also put it into the stats repo under debug/<machine>/
        #[arg(long)]
        push: bool,
        /// Folder for the file (default: ~/Desktop)
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum StatsCmd {
    /// Table of tools per role (calls) and the tools each role never used. Project: -p, else the current one
    Tools {
        /// All projects
        #[arg(long)]
        all: bool,
        /// Only runs since this date (YYYY-MM-DD, UTC)
        #[arg(long)]
        since: Option<String>,
        /// Rebuild the stored stats from the run logs first
        #[arg(long)]
        rebuild: bool,
    },
    /// Copy the stats into the stats repo (`stats_repo` in ~/.taskflow/config.yml) and push
    Push,
}

#[derive(Subcommand)]
enum SessionCmd {
    /// Running sessions (project, name, pid)
    Ls,
    /// Stop a project's session (default main; the next open resumes the conversation)
    Kill {
        project: String,
        #[arg(long, default_value = session::MAIN)]
        name: String,
    },
    /// Restart a running session (stop it, start `claude --resume` with the same id); --all: every running one.
    /// In a terminal it asks first when a session is busy or runs a background command (that one is stopped
    /// for good); without a terminal it does not ask and says what was cut or stopped
    Restart {
        project: Option<String>,
        /// extra session name (default main)
        name: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Add an extra session to a project (no name = "session N")
    New {
        project: String,
        name: Option<String>,
        /// Adopt an existing claude conversation (its id, from any folder) instead of a new one
        #[arg(long)]
        resume: Option<String>,
    },
    /// Make an existing claude conversation the project's main session (the old main is kept
    /// as an extra "main (old)" when it has a transcript; a running main is stopped)
    AdoptMain {
        project: String,
        id: String,
        /// Don't ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Called by claude's SessionStart hook: records the live conversation id (JSON on stdin)
    #[command(hide = true)]
    Track,
    /// Print the shell command that continues a session outside tf (extra session name; default main)
    Cmd { project: String, name: Option<String> },
    /// Rename an extra session
    Rename { project: String, from: String, to: String },
    /// Close an extra session: stop it and forget it (main can't be closed)
    Close { project: String, name: String },
    /// Stop the server and all sessions
    Shutdown,
    /// Debug: attach, optionally send keys ("\r" = enter), print the screen
    #[command(hide = true)]
    Dump {
        project: String,
        #[arg(long, default_value = session::MAIN)]
        name: String,
        #[arg(long)]
        keys: Option<String>,
        #[arg(long, default_value_t = 3.0)]
        wait: f64,
        #[arg(long, default_value_t = 100)]
        cols: u16,
        #[arg(long, default_value_t = 30)]
        rows: u16,
    },
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run the dispatcher in the foreground
    Run,
    /// Start the dispatcher in the background (until stop, logout or reboot)
    Start,
    /// Stop a dispatcher started with start
    Stop,
    /// Install as a launchd agent (starts at login, keeps running)
    Install,
    /// Remove the launchd agent
    Uninstall,
    /// Is it running, and which leads are running now
    Status,
}

fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// An explicit `--as` that names a different author than the environment's role. `--as main` in a
/// main session (TF_AS=main) or `--as lead` in a lead run is the same as no `--as`.
fn explicit_author(cli: &Cli) -> Option<String> {
    let a = cli.author.as_ref()?;
    match std::env::var("TF_AS") {
        Ok(env) if env == *a => None,
        _ => Some(a.clone()),
    }
}

/// History author: main session `main(<name>)`, plain claude `claude(<folder>)`, a lead run its role,
/// otherwise `you`. An explicit different `--as` wins.
fn author(cli: &Cli) -> String {
    if let Some(a) = explicit_author(cli) {
        return a;
    }
    match std::env::var("TF_AS") {
        Ok(a) if a == "lead" => a,
        Ok(a) if a != "main" => a,
        // the ticket's project decides whether a session is named with its own
        _ => origin::detect_here(&tf_core::find_project(cli.project.as_deref()).map(|p| p.name).unwrap_or_default()).author.unwrap_or_else(
            || match std::env::var("TF_AS") {
                Ok(a) => a,
                Err(_) => "you".into(),
            },
        ),
    }
}

/// Inside a lead run (TF_AS=lead, TF_TASK set): the task a new card is filed for (`--found-in`,
/// `--parent`, else the lead's own), its `created_by` with ` · via T-N`, and the History author:
/// `<origin> via T-N lead`, or `<--as author> for <origin>` for a worker/reviewer. `--as` never
/// suppresses this; it only picks the History author.
fn lead_filing(cli: &Cli, t: &Tracker, link: Option<&str>) -> Option<(String, String)> {
    if std::env::var("TF_AS").ok().as_deref() != Some("lead") {
        return None;
    }
    let own = env_nonempty("TF_TASK")?;
    let project = &t.project.name;
    let src = link.map(normalize_id).unwrap_or_else(|| own.clone());
    let sid = env_nonempty("CLAUDE_SESSION_ID").or_else(|| env_nonempty("CLAUDE_CODE_SESSION_ID"));
    let inherited = t.get(&src).ok().and_then(|c| c.front.get("created_by")).filter(|s| !s.trim().is_empty());
    let (created, origin) = match inherited {
        Some(c) => {
            let c = ops::real_author(&c, &session::known_sessions());
            let first = c.split(" · ").next().unwrap_or("");
            let (own, name) = first.split_once('/').unwrap_or((project, first));
            let origin = match name {
                n if n.starts_with("T-") => format!("lead({n})"),
                n if own == project => format!("main({n})"),
                n => format!("main({own}/{n})"),
            };
            (format!("{c} · via {src}"), origin)
        }
        None => {
            let c = match &sid {
                Some(id) => format!("{project}/{src} · claude {id}"),
                None => format!("{project}/{src}"),
            };
            (c, format!("lead({src})"))
        }
    };
    let hist = match cli.author.as_deref() {
        Some(a) if a != "lead" => format!("{a} for {origin}"),
        _ => format!("{origin} via {src} lead"),
    };
    Some((created, hist))
}

/// Which session is filing, never empty: in a lead run see `lead_filing`; else main session, plain
/// claude or plain shell (`origin::detect_here`). `--as` only changes the History author.
fn created_by(cli: &Cli, t: &Tracker, link: Option<&str>) -> String {
    if let Some((c, _)) = lead_filing(cli, t, link) {
        return c;
    }
    origin::detect_here(&t.project.name).created_by
}

fn stdin_if_dash(s: &str) -> Result<String> {
    if s == "-" {
        let mut b = String::new();
        std::io::stdin().read_to_string(&mut b)?;
        Ok(b)
    } else {
        Ok(s.to_string())
    }
}

/// A y/N question on the terminal; without one the command must be given `--yes`.
fn confirm(no_tty: &str, question: &str, declined: &str) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("{no_tty}");
    }
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        bail!("{declined}");
    }
    Ok(())
}

fn tracker(cli: &Cli) -> Result<Tracker> {
    Tracker::load(find_project(cli.project.as_deref())?)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("tf: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // `tf -V` says when a newer release is known (from the cache; no request is made)
    if std::env::args().nth(2).is_none() && matches!(std::env::args().nth(1).as_deref(), Some("-V" | "--version")) {
        println!("tf {}{}", env!("TF_VERSION"), update::version_suffix());
        return Ok(());
    }
    if std::env::args().nth(3).is_none() {
        let a: Vec<String> = std::env::args().skip(1).collect();
        match a.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["help", "accounts"] => {
                print!("{}", accounts::HELP);
                return Ok(());
            }
            ["doctor"] => {
                if !accounts::doctor() {
                    std::process::exit(1);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    let cli = Cli::parse();
    let who = author(&cli);
    tf_core::trace::init(match &cli.cmd {
        None if std::io::IsTerminal::is_terminal(&std::io::stdout()) && std::io::IsTerminal::is_terminal(&std::io::stdin()) => "tui",
        Some(Cmd::Daemon { .. }) => "daemon",
        Some(Cmd::Server) => "server",
        Some(Cmd::Run { .. }) => "run",
        _ => "cli",
    });
    // plain CLI commands die quietly on a closed pipe (`tf ls | head`) instead of panicking in println!;
    // the long-lived processes (daemon, server, run, TUI) keep SIGPIPE ignored
    if !matches!(&cli.cmd, Some(Cmd::Daemon { .. } | Cmd::Server | Cmd::Run { .. }))
        && !(cli.cmd.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdout()))
    {
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    let Some(cmd) = &cli.cmd else {
        use std::io::IsTerminal;
        if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
            // not interactive (pipe, script): print the board instead
            ops::archive_all(&who);
            ls(&tracker(&cli)?, false);
            return Ok(());
        }
        ops::archive_all(&who);
        return tui::open(cli.project.as_deref());
    };
    match cmd {
        Cmd::Init { name, path } => {
            let p = store::init_project(name, path)?;
            println!("project {} → {}", p.name, p.dir.join("PROJECT.md").display());
        }
        Cmd::Project { action: ProjectCmd::Archive { name, yes } } => {
            let p = tf_core::find_project(Some(name))?;
            if let Some(why) = ops::remove_blocker(&Tracker::load(p.clone())?) {
                bail!("{why}");
            }
            if !yes {
                confirm(
                    "archive stops the project's sessions and hides it; pass --yes to confirm",
                    &format!("Archive project {name}? Its sessions and terminals stop (undo: tf project restore {name})."),
                    "not archived",
                )?;
            }
            // run from the project's own terminal, stopping it hangs this process up: keep going
            // until every one is stopped, and don't panic when the output is gone
            unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
            ops::archive_project(name)?;
            let _ = writeln!(std::io::stdout(), "project {name} archived; bring it back with: tf project restore {name}");
        }
        Cmd::Project { action: ProjectCmd::Settings { args, unset, yes } } => {
            let ask = |no_tty: &str, question: &str| confirm(no_tty, question, "folder not changed");
            let ask: Option<settings_cli::Confirm> = if *yes { None } else { Some(&ask) };
            settings_cli::run_project(args, unset, cli.project.as_deref(), &who, ask, &mut std::io::stdout())?
        }
        Cmd::Settings { args, unset } => settings_cli::run_general(args, unset, &mut std::io::stdout())?,
        Cmd::Project { action: ProjectCmd::Restore { name } } => {
            ops::restore_project(name)?;
            println!("project {name} restored; its sessions start when you open them");
        }
        Cmd::Project { action: ProjectCmd::Remove { name, yes } } => {
            let p = tf_core::find_any_project(name)?;
            if let Some(why) = ops::remove_blocker(&Tracker::load(p.clone())?) {
                bail!("{why}");
            }
            if !yes {
                confirm(
                    "remove stops the project's sessions and takes it off the list; pass --yes to confirm",
                    &format!(
                        "Remove project {}? Its sessions and terminals stop; its tasks and runs move to {}/removed/ (the repo folder is not touched).",
                        p.name,
                        store::home().display()
                    ),
                    "not removed",
                )?;
            }
            // as in archive: stopping the project's own terminal hangs this process up
            unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
            let dest = ops::remove_project(name)?;
            let _ = writeln!(
                std::io::stdout(),
                "project {name} removed; its data is in {} (move it back to projects/ to restore)",
                dest.display()
            );
        }
        Cmd::Projects { archived: true } => {
            for p in list_all_projects()? {
                if let Some(date) = p.archived() {
                    let path = p.path.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
                    println!("{}\tarchived {date}\t{path}", p.name);
                }
            }
        }
        Cmd::Projects { archived: false } => {
            for p in list_projects()? {
                let t = Tracker::load(p.clone())?;
                let att = t.tasks().filter(|c| needs_you(c)).count();
                let mark = if att > 0 { format!(" ●{att}") } else { String::new() };
                let path = p.path.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
                println!("{}{mark}\t{path}", p.name);
            }
        }
        Cmd::New { title, desc, parent, blocked_by, status, model, found_in, base, repos } => {
            let mut t = tracker(&cli)?;
            let mut new_repos: Vec<String> = repos.iter().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            if new_repos.len() > 1 && new_repos.iter().any(|x| x == run::REPOS_NONE) {
                bail!("repos: `none` cannot be combined with repo names");
            }
            if let Some(all) = run::project_repo_names(&t.project) {
                new_repos = run::canon_repos(&all, &new_repos).map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            let link = found_in.clone().or(parent.clone());
            let id = t.create(NewTask {
                title: title.clone(),
                description: stdin_if_dash(desc)?,
                parent: parent.as_deref().map(normalize_id),
                blocked_by: blocked_by.clone(),
                status: status.clone(),
                model: model.clone(),
                found_in: found_in.as_deref().map(normalize_id),
                base: base.as_deref().map(ops::clean_base).transpose()?.filter(|b| !b.is_empty()),
                repos: new_repos,
                author: lead_filing(&cli, &t, link.as_deref()).map(|x| x.1).unwrap_or(who),
                created_by: created_by(&cli, &t, link.as_deref()),
            })?;
            println!("{id}");
        }
        Cmd::Ls { all, archived } => {
            ops::archive_all(&who);
            let t = tracker(&cli)?;
            if *archived {
                ls_archived(&t);
            } else {
                ls(&t, *all);
            }
        }
        Cmd::Unarchive { id } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::unarchive(&mut t, id, &who)?);
        }
        Cmd::Show { id } => show(&tracker(&cli)?, id)?,
        Cmd::Trace { since, slow, op } => diag::trace_cmd(since, slow, op.as_deref())?,
        Cmd::Debug { action: DebugCmd::Bundle { since, push, out } } => diag::bundle(since, *push, out.clone())?,
        Cmd::Doctor => {
            if !accounts::doctor() {
                std::process::exit(1);
            }
        }
        Cmd::Usage => usage_cmd(&tracker(&cli)?),
        Cmd::Stats { action } => match action {
            StatsCmd::Tools { all, since, rebuild } => {
                let ps = if *all { list_projects()? } else { vec![find_project(cli.project.as_deref())?] };
                stats::tools(ps, since.as_deref(), *rebuild)?
            }
            StatsCmd::Push => stats::push(list_all_projects()?)?,
        },
        Cmd::Todo { ids } => {
            let mut t = tracker(&cli)?;
            for id in ids {
                println!("{}", ops::todo(&mut t, id, &who)?);
            }
        }
        Cmd::Pause { ids } => {
            let mut t = tracker(&cli)?;
            for id in ids {
                println!("{}", ops::pause(&mut t, id, &who)?);
            }
        }
        Cmd::Mv { id, status, note, force } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::mv(&mut t, id, status, &who, note.as_deref(), *force)?);
        }
        Cmd::Ask { id, question } => {
            let mut t = tracker(&cli)?;
            let id = normalize_id(id);
            let c = t.get_mut(&id)?;
            c.append("Questions", &format!("- [{} {who}] {question}", now_short()));
            t.save(&id)?;
            if t.get(&id)?.parent().is_none() && t.get(&id)?.status() != "needs_input" {
                change_status(&mut t, &id, "needs_input", &who, Some("question"), true)?;
            }
            println!("{id} → Needs input");
        }
        Cmd::NeedChrome { id, why } => {
            let mut t = tracker(&cli)?;
            println!("{}", handoff::need_chrome(&mut t, id, why, &who, &accounts::load().0)?);
        }
        Cmd::Answer { id, text } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::answer(&mut t, id, &stdin_if_dash(text)?, &who)?);
        }
        Cmd::Accept { id } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::accept(&mut t, id, &who)?);
        }
        Cmd::Close { id, reason } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::close(&mut t, id, reason.as_deref(), &who)?);
        }
        Cmd::Reopen { id, to, note } => {
            let mut t = tracker(&cli)?;
            let was_cancelled = t.get(&normalize_id(id)).is_ok_and(|c| c.status() == "cancelled");
            let to = to.as_deref().unwrap_or(if was_cancelled { "backlog" } else { "review" });
            println!("{}", ops::reopen(&mut t, id, to, &who, note.as_deref())?);
        }
        Cmd::Workspace { id } => {
            let t = tracker(&cli)?;
            let w = run::make_workspace(&t, id)?;
            println!("{}", w.display());
        }
        Cmd::Cleanup { id, force } => {
            let t = tracker(&cli)?;
            let msgs = run::cleanup_copy(&t, id, *force)?;
            if msgs.is_empty() {
                println!("{id}: no copy to clean up");
            }
            for m in msgs {
                println!("{m}");
            }
        }
        Cmd::Reject { id, text } => {
            let mut t = tracker(&cli)?;
            println!("{}", ops::reject(&mut t, id, &stdin_if_dash(text)?, &who)?);
        }
        Cmd::Note { id, text } => {
            let mut t = tracker(&cli)?;
            let id = normalize_id(id);
            hist(t.get_mut(&id)?, &who, stdin_if_dash(text)?.trim());
            t.save(&id)?;
        }
        Cmd::Decide { id, text } => {
            let mut t = tracker(&cli)?;
            let id = normalize_id(id);
            let line = format!("- {} {who}: {}", now_short(), stdin_if_dash(text)?.trim());
            t.get_mut(&id)?.append("Decisions", &line);
            t.save(&id)?;
        }
        Cmd::Set { id, pairs } => {
            let mut t = tracker(&cli)?;
            let id = normalize_id(id);
            let old_risk = t.get(&id)?.front.get("risk").unwrap_or_default();
            let proj = t.project.clone();
            let c = t.get_mut(&id)?;
            for p in pairs {
                let Some((k, v)) = p.split_once('=') else { bail!("expected key=value: {p}") };
                match k {
                    "id" | "parent" => bail!("{k} cannot be changed"),
                    "status" => bail!("change status with tf mv"),
                    "repos" => {
                        let mut l: Vec<String> = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                        if l.len() == 1 && l[0] == "all" {
                            l = vec!["*".into()]; // an explicit "all": the lead has chosen, nothing is left to choose
                        }
                        if l.len() > 1 && l.iter().any(|x| x == run::REPOS_NONE) {
                            bail!("repos: `none` cannot be combined with repo names");
                        }
                        if let Some(all) = run::project_repo_names(&proj) {
                            l = run::canon_repos(&all, &l).map_err(|e| anyhow::anyhow!("{e}"))?;
                        }
                        c.front.set_list(k, &l)
                    }
                    "blocked_by" => {
                        let l: Vec<String> = v.split(',').filter(|s| !s.trim().is_empty()).map(normalize_id).collect();
                        c.front.set_list(k, &l)
                    }
                    _ => c.front.set(k, v),
                }
            }
            // auto model selection: the lead's first risk rating may pick another model / effort
            if who == "lead"
                && old_risk.is_empty()
                && pairs.iter().any(|p| p.starts_with("risk=") && p.len() > 5)
                && auto::is_on(&t.project.card.front)
            {
                let c = t.get(&id)?;
                let (using, now) = (c.front.get("lead_using").unwrap_or_default(), auto::pick(&t.project.card.front, &c.front, None));
                if !using.is_empty() && using != now.key() {
                    let risk = c.front.get("risk").unwrap_or_default();
                    let c = t.get_mut(&id)?;
                    c.front.set_raw("model_switch", "yes");
                    c.append("History", &format!("- {} tf: risk {risk} → {} (auto)", now_short(), now.label().trim_end_matches(" (auto)")));
                    println!("MODEL CHANGES: risk {risk} → lead {} (was {using}). Change no file: end your run now; tf continues this session on it.", now.label());
                }
            }
            t.save(&id)?;
        }
        Cmd::Edit { id, title, desc, model, effort, base, browser } => {
            if title.is_none() && desc.is_none() && model.is_none() && effort.is_none() && base.is_none() && browser.is_none() {
                bail!("nothing to edit: give --title, --desc, --model, --effort, --base or --browser");
            }
            let mut t = tracker(&cli)?;
            let desc = desc.as_deref().map(stdin_if_dash).transpose()?;
            let e = ops::TaskEdit {
                title: title.clone(),
                desc,
                model: model.clone(),
                effort: effort.clone(),
                base: base.clone(),
                browser: browser.clone(),
                repos: None,
                expect_desc: None,
            };
            println!("{}", ops::edit_task(&mut t, id, &e, &author(&cli))?);
        }
        Cmd::Section { id, name, text } => {
            let mut t = tracker(&cli)?;
            let id = normalize_id(id);
            t.get_mut(&id)?.set_section(name, &stdin_if_dash(text)?);
            t.save(&id)?;
        }
        Cmd::Run { id, deliver, model, force, dry_run, quiet, fresh } => run::run(
            tracker(&cli)?,
            id,
            run::RunOpts { deliver: *deliver, force: *force, model: model.clone(), dry_run: *dry_run, quiet: *quiet, fresh: *fresh },
        )?,
        Cmd::Backup(args) => backup::run(args)?,
        Cmd::Hub { action } => hub::run(action)?,
        Cmd::UpdateCheck => update::run_cli(),
        Cmd::Update { check, force } => update::run_update(*check, *force).map_err(|e| anyhow::anyhow!(e))?,
        Cmd::Restart { dry_run, force, stop_background } => restart::run(*dry_run, *force, *stop_background)?,
        Cmd::Daemon { action } => match action {
            DaemonCmd::Run => daemon::run_forever()?,
            DaemonCmd::Start => println!("tf daemon running (pid {}); ToDo tasks start on their own", daemon::start()?.0),
            DaemonCmd::Stop => {
                daemon::stop()?;
                println!("tf daemon stopped; running leads keep going until they finish");
            }
            DaemonCmd::Install => daemon::install()?,
            DaemonCmd::Uninstall => daemon::uninstall()?,
            DaemonCmd::Status => daemon::status()?,
        },
        Cmd::Server => session::serve()?,
        Cmd::Session { action } => match action {
            SessionCmd::Ls => session::list()?,
            SessionCmd::Track => {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s);
                session::track_from_hook(&s);
            }
            SessionCmd::Kill { project, name } => session::kill(project, name)?,
            SessionCmd::Restart { all: true, .. } => session::restart_all()?,
            SessionCmd::Restart { project: Some(p), name, .. } => session::restart(p, name.as_deref().unwrap_or(session::MAIN))?,
            SessionCmd::Restart { project: None, .. } => anyhow::bail!("give a project, or --all"),
            SessionCmd::New { project, name, resume } => {
                if let Some(id) = resume {
                    if session::outside_writer(id) {
                        eprintln!("tf: warning: a claude process outside tf seems to be running conversation {id}; two writers can clash");
                    }
                }
                let n = session::create_extra(project, name.as_deref(), resume.as_deref())?;
                println!("{project}: session '{n}' added (starts when first opened)");
            }
            SessionCmd::AdoptMain { project, id, yes } => {
                use std::io::IsTerminal;
                if !yes {
                    if !std::io::stdin().is_terminal() {
                        bail!("adopt-main stops the running main session; pass --yes to confirm");
                    }
                    eprint!("{project}: make conversation {id} the main session? A running main is stopped. [y/N] ");
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    if !matches!(answer.trim(), "y" | "Y" | "yes") {
                        bail!("not changed");
                    }
                }
                if session::outside_writer(id) {
                    eprintln!("tf: warning: a claude process outside tf seems to be running conversation {id}; two writers can clash");
                }
                match session::adopt_main(project, id)? {
                    Some(kept) => println!("{project}: main session is now {id} (old main kept as '{kept}')"),
                    None => println!("{project}: main session is now {id}"),
                }
            }
            SessionCmd::Cmd { project, name } => {
                println!("{}", session::resume_command(project, name.as_deref().unwrap_or(session::MAIN))?)
            }
            SessionCmd::Rename { project, from, to } => {
                session::rename_extra(project, from, to)?;
                println!("{project}: '{from}' renamed to '{}'", to.trim());
            }
            SessionCmd::Close { project, name } => {
                session::close_extra(project, name)?;
                println!("{project}: session '{name}' closed");
            }
            SessionCmd::Shutdown => session::shutdown()?,
            SessionCmd::Dump { project, name, keys, wait, cols, rows } => {
                session::dump(project, name, keys.as_deref(), *wait, *cols, *rows)?
            }
        },
        Cmd::Log { id, run: n, raw } => run::log(&tracker(&cli)?, id, *n, *raw)?,
        Cmd::Ready => {
            let t = tracker(&cli)?;
            for c in t.ready() {
                println!("{}\t{}", c.id(), c.title());
            }
        }
    }
    Ok(())
}

/// Waiting for the human: Needs input, Impediment, Review, or a failed delivery.
fn needs_you(c: &Card) -> bool {
    ATTENTION.contains(&c.status().as_str()) || c.front.get("delivered").as_deref() == Some("failed")
}

fn blockers_str(t: &Tracker, c: &Card) -> String {
    let ob = t.open_blockers(c);
    if ob.is_empty() {
        return String::new();
    }
    let s: Vec<_> = ob
        .iter()
        .map(|(b, s)| match s.as_str() {
            "failed" => format!("{b} ✗failed"),
            "cancelled" => format!("{b} ✕blocker cancelled"),
            "missing" => format!("{b} ?missing"),
            _ => b.clone(),
        })
        .collect();
    format!("⛔ {}  ", s.join(", "))
}

fn last_question(c: &Card) -> String {
    c.section("Questions")
        .and_then(|s| s.lines().rev().find(|l| l.starts_with("- [")).map(String::from))
        .map(|l| l.split_once("] ").map(|x| x.1).unwrap_or("").to_string())
        .unwrap_or_default()
}

fn impediment_reason(c: &Card) -> String {
    c.section("History")
        .and_then(|s| s.lines().rev().find_map(|l| l.split_once("→ Impediment: ").map(|(_, r)| r.to_string())))
        .unwrap_or_default()
}

fn ls(t: &Tracker, all: bool) {
    let tasks: Vec<&Card> = t.listed().collect();
    let n_archived = t.archived().count();
    let by = |s: &str| tasks.iter().filter(|c| c.status() == s).copied().collect::<Vec<_>>();
    println!("{}", t.project.name);

    let att: Vec<&Card> = tasks.iter().filter(|c| needs_you(c)).copied().collect();
    if !att.is_empty() {
        println!("\nWAITING FOR YOU");
        for c in att {
            let s = c.status();
            let extra = match s.as_str() {
                "needs_input" => last_question(c),
                "impediment" => impediment_reason(c),
                "done" => format!("delivery failed (tf log {id}; fix it, then tf set {id} delivered= to retry)", id = c.id()),
                "review" => match c.front.get("outcome").as_deref() {
                    Some("success") => "succeeded".into(),
                    Some("failed") => "failed".into(),
                    _ => "no outcome set".into(),
                },
                _ => String::new(),
            };
            let extra = if extra.is_empty() { String::new() } else { format!(" · {extra}") };
            println!("  {} {:<6} {:<12} {}{}", model::icon(&s), c.id(), model::label(&s), c.title(), extra);
        }
    }

    let prog = by("in_progress");
    if !prog.is_empty() {
        println!("\nIN PROGRESS");
        for c in prog {
            let subs = t.subtree(&c.id());
            let (d, n) = progress(&subs);
            let bar = if n == 0 { "planning".to_string() } else { format!("{d}/{n}") };
            let (lead, bar) = match phase::view(t, c) {
                Some(v) => (v.icon, format!("{bar} {}", v.short)),
                None => ("▶", bar),
            };
            println!("  {lead} {:<6} {:<8} {}", c.id(), bar, c.title());
        }
    }

    let todo = by("todo");
    if !todo.is_empty() {
        println!("\nTODO");
        for c in todo {
            let b = blockers_str(t, c);
            let b = match phase::view(t, c) {
                Some(v) if b.is_empty() => format!("{} {}  ", v.icon, v.short),
                _ if b.is_empty() => "ready  ".into(),
                _ => b,
            };
            println!("  {:<6} {b}{}", c.id(), c.title());
        }
    }

    let backlog = by("backlog");
    if !backlog.is_empty() {
        if all {
            println!("\nBACKLOG");
            for c in backlog {
                println!("  {:<6} {}{}", c.id(), blockers_str(t, c), c.title());
            }
        } else {
            println!("\nBACKLOG ({})  — tf ls -a", backlog.len());
        }
    }

    let (done, failed, cancelled) = (by("done"), by("failed"), by("cancelled"));
    if !done.is_empty() || !failed.is_empty() || !cancelled.is_empty() {
        if all {
            println!("\nCLOSED");
            for c in done.iter().chain(failed.iter()).chain(cancelled.iter()) {
                println!("  {} {:<6} {}", model::icon(&c.status()), c.id(), c.title());
            }
        } else {
            println!("\nCLOSED: done {}, failed {}, cancelled {}", done.len(), failed.len(), cancelled.len());
        }
    }
    if n_archived > 0 {
        println!("\n{n_archived} archived  — tf ls --archived");
    }
    if tasks.is_empty() {
        println!("\n(no tasks yet: tf new \"title\")");
    }
}

fn ls_archived(t: &Tracker) {
    let mut n = 0;
    for c in t.archived() {
        n += 1;
        println!("  {} {:<6} {}  (archived {})", model::icon(&c.status()), c.id(), c.title(), c.front.get("archived").unwrap_or_default());
    }
    if n == 0 {
        println!("(no archived tasks)");
    }
}

fn usage_cmd(t: &Tracker) {
    let (per, total) = usage::project_usage(&t.project.runs_dir());
    for (id, u) in per {
        println!("{id:<8} {}", u.label());
    }
    println!("{:<8} {}", "total", total.label());
    println!("approximate: API-equivalent cost of lead runs and their subagents; the main session is not counted");
}

fn show(t: &Tracker, id: &str) -> Result<()> {
    let c = t.get(id)?;
    print!("{}", c.render());
    if let Some(l) = ops::created_by_label(c, &session::known_sessions()) {
        println!("\n── {l}");
    }
    if let Some(l) = phase::line(t, c) {
        println!("\n── Now: {l}");
    }
    // what ran, by the latest run; a subtask's record is kept with its task
    let models = tf_core::models::Models::load(&t.project.runs_dir().join(c.id().split('.').next().unwrap_or_default()));
    for l in model_lines(t, c, &models) {
        println!("\n── {l}");
    }
    let u = usage::dir_usage(&t.project.runs_dir().join(c.id()));
    if !u.is_empty() {
        println!("\n── Spent (approx.): {}", u.label());
    }
    let subs = t.subtree(&c.id());
    if !subs.is_empty() {
        let (d, n) = progress(&subs);
        println!("\n── Subtasks {d}/{n}");
        for s in subs {
            let depth = s.id().matches('.').count();
            let pad = "  ".repeat(depth);
            let ran = models.worker(&s.id(), &s.front.get("model").unwrap_or_default());
            let model = format!("worker({ran}, {})", worker_effort_label(t));
            let att = s.front.get("attempts").filter(|a| a != "0").map(|a| format!(" attempt {a}")).unwrap_or_default();
            println!("{pad}{} {:<8} {} {}{}{}", model::icon(&s.status()), s.id(), model, blockers_str(t, s), s.title(), att);
        }
    }
    let ob = t.open_blockers(c);
    if !ob.is_empty() {
        println!("\n── Waiting for: {}", blockers_str(t, c));
    }
    Ok(())
}

/// `tf show`'s lines on the lead, the card's own worker (a subtask) and the last reviewer.
fn model_lines(t: &Tracker, c: &tf_core::Card, models: &tf_core::models::Models) -> Vec<String> {
    let auto = c.front.get("lead_using_auto").as_deref() == Some("yes");
    let mut out: Vec<String> = models.lead_label(c.front.get("lead_using").as_deref(), auto).into_iter().collect();
    if let Some(w) = models.workers.get(&c.id()) {
        out.push(format!("worker({}, {})", tf_core::models::display(w), worker_effort_label(t)));
    }
    if c.parent().is_none() {
        out.extend(models.reviewer_label().map(|r| format!("last reviewer {r}")));
    }
    out
}

/// The project's worker effort for display ("default" when unset).
pub fn worker_effort_label(t: &Tracker) -> String {
    t.project.card.front.get("worker_effort").filter(|e| !e.is_empty()).unwrap_or_else(|| "default".into())
}

#[cfg(test)]
mod author_tests {
    use super::*;

    fn card_tracker() -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-author-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        std::fs::write(dir.join("PROJECT.md"), "---\nname: p\n---\n").unwrap();
        std::fs::write(
            dir.join("tasks/T-5.md"),
            "---\nid: T-5\ntitle: \"a\"\nstatus: in_progress\ncreated_by: \"p/s · claude c1\"\n---\n\n## History\n",
        )
        .unwrap();
        std::fs::write(dir.join("tasks/T-6.md"), "---\nid: T-6\ntitle: \"b\"\nstatus: in_progress\n---\n\n## History\n").unwrap();
        let card = tf_core::card::Card::parse(std::path::PathBuf::from("PROJECT.md"), "---\nname: p\n---\n").unwrap();
        Tracker::load(store::Project { name: "p".into(), dir, path: None, card }).unwrap()
    }

    #[test]
    fn author_and_created_by() {
        let _env = crate::test_env::home_lock();
        let t = card_tracker();
        let cli = |a: &[&str]| Cli::parse_from(["tf"].iter().chain(a.iter()));
        std::env::set_var("TF_AS", "main");
        std::env::set_var("TF_SESSION", "s");
        std::env::remove_var("TF_PROJECT");
        std::env::set_var("CLAUDE_SESSION_ID", "x");
        std::env::remove_var("TF_TASK");
        for c in [cli(&[]), cli(&["--as", "main"])] {
            assert_eq!(author(&c), "main(s)");
            assert_eq!(created_by(&c, &t, None), "p/s · claude x");
        }
        let c = cli(&["--as", "you"]);
        assert_eq!(author(&c), "you");
        assert_eq!(created_by(&c, &t, None), "p/s · claude x");
        std::env::set_var("TF_AS", "lead");
        std::env::set_var("TF_TASK", "T-5");
        let c = cli(&["--as", "lead"]);
        assert_eq!(author(&c), "lead");
        assert_eq!(created_by(&c, &t, Some("T-5")), "p/s · claude c1 · via T-5");
        assert_eq!(created_by(&c, &t, None), "p/s · claude c1 · via T-5");
        assert_eq!(created_by(&c, &t, Some("T-6")), "p/T-6 · claude x");
        // worker/reviewer: explicit --as still inherits; History names the real author
        let w = cli(&["--as", "worker(sonnet) T-5.1"]);
        assert_eq!(created_by(&w, &t, Some("T-5")), "p/s · claude c1 · via T-5");
        assert_eq!(lead_filing(&w, &t, Some("T-5")).unwrap().1, "worker(sonnet) T-5.1 for main(s)");
        assert_eq!(lead_filing(&c, &t, Some("T-5")).unwrap().1, "main(s) via T-5 lead");
        assert_eq!(lead_filing(&cli(&[]), &t, Some("T-6")).unwrap().1, "lead(T-6) via T-6 lead");
        // a ticket filed by a session of another project, inherited by a lead here
        std::fs::write(
            t.project.dir.join("tasks/T-7.md"),
            "---\nid: T-7\ntitle: \"c\"\nstatus: in_progress\ncreated_by: \"shop/ideas · claude c2\"\n---\n\n## History\n",
        )
        .unwrap();
        let t = Tracker::load(t.project.clone()).unwrap();
        assert_eq!(lead_filing(&c, &t, Some("T-7")).unwrap().1, "main(shop/ideas) via T-7 lead");
        std::env::remove_var("TF_AS");
        std::env::remove_var("TF_SESSION");
        std::env::remove_var("TF_TASK");
        std::env::remove_var("CLAUDE_SESSION_ID");
    }
}
