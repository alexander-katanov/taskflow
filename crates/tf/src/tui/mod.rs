//! `tf` with no arguments: the interactive board.
//!
//! Layout (like herdr): projects ("spaces") top-left, the selected project's tasks grouped by status
//! bottom-left, and a big right pane with the selected task's card or its lead log. Reads the
//! tracker files directly and re-reads them every second, so changes made by leads, the dispatcher
//! or the CLI show up on their own.

mod card;
mod data;
mod draw;
mod form;
mod input;
mod keymap;
mod keys;
mod layout;
mod mouse;
mod overlay;
mod picker;
mod sessions;
mod settings;
#[cfg(test)]
mod tests;
mod toolsui;

use self::{card::*, data::*, draw::*, form::*, input::*, layout::*, overlay::*, picker::*, sessions::*, toolsui::*};
use crate::adapters::{Procs, RealProcs};
use crate::dispatch_events::{self, DispAction, Dot};
use crate::session::{self, Attached};
use crate::{blockers_str, daemon, impediment_reason, last_question, ops, run};
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use tf_core::model::{self, ATTENTION};
use tf_core::store::{self, progress};
use tf_core::{list_projects, Card, NewTask, Project, Tracker};

const REFRESH: Duration = Duration::from_secs(1);
/// An action that blocks the UI this long is logged as `tui.stall`.
const STALL: Duration = Duration::from_millis(300);

/// Runs beside a blocking action: after 300 ms it writes "working… (what)" on the bottom row, by
/// hand since the UI thread is busy. Returns whether it wrote anything (the screen then needs a repaint).
fn working_line(stop: &std::sync::atomic::AtomicBool) -> bool {
    use std::io::Write;
    use std::sync::atomic::Ordering::Relaxed;
    let began = Instant::now();
    let mut shown = false;
    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(30));
        if began.elapsed() < STALL {
            continue;
        }
        let rows = ratatui::crossterm::terminal::size().map(|s| s.1).unwrap_or(24).max(1);
        let what = tf_core::trace::current_label().map(|l| format!(" ({l})")).unwrap_or_default();
        let mut o = std::io::stdout();
        let _ = write!(o, "\x1b7\x1b[{rows};1H\x1b[7m working…{what} \x1b[0m\x1b[K\x1b8");
        let _ = o.flush();
        shown = true;
        std::thread::sleep(Duration::from_millis(120));
    }
    shown
}
const WHO: &str = "you";
/// Editable project settings: key and its choices (empty: a number).
const SOUND: &str = "/System/Library/Sounds/Glass.aiff";

/// The terminal reports modified Enter (shift+enter) apart from plain Enter.
static KBD_ENHANCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn open(project: Option<&str>) -> Result<()> {
    let mut app = App::new(project)?;
    if let Some(w) = crate::accounts::projects_warnings(&app.accounts.0).first() {
        app.flash(format!("{w} (tf doctor)"), true);
    }
    let mut term = ratatui::init();
    use ratatui::crossterm::{event as ev, execute};
    let _ = execute!(std::io::stdout(), ev::EnableBracketedPaste);
    // lets us tell shift+enter from enter and see ctrl+] reliably, where the terminal supports it
    let kbd = ratatui::crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    KBD_ENHANCED.store(kbd, std::sync::atomic::Ordering::Relaxed);
    if kbd {
        let _ = execute!(std::io::stdout(), ev::PushKeyboardEnhancementFlags(ev::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
    }
    // clicks, the wheel and drags; TF_NO_MOUSE keeps the terminal's own selection
    app.set_mouse(std::env::var_os("TF_NO_MOUSE").is_none());
    crate::run::BACKGROUND_CLEANUP.store(true, std::sync::atomic::Ordering::Relaxed);
    let res = app.main_loop(&mut term);
    app.set_mouse(false);
    if kbd {
        let _ = execute!(std::io::stdout(), ev::PopKeyboardEnhancementFlags);
    }
    let _ = execute!(std::io::stdout(), ev::DisableBracketedPaste);
    ratatui::restore();
    app.save_seen();
    res
}

// ---------- state ----------

struct Space {
    project: Project,
    /// tasks waiting for you
    waiting: usize,
    /// of those, not opened yet
    unseen: usize,
    /// tasks whose lead is running right now
    running: usize,
}

#[derive(Clone)]
enum Row {
    Header(String),
    Task(String),
    Toggle(&'static str, String),
    /// a session of the project: `main` or an extra one
    Session(String),
    /// a plain shell terminal of the project (name without the `term:` prefix)
    Terminal(String),
    /// the dispatcher, pinned first in SESSIONS: read-only log, cannot be closed
    Dispatcher,
}

/// `sel_sess` value of the dispatcher row (not a valid session name)
pub(super) const DISP_KEY: &str = "tf:dispatcher";

/// Is this the row that `sel_sess` = `n` names?
fn is_sess_row(r: &Row, n: &str) -> bool {
    match r {
        Row::Session(s) => s == n,
        Row::Terminal(s) => session::term_key(s) == n,
        Row::Dispatcher => n == DISP_KEY,
        _ => false,
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum View {
    Card,
    Log,
    /// nothing shown (after closing a session): an empty page, not some task's card
    Empty,
    /// the project's main session (interactive claude), keys go to it
    Session,
    /// the dispatcher's read-only live log
    Dispatcher,
}

enum InputKind {
    Answer(String),
    Reject(String),
    /// close (cancel) the task; the text is an optional reason, enter confirms, esc cancels
    Close(String),
    /// name for a new project in the chosen folder
    ProjectName(std::path::PathBuf),
    /// name for a new extra session (empty = auto)
    NewSession,
    /// new name for an extra session
    RenameSession(String),
    /// start folder for a new terminal (empty = the project path)
    NewTerminal,
    /// new name for a terminal
    RenameTerminal(String),
    Confirm(String, Action),
    /// second step of a new session / adoption: pick an existing conversation or paste an id
    Pick(PickState),
    /// which Claude account: a new extra session, or moving the main session
    Account(AcctPick),
    /// settings: free text for an account row (the value is `field` of account `idx`; idx == len adds one)
    AcctText(usize, AcctField),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AcctField {
    Name,
    Dir,
}

#[derive(Clone)]
enum AcctTarget {
    /// a new extra session with this name, resuming this conversation
    NewSession(String, Option<String>),
    /// continue the main session on the chosen account
    MoveMain,
}

/// The account question: one line per account, the strategy's pick preselected.
#[derive(Clone)]
struct AcctPick {
    target: AcctTarget,
    /// account names, in list order
    names: Vec<String>,
    /// text shown for each (limited ones carry their reset time)
    labels: Vec<String>,
    sel: usize,
}

/// The conversation list of the second step. `new_name` = Some(name): a new extra session (esc / empty
/// = a fresh conversation); None: the main session adopts the conversation (empty = nothing).
#[derive(Clone)]
struct PickState {
    new_name: Option<String>,
    convs: Vec<session::Conversation>,
    /// highlighted conversation; None = no pick
    sel: Option<usize>,
}

/// Cached run log: file, size when read, entries.
type LogCache = (std::path::PathBuf, u64, Vec<(String, String, String)>);
/// Mouse selection in the session pane: start, end, scrollback offset.
type SessSel = ((u16, u16), (u16, u16), usize);

struct App {
    spaces: Vec<Space>,
    cur: usize,
    tracker: Option<Tracker>,
    rows: Vec<Row>,
    list: ListState,
    sel: Option<String>,
    view: View,
    scroll: u16,
    /// log view: stick to the bottom
    follow: bool,
    show_backlog: bool,
    show_closed: bool,
    /// which events the dispatcher view shows (key f); saved in tui-dispfilter
    disp_filter: dispatch_events::LogFilter,
    /// the filter list opened by f in the dispatcher view: the choices and the cursor
    /// the search of the dispatcher view (key /): the query, kept while it is applied; not saved
    disp_search: String,
    msg: Option<(String, bool, Instant)>,
    /// attention keys you have opened (persisted)
    seen: HashSet<String>,
    /// attention keys present at the previous scan (for the sound)
    known: HashSet<String>,
    first_scan: bool,
    daemon_on: bool,
    /// parts (dispatcher, sessions) that run an older build than the installed tf
    outdated: Vec<&'static str>,
    /// installed build, when this TUI runs another one (it must be reopened)
    tui_old: Option<String>,
    /// busy sessions the last restart skipped (the banner names them)
    skipped_busy: Vec<String>,
    /// where the banner was drawn (a click restarts)
    banner_area: Rect,
    /// PR events up to this time were already shown (an approved PR flashes once)
    pr_events_ts: u64,
    /// a newer release to tell about (not dismissed), its banner row, and the info page
    update: Option<crate::update::Release>,
    update_area: Rect,
    children: Vec<Child>,
    last_refresh: Instant,
    /// the screen was written to outside ratatui: clear it before the next draw
    repaint: bool,
    /// lines in the right pane at the last draw (for scrolling limits)
    pane_lines: usize,
    pane_height: u16,
    /// parsed log: (path, file size) → entries
    log_cache: Option<LogCache>,
    /// what the draw code shows from disk / other processes, loaded by refresh() and load_view()
    io: Loaded,
    /// sounds played (for tests)
    beeps: usize,
    /// attached main session and its screen
    sess: Option<Attached>,
    screen: vt100::Parser,
    /// where the session screen was drawn (for the wheel)
    sess_area: Rect,
    /// panes at the last draw (for mouse clicks)
    right: Rect,
    spaces_area: Rect,
    /// first visible project in the spaces panel
    spaces_off: usize,
    tasks_area: Rect,
    /// the area holding the left column and the right pane at the last draw
    main_area: Rect,
    /// user-set pane sizes (None: automatic); saved in tui-layout
    sizes: PaneSizes,
    /// the border being dragged, and the last press on a border (for the double click)
    drag_border: Option<Border>,
    last_border_click: Option<(Border, Instant)>,
    /// where the sizes are saved (None: not saved, in tests)
    layout_path: Option<std::path::PathBuf>,
    /// settings tab: 0 General, 1 Auto model
    settings_tab: usize,
    /// Auto model tab cursor: (risk row, column)
    auto_sel: (usize, usize),
    /// where the overlay was drawn (for tab clicks)
    settings_rect: std::cell::Cell<Rect>,
    /// sessions running in tf server
    live: Vec<session::LiveSession>,
    /// terminals running in tf server (names without the prefix)
    live_terms: Vec<session::LiveSession>,
    /// Claude accounts and strategy from config.yml (re-read at every refresh)
    accounts: (Vec<crate::accounts::Account>, crate::accounts::Strategy),
    /// settings, Accounts rows: selected row (0 = strategy, 1.. = accounts, last = add)
    acct_sel: usize,
    /// (project, session) -> `last_output` when it was last viewed
    last_seen: HashMap<(String, String), u64>,
    /// the selected session row (instead of a task)
    sel_sess: Option<String>,
    /// the session last shown, per project (ctrl+] reopens it)
    last_sess: HashMap<String, String>,
    quit: bool,
    /// terminal mouse reporting is on (clicks, wheel and drags go to us)
    mouse_on: bool,
    /// card text selection: drag start and current cell (screen coordinates), inside `card_area`
    card_sel: Option<((u16, u16), (u16, u16))>,
    /// the session selection: (col,row) from/to inside sess_area, and the history offset it was made at
    sess_sel: Option<SessSel>,
    /// text of the finished session selection (for Cmd+C)
    sess_sel_text: String,
    /// the card pane's text area at the last draw
    card_area: Rect,
    /// open popups, bottom → top; keys and mouse go to the last one
    overlays: Vec<Overlay>,
    /// the largest scroll of the `?` page at the last draw
    help_max: std::cell::Cell<u16>,
    /// the author line of the card shown (a link), when in view
    author_rect: Option<Rect>,
    /// what the selection was made on (task, scroll, area); a change drops the selection
    card_sel_ctx: (View, Option<String>, u16, Rect),
    /// text under the selection, read from the screen at the last draw
    card_sel_text: String,
    /// the button was released: copy at the next draw
    copy_pending: bool,
    /// per row of the log / dispatcher pane: for a row that continues a wrapped line, the indent
    /// added for the wrap and what joins it to the row above (so a copy gives one line back)
    wrap_cont: Vec<Option<(u16, &'static str)>>,
    /// writes the selection to the clipboard (a test swaps it)
    clip: fn(&str),
}

/// Leads of a project in the spaces list: `w:N` running now, plus `/M` (the dispatcher's limit) when
/// more than one can run; an `in_place` project only ever runs one, so it shows no limit.
fn leads_label(running: usize, p: &Project) -> String {
    if run::in_place(p) {
        format!("w:{running}")
    } else {
        format!("w:{running}/{}", run::lead_limit(p))
    }
}

/// One row of the spaces list, `w` columns wide: marker, name, running leads (`w:N` / `w:N/M`), the
/// ◉ live-session mark, and the waiting-for-you count at the right edge.
fn space_line(s: &Space, cur: bool, live: bool, w: usize) -> Line<'static> {
    let dot = if s.unseen > 0 {
        "● "
    } else if cur {
        "› "
    } else {
        "  "
    };
    let live = if live { " ◉" } else { "" };
    let count = if s.waiting > 0 { s.waiting.to_string() } else { String::new() };
    let leads = format!(" {}", leads_label(s.running, &s.project));
    let lst = if s.running > 0 { Style::new().fg(Color::Green) } else { Style::new().fg(Color::DarkGray) };
    // the name gives way so the leads figure, the ◉ mark and the waiting count fit
    let fixed = 2 + leads.chars().count() + live.chars().count() + 1 + count.len().max(1) + SPACE_BTN;
    let name: String = s.project.name.chars().take(w.saturating_sub(fixed).max(1)).collect();
    let pad = w.saturating_sub(2 + name.chars().count() + leads.chars().count() + live.chars().count() + count.len() + SPACE_BTN);
    let st = if cur { Style::new().bold() } else { Style::new() };
    let cst = if s.unseen > 0 { Style::new().fg(Color::Yellow).bold() } else { Style::new().fg(Color::Yellow) };
    Line::from(vec![
        Span::styled(dot, cst),
        Span::styled(name, st),
        Span::styled(leads, lst),
        Span::styled(live, Style::new().fg(Color::Green)),
        Span::raw(" ".repeat(pad)),
        Span::styled(count, cst),
        Span::styled(" ✕ ", Style::new().fg(Color::Red)),
    ])
}

/// width of the " ✕ " remove button at the right edge of a spaces row
const SPACE_BTN: usize = 3;

/// Puts text on the system clipboard: pbcopy on macOS, else (or if that fails) the OSC 52 escape,
/// which most modern terminals honour.
fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    if text.is_empty() {
        return;
    }
    if let Ok(mut ch) = RealProcs.spawn_with("pbcopy".as_ref(), &mut |c| {
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    }) {
        if let Some(mut si) = ch.stdin.take() {
            let _ = si.write_all(text.as_bytes());
        }
        if ch.wait().is_ok_and(|s| s.success()) {
            return;
        }
    }
    let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    let _ = std::io::stdout().write_all(seq.as_bytes()).and_then(|_| std::io::stdout().flush());
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The card body: card lines wrapped to the pane.
fn card_paragraph(lines: Vec<Line<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).wrap(Wrap { trim: false })
}

/// Screen rows the card body takes in a pane `width` wide: long lines wrap, so this is what limits
/// the scroll, not the number of card lines.
fn card_rows(p: &Paragraph, width: u16) -> usize {
    p.line_count(width)
}

/// The furthest the right pane may scroll. The log stops where its last line sits at the bottom
/// (the same position follow mode pins it to, so reaching it doesn't snap back); the card and the
/// session may overscroll by half a screen.
fn max_scroll(lines: usize, height: u16, log: bool) -> usize {
    let keep = if log { height as usize } else { height as usize / 2 };
    lines.saturating_sub(keep)
}

/// Scrolls the right pane by `d` lines: the new scroll and, for the log, whether follow mode is on
/// (scrolled down to the bottom; any scroll up releases it).
fn scroll_step(scroll: u16, d: i32, lines: usize, height: u16, log: bool) -> (u16, bool) {
    let max = max_scroll(lines, height, log) as i32;
    let scroll = (scroll as i32 + d).clamp(0, max);
    (scroll as u16, d > 0 && scroll >= max)
}

/// Identifies one stay of a task in a "waiting for you" state: the status plus the History line
/// that moved it there. A new stay (e.g. Review again after a reject) gets a new key.
fn attention_key(p: &Project, c: &Card) -> Option<String> {
    let st = c.status();
    let delivery_failed = st == "done" && c.front.get("delivered").as_deref() == Some("failed");
    if !ATTENTION.contains(&st.as_str()) && !delivery_failed {
        return None;
    }
    let mark =
        c.section("History").and_then(|h| h.lines().rev().find(|l| l.contains(" → ")).map(|l| l.trim().to_string())).unwrap_or_default();
    let st = if delivery_failed { "delivery_failed".to_string() } else { st };
    Some(format!("{}\t{}\t{st}\t{mark}", p.name, c.id()))
}

fn seen_path() -> std::path::PathBuf {
    store::home().join("tui-seen")
}

fn layout_path() -> std::path::PathBuf {
    store::home().join("tui-layout")
}

fn filter_path() -> std::path::PathBuf {
    store::home().join("tui-dispfilter")
}

impl App {
    fn new(project: Option<&str>) -> Result<App> {
        let seen = fs::read_to_string(seen_path()).map(|s| s.lines().map(String::from).collect()).unwrap_or_default();
        let mut app = App {
            spaces: vec![],
            cur: 0,
            tracker: None,
            rows: vec![],
            list: ListState::default(),
            sel: None,
            view: View::Card,
            scroll: 0,
            follow: true,
            show_backlog: false,
            show_closed: false,
            disp_filter: {
                let seen: Vec<String> = dispatch_events::tail(300).into_iter().filter_map(|e| e.project).collect();
                dispatch_events::LogFilter::from_name(&fs::read_to_string(filter_path()).unwrap_or_default(), &seen)
            },
            disp_search: String::new(),
            msg: None,
            seen,
            known: HashSet::new(),
            first_scan: true,
            daemon_on: false,
            outdated: vec![],
            tui_old: None,
            skipped_busy: vec![],
            banner_area: Rect::default(),
            update: None,
            update_area: Rect::default(),
            children: vec![],
            last_refresh: Instant::now(),
            pr_events_ts: crate::phase::now(),
            repaint: false,
            pane_lines: 0,
            pane_height: 0,
            log_cache: None,
            io: Loaded::default(),
            beeps: 0,
            sess: None,
            screen: vt100::Parser::new(24, 80, session::SCROLLBACK),
            sess_area: Rect::default(),
            right: Rect::default(),
            spaces_area: Rect::default(),
            spaces_off: 0,
            tasks_area: Rect::default(),
            main_area: Rect::default(),
            sizes: PaneSizes::load(&layout_path()),
            drag_border: None,
            last_border_click: None,
            layout_path: Some(layout_path()),
            settings_tab: 0,
            auto_sel: (0, 0),
            settings_rect: Default::default(),
            live: vec![],
            live_terms: vec![],
            accounts: crate::accounts::load(),
            acct_sel: 0,
            last_seen: HashMap::new(),
            sel_sess: None,
            last_sess: HashMap::new(),
            quit: false,
            mouse_on: false,
            card_sel: None,
            sess_sel: None,
            sess_sel_text: String::new(),
            card_area: Rect::default(),
            overlays: Vec::new(),
            help_max: Default::default(),
            author_rect: None,
            card_sel_ctx: (View::Card, None, 0, Rect::default()),
            wrap_cont: vec![],
            clip: copy_to_clipboard,
            card_sel_text: String::new(),
            copy_pending: false,
        };
        app.refresh();
        let want = project.map(String::from).or_else(|| tf_core::find_project(None).ok().map(|p| p.name));
        if let Some(w) = want {
            if let Some(i) = app.spaces.iter().position(|s| s.project.name == w) {
                app.switch_project(i);
            } else if project.is_some() {
                anyhow::bail!("no project {w}");
            }
        }
        Ok(app)
    }

    fn save_seen(&self) {
        let mut v: Vec<&String> = self.seen.iter().collect();
        v.sort();
        let text: String = v.iter().map(|s| format!("{s}\n")).collect();
        let _ = store::write_atomic(&seen_path(), &text);
    }

    fn flash(&mut self, text: impl Into<String>, err: bool) {
        self.msg = Some((text.into(), err, Instant::now()));
    }

    /// Re-reads all projects; plays a sound when something new is waiting for you.
    fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        self.accounts = crate::accounts::load();
        self.children.retain_mut(|c| !matches!(c.try_wait(), Ok(Some(_))));
        self.daemon_on = daemon::daemon_pid().is_some();
        self.outdated = crate::restart::old_parts(daemon::daemon_outdated(), session::outdated_server().is_some());
        let installed = crate::restart::installed_build();
        self.tui_old = (installed != env!("TF_VERSION")).then_some(installed);
        if !self.outdated.contains(&"sessions") {
            self.skipped_busy.clear();
        }
        self.update = crate::update::to_show();
        if self.update.is_none() && !self.has_overlay(OverlayKind::UpdateInfo) {
            crate::update::spawn_check();
        }
        self.refresh_live();
        self.flash_pr_events();
        let projects = match list_projects() {
            Ok(p) => p,
            Err(e) => {
                self.flash(format!("{e:#}"), true);
                return;
            }
        };
        let mut spaces = vec![];
        let mut now_keys = HashSet::new();
        let mut cur_tracker = None;
        let cur_name = self.spaces.get(self.cur).map(|s| s.project.name.clone());
        for p in projects {
            let Ok(t) = Tracker::load(p.clone()) else { continue };
            let keys: Vec<String> = t.tasks().filter_map(|c| attention_key(&p, c)).collect();
            let unseen = keys.iter().filter(|k| !self.seen.contains(*k)).count();
            let waiting = keys.len();
            let running = t.tasks().filter(|c| run::running_lead(&t, &c.id()).is_some()).count();
            now_keys.extend(keys);
            if cur_name.as_deref() == Some(p.name.as_str()) || (cur_name.is_none() && spaces.is_empty()) {
                cur_tracker = Some(t);
            }
            spaces.push(Space { project: p, waiting, unseen, running });
        }
        if !self.first_scan && now_keys.iter().any(|k| !self.known.contains(k) && !self.seen.contains(k)) {
            self.beep();
        }
        self.first_scan = false;
        // forget opened keys that are no longer waiting, so the file stays small
        self.seen.retain(|k| now_keys.contains(k));
        self.known = now_keys;
        self.cur = cur_name.and_then(|n| spaces.iter().position(|s| s.project.name == n)).unwrap_or(0);
        self.spaces = spaces;
        if cur_tracker.is_none() {
            cur_tracker = self.spaces.get(self.cur).and_then(|s| Tracker::load(s.project.clone()).ok());
        }
        self.tracker = cur_tracker;
        self.build_rows();
        self.load_usage();
        self.load_view();
    }

    /// A PR the watcher saw approved: one flash.
    fn flash_pr_events(&mut self) {
        let from = self.pr_events_ts;
        let ev = dispatch_events::tail(40);
        if let Some(e) = ev.iter().rev().find(|e| e.kind == "pr_approved" && e.ts > from) {
            let text = e.text.clone();
            self.flash(text, false);
        }
        if let Some(m) = ev.iter().map(|e| e.ts).max() {
            self.pr_events_ts = self.pr_events_ts.max(m);
        }
    }

    fn beep(&mut self) {
        self.beeps += 1;
        if std::env::var_os("TF_NO_SOUND").is_some() {
            return;
        }
        if std::path::Path::new(SOUND).exists() {
            if let Ok(c) = RealProcs.spawn_with("afplay".as_ref(), &mut |c| {
                c.arg(SOUND).stdout(Stdio::null()).stderr(Stdio::null());
            }) {
                self.children.push(c);
                return;
            }
        }
        print!("\x07");
    }

    fn build_rows(&mut self) {
        let mut rows = vec![];
        if let Some(t) = &self.tracker {
            let tasks: Vec<&Card> = t.listed().collect();
            let n_archived = t.archived().count();
            let p = &t.project;
            let att: Vec<&Card> = tasks.iter().filter(|c| attention_key(p, c).is_some()).copied().collect();
            let by = |s: &str| tasks.iter().filter(|c| c.status() == s).copied().collect::<Vec<_>>();
            let group = |title: String, cards: &[&Card], rows: &mut Vec<Row>| {
                if !cards.is_empty() {
                    rows.push(Row::Header(title));
                    rows.extend(cards.iter().map(|c| Row::Task(c.id())));
                }
            };
            group("WAITING FOR YOU".into(), &att, &mut rows);
            group("IN PROGRESS".into(), &by("in_progress"), &mut rows);
            group("TODO".into(), &by("todo"), &mut rows);
            let backlog = by("backlog");
            if !backlog.is_empty() {
                let arrow = if self.show_backlog { "▾" } else { "▸" };
                rows.push(Row::Toggle("b", format!("BACKLOG ({}) {arrow}", backlog.len())));
                if self.show_backlog {
                    rows.extend(backlog.iter().map(|c| Row::Task(c.id())));
                }
            }
            let closed: Vec<&Card> = tasks
                .iter()
                .filter(|c| matches!(c.status().as_str(), "done" | "failed" | "cancelled") && attention_key(p, c).is_none())
                .copied()
                .collect();
            if !closed.is_empty() || n_archived > 0 {
                let arrow = if self.show_closed { "▾" } else { "▸" };
                let arch = if n_archived > 0 { format!(" · {n_archived} archived") } else { String::new() };
                rows.push(Row::Toggle("d", format!("CLOSED ({}){arch} {arrow}", closed.len())));
                if self.show_closed {
                    rows.extend(closed.iter().rev().map(|c| Row::Task(c.id())));
                }
            }
        }
        if let Some(t) = &self.tracker {
            let extras: Vec<String> = session::extras(&t.project.name).unwrap_or_default().into_iter().map(|e| e.name).collect();
            rows.extend(session_rows(&extras));
            let terms: Vec<String> = session::terminals(&t.project.name).unwrap_or_default().into_iter().map(|x| x.name).collect();
            rows.extend(terminal_rows(&terms));
        }
        self.rows = rows;
        // a closed or renamed session can't stay selected
        if self.sel_sess.as_ref().is_some_and(|n| !self.rows.iter().any(|r| is_sess_row(r, n))) {
            self.sel_sess = None;
        }
        // keep the selection on the same task; else the first task
        let ids: Vec<&String> = self.rows.iter().filter_map(|r| if let Row::Task(i) = r { Some(i) } else { None }).collect();
        if self.sel.as_ref().is_none_or(|s| !ids.contains(&s)) {
            self.sel = ids.first().map(|s| s.to_string());
            self.scroll = 0;
        }
        let idx = match &self.sel_sess {
            Some(n) => self.rows.iter().position(|r| is_sess_row(r, n)),
            // an empty page has nothing highlighted
            None if self.view == View::Empty => None,
            None => self.rows.iter().position(|r| matches!(r, Row::Task(i) if Some(i) == self.sel.as_ref())),
        };
        self.list.select(idx);
        self.load_rows_io();
    }

    fn card(&self) -> Option<&Card> {
        let t = self.tracker.as_ref()?;
        t.get(self.sel.as_ref()?).ok()
    }

    fn delivery_failed(&self) -> bool {
        self.card().is_some_and(|c| c.status() == "done" && c.front.get("delivered").as_deref() == Some("failed"))
    }

    fn mark_seen(&mut self) {
        let Some(t) = &self.tracker else { return };
        if let Some(k) = self.card().and_then(|c| attention_key(&t.project, c)) {
            if self.seen.insert(k) {
                for s in &mut self.spaces {
                    if s.project.name == t.project.name {
                        s.unseen = s.unseen.saturating_sub(1);
                    }
                }
            }
        }
    }

    fn move_sel(&mut self, delta: i32) {
        // tasks and sessions are selectable, in the order of the rows
        let ids: Vec<(bool, String)> = self
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Task(i) => Some((false, i.clone())),
                Row::Session(n) => Some((true, n.clone())),
                Row::Terminal(n) => Some((true, session::term_key(n))),
                Row::Dispatcher => Some((true, DISP_KEY.to_string())),
                _ => None,
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        let cur = match &self.sel_sess {
            Some(n) => (true, n.clone()),
            None => (false, self.sel.clone().unwrap_or_default()),
        };
        let i = ids.iter().position(|x| *x == cur).unwrap_or(0) as i32;
        let n = (i + delta).clamp(0, ids.len() as i32 - 1) as usize;
        if ids[n] != cur {
            if self.view == View::Dispatcher {
                self.view = View::Card;
            }
            if ids[n].0 {
                self.sel_sess = Some(ids[n].1.clone());
            } else {
                self.sel_sess = None;
                self.sel = Some(ids[n].1.clone());
                self.scroll = 0;
                self.follow = true;
            }
        }
        self.build_rows();
        self.mark_seen();
    }

    fn switch_project(&mut self, i: usize) {
        if i < self.spaces.len() && i != self.cur {
            self.cur = i;
            self.sel = None;
            self.sel_sess = None;
            self.tracker = Tracker::load(self.spaces[i].project.clone()).ok();
            self.build_rows();
        }
    }

    /// Runs an edit against a freshly loaded tracker, then refreshes.
    fn act(&mut self, f: impl FnOnce(&mut Tracker) -> Result<String>) {
        let Some(p) = self.spaces.get(self.cur).map(|s| s.project.clone()) else { return };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (r, shown) = std::thread::scope(|sc| {
            // a blocking action: after 300 ms say what it is waiting for, on the bottom line
            let ticker = sc.spawn(|| working_line(&stop));
            let _s = tf_core::trace::span("tui.act");
            let r = Tracker::load(p).and_then(|mut t| f(&mut t));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            (r, ticker.join().unwrap_or(false))
        });
        self.repaint |= shown;
        match r {
            Ok(m) => self.flash(m, false),
            Err(e) => self.flash(format!("{e:#}"), true),
        }
        self.mark_seen();
        self.refresh();
        self.mark_seen();
    }

    // ---------- keys ----------

    fn main_loop(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            self.pump_session();
            let t0 = Instant::now();
            term.draw(|f| self.draw(f))?;
            if t0.elapsed() >= STALL {
                tf_core::trace::record("tui.stall", t0.elapsed().as_millis() as u64, Some("draw"));
            } else if t0.elapsed() >= Duration::from_millis(50) {
                tf_core::trace::record("tui.frame", t0.elapsed().as_millis() as u64, None);
            }
            if std::mem::take(&mut self.repaint) {
                term.clear()?;
            }
            let wait = if self.view == View::Session { 15 } else { 250 };
            if event::poll(Duration::from_millis(wait))? {
                // handle everything queued (fast typing, pastes) before the next draw
                loop {
                    let t0 = Instant::now();
                    tf_core::trace::window_start();
                    let kind = match event::read()? {
                        Event::Key(k) if k.kind != KeyEventKind::Release => {
                            self.on_key(k);
                            "key"
                        }
                        Event::Paste(t) => {
                            self.on_paste(&t);
                            "paste"
                        }
                        Event::Mouse(m) => {
                            self.on_mouse(m);
                            "mouse"
                        }
                        _ => "other",
                    };
                    let slowest = tf_core::trace::window_end();
                    if t0.elapsed() >= STALL {
                        let what = slowest.map(|(op, _)| format!("{kind} → {op}")).unwrap_or_else(|| kind.to_string());
                        tf_core::trace::record("tui.stall", t0.elapsed().as_millis() as u64, Some(&what));
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            if self.last_refresh.elapsed() >= REFRESH {
                let _s = tf_core::trace::span("tui.refresh").min_ms(50);
                self.refresh();
            }
        }
        Ok(())
    }

    /// Turns terminal mouse reporting on or off (clicks, wheel, and motion while a button is held, for
    /// selecting card text).
    fn set_mouse(&mut self, on: bool) {
        use std::io::Write;
        if on == self.mouse_on {
            return;
        }
        self.mouse_on = on;
        let seq: &[u8] = if on { b"\x1b[?1002h\x1b[?1006h" } else { b"\x1b[?1006l\x1b[?1002l" };
        let _ = std::io::stdout().write_all(seq).and_then(|_| std::io::stdout().flush());
    }
}
