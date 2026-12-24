//! The one table of TUI keys. The bottom bar and the `?` page are built from it, and tests check it
//! against the key handlers (they scan the handler sources for the keys they match on), so the
//! hints can't drift from what the keys do.

/// Where a key works.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Ctx {
    /// the board in general: moving, switching, creating
    Board,
    /// a task is selected: actions on it (which ones depends on its status)
    Task,
    /// the SESSIONS list: a session row is selected
    Sessions,
    /// the main session's row (extra to the other session rows)
    MainRow,
    /// a session is open in the right pane
    SessionPane,
    Settings,
    General,
    Tools,
    Form,
    Dialog,
    Picker,
    Help,
}

/// Help page order and titles.
pub(super) const CTXS: &[(Ctx, &str)] = &[
    (Ctx::Board, "Board"),
    (Ctx::Task, "Selected task (which keys work depends on its status)"),
    (Ctx::Sessions, "Sessions list"),
    (Ctx::MainRow, "Main session row"),
    (Ctx::SessionPane, "Inside an open session"),
    (Ctx::Settings, "Project settings (e): this project only"),
    (Ctx::General, "General settings (S): all projects"),
    (Ctx::Tools, "Tools screen (settings, Tools tab)"),
    (Ctx::Form, "Task form (n, E)"),
    (Ctx::Dialog, "Input boxes and confirmations"),
    (Ctx::Picker, "Folder picker (i; the folder row of project settings)"),
    (Ctx::Help, "This page"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    /// only on the `?` page
    Never,
    /// in the bar of its own context
    Ctx,
    /// in the bar when no project is open
    NoProject,
}

#[derive(Clone, Copy)]
pub(super) struct Key {
    pub ctx: Ctx,
    /// as shown to the user
    pub keys: &'static str,
    /// the plain characters the handler matches on (checked against the source)
    // read only by the source-scan test, so non-test builds see it as dead code
    #[cfg_attr(not(test), allow(dead_code))]
    pub chars: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    pub show: Show,
    /// bar order: lower is more important, dropped last
    pub rank: u8,
    /// an on-screen button / link does it too: not repeated in the bar
    pub button: bool,
    /// statuses it works in (empty: any)
    pub st: &'static [&'static str],
    /// only when the task's delivery failed
    pub delivery: bool,
}

const fn key(ctx: Ctx, keys: &'static str, chars: &'static str, label: &'static str, desc: &'static str) -> Key {
    Key { ctx, keys, chars, label, desc, show: Show::Never, rank: 0, button: false, st: &[], delivery: false }
}

impl Key {
    const fn bar(mut self, rank: u8) -> Key {
        self.show = Show::Ctx;
        self.rank = rank;
        self
    }
    const fn empty(mut self, rank: u8) -> Key {
        self.show = Show::NoProject;
        self.rank = rank;
        self
    }
    const fn button(mut self) -> Key {
        self.button = true;
        self
    }
    const fn st(mut self, st: &'static [&'static str]) -> Key {
        self.st = st;
        self
    }
    const fn delivery(mut self) -> Key {
        self.delivery = true;
        self
    }
}

use Ctx::*;

const CLOSED: &[&str] = &["done", "failed", "cancelled"];
const ANY_OPEN: &[&str] = &["backlog", "todo", "needs_input", "impediment", "review"];

pub(super) const KEYS: &[Key] = &[
    // ---- board
    key(Board, "↑ ↓ / j k", "jk", "select", "select the previous / next row of the list"),
    key(Board, "Home / End", "", "first / last", "jump to the first / last row"),
    key(Board, "PgUp / PgDn, J K, space", "JK ", "scroll", "scroll the card or the log on the right"),
    key(Board, "enter", "", "open", "open the selected task's card (or the selected session)"),
    key(Board, "tab / shift+tab, 1–9", "123456789", "project", "switch to the next / previous project, or to project number N (of the open groups)"),
    key(Board, "F", "F", "favorite", "mark / unmark the current project as a favorite (listed under FAVORITES)"),
    key(Board, "g then f / p / a", "g", "groups", "open / close the favorites / projects / archived group of the spaces box (also: click its header); an archived project is read only, bring it back with `tf project restore <name>`"),
    key(Board, "n", "n", "new task", "file a new task (the task form: title first, created in Backlog)").bar(8),
    key(Board, "b", "b", "backlog", "show / hide the Backlog group"),
    key(Board, "d", "d", "closed", "show / hide the closed (done / failed / cancelled) tasks"),
    key(Board, "i", "i", "new project", "add a project: pick its folder, then name it (also: the [+] next to 'spaces')").button(),
    key(Board, "e", "e", "settings", "project settings (this project only): models, effort, auto model, tools"),
    key(Board, "S", "S", "general settings", "general settings for all projects: defaults, tools, accounts"),
    key(Board, "ctrl+a", "", "archive project", "archive the current project: asks first, refuses while work is in progress; bring it back with `tf project restore <name>`"),
    key(Board, "ctrl+x", "", "remove project", "remove the current project from tf: asks first, refuses while work is in progress; its data moves to removed/ (also: ✕ on its row in the spaces box)"),
    key(Board, "D", "D", "dispatcher on/off", "turn the dispatcher on or off (the thing that starts leads); also: click its label in the spaces box").button(),
    key(Board, "c / ctrl+]", "c", "main session", "show / hide the main session (an interactive claude)"),
    key(Board, "q / ctrl+c", "q", "quit", "leave tf").empty(2),
    key(Board, "U", "U", "update", "when the top banner says a newer tf is out: how to update (x there: don't show that version again)"),
    key(Board, "mouse drag on a border", "", "resize", "drag the border of the left column, or between spaces and tasks, to resize; double-click it for the automatic size; sizes are kept in ~/.taskflow/tui-layout"),
    key(Board, "?", "?", "keys", "this page"),
    // ---- task (selected)
    key(Task, "l", "l", "log", "the lead's log of this task / back to the card").bar(7),
    key(Task, "E", "E", "edit", "edit the task in the task form (from the card view)").bar(3),
    key(Task, "t", "t", "to ToDo", "send the task to ToDo; in ToDo it goes back to Backlog").st(&["backlog", "impediment"]).bar(2),
    key(Task, "t", "t", "to Backlog", "send the task back to Backlog").st(&["todo"]).bar(3),
    key(Task, "s", "s", "start lead", "start a lead for the ToDo task now (instead of waiting for the dispatcher)").st(&["todo"]).bar(1),
    key(Task, "a", "a", "answer", "answer the lead's question").st(&["needs_input"]).bar(1),
    key(Task, "a", "a", "note to lead", "add a note for the running lead").st(&["in_progress"]).bar(1),
    key(Task, "p", "p", "fixed: resume", "the impediment is fixed: resume the task").st(&["impediment"]).bar(1),
    key(Task, "p", "p", "retry delivery", "try the failed delivery step again").st(CLOSED).delivery().bar(1),
    key(Task, "y", "y", "accept", "accept the result in Review (Done, or Failed if the lead said so)").st(&["review"]).bar(1),
    key(Task, "r", "r", "reject", "send the task back to ToDo with comments").st(&["review"]).bar(2),
    key(Task, "z", "z", "pause", "stop the lead at a safe point; the task goes to Backlog").st(&["todo", "needs_input", "impediment", "in_progress"]).bar(4),
    key(Task, "u", "u", "reopen", "reopen a closed task (to Review / ToDo / Backlog)").st(CLOSED).bar(1),
    key(Task, "C", "C", "close task", "DANGER: close the task as Cancelled (asks for a reason; a running lead must be paused first)").st(ANY_OPEN).bar(9),
    key(Task, "o", "o", "open author", "open the session that created the task (also: click the author line on the card)").button(),
    // ---- sessions list
    key(Sessions, "enter", "", "open", "open the selected session in the right pane").bar(1),
    key(Sessions, "f", "f", "log filter", "dispatcher log: pick what to show (all, important, errors, leads, github, system, task, one project); saved"),
    key(Sessions, "/", "/", "log search", "dispatcher log: search lines by text, task, project or PR (enter keeps it, esc clears it)"),
    key(Sessions, "N", "N", "new session", "start an extra named session (also: the [+] button)").button(),
    key(Sessions, "T", "T", "new terminal", "start a plain shell terminal of the project (also: the [+] in TERMINALS)").button(),
    key(Sessions, "R", "R", "rename", "rename the selected session (also: ✎)").button(),
    key(Sessions, "Y", "Y", "copy command", "copy the command that resumes the session (also: ⧉)").button(),
    key(Sessions, "X", "X", "restart", "restart the session (also: ↻)").button(),
    key(Sessions, "x", "x", "close session", "DANGER: close the selected session (also: ×)").button(),
    key(MainRow, "M", "M", "move to account", "first account limited: continue main on another account (several accounts)"),
    key(MainRow, "A", "A", "adopt conversation", "attach an existing claude conversation to the main session").bar(2),
    // ---- inside a session
    key(SessionPane, "ctrl+]", "", "back to the board", "hide the session; every other key goes to claude").bar(1),
    key(SessionPane, "shift+PgUp / shift+PgDn", "", "history", "scroll the session's history"),
    key(SessionPane, "mouse drag", "", "copy", "select text; it is copied when you release"),
    // ---- settings
    key(Settings, "↑ ↓ / j k", "jk", "row", "select a setting"),
    key(Settings, "← → / h l / space", "hl ", "change", "change the value of the row"),
    key(Settings, "enter", "", "type", "type the value of a text / list / number row"),
    key(Settings, "enter on folder", "", "folder", "change the project folder: pick it, then y confirms (esc cancels)"),
    key(Settings, "x", "x", "general default", "remove the project's value: back to the general default"),
    key(Settings, "tab / shift+tab, g a t", "gat", "tab", "Project · Auto model · Tools"),
    key(Settings, "esc / enter / q / e", "qe", "close", "close the project settings"),
    // ---- general settings
    key(General, "↑ ↓ / j k", "jk", "row", "select a general setting"),
    key(General, "← → / h l / space", "hl ", "change", "change a general value (saved at once)"),
    key(General, "enter", "", "type", "type a general text / list / number value, or edit the account"),
    key(General, "x", "x", "unset", "remove the value from config.yml (Accounts tab: remove the account)"),
    key(General, "tab / shift+tab, g t v", "gtv", "tab", "General · Tools · Accounts"),
    key(General, "n / c (Accounts tab)", "nc", "account", "new account / chrome flag of the selected one"),
    key(General, "esc / q / S", "qS", "close", "close the general settings"),
    // ---- tools
    key(Tools, "↑ ↓ / j k, ← → / h l", "jkhl", "move", "move over the tool rows and role columns"),
    key(Tools, "space / enter", " ", "toggle", "turn the tool on or off for the role"),
    key(Tools, "x", "x", "default", "remove the role's line: back to the value below it"),
    key(Tools, "u", "u", "unused", "turn off the tools unused for 30 days (asks first)"),
    key(Tools, "esc / q / t", "qt", "close", "back to the settings"),
    // ---- task form
    key(Form, "tab / shift+tab", "", "tab", "switch Settings / Description"),
    key(Form, "↑ ↓, ← →, enter, space", "", "row", "pick a row, change its value, open its input"),
    key(Form, "ctrl+s / enter on Description", "", "save", "save the form"),
    key(Form, "esc", "", "cancel", "close the form without saving"),
    // ---- dialogs
    key(Dialog, "enter", "", "ok", "send / confirm the input box"),
    key(Dialog, "alt+enter / shift+enter", "", "newline", "a new line in the text"),
    key(Dialog, "esc", "", "cancel", "close the box"),
    key(Dialog, "y / enter, other key", "", "confirm", "in a yes/no box: y or enter says yes, any other key no"),
    // ---- picker
    key(Picker, "↑ ↓, PgUp / PgDn, Home / End", "", "move", "select a folder"),
    key(Picker, "enter / ← / backspace", "", "open / up", "enter a folder / go to the parent"),
    key(Picker, "~ and /", "", "jump", "go to the home folder / the root (when the filter is empty)"),
    key(Picker, "typing", "", "filter", "narrow the list; esc cancels"),
    key(Picker, "↑ ↓ / j k, enter, esc", "", "log filter", "in the dispatcher log filter list: move, pick, close without a change"),
    // ---- help
    key(Help, "↑ ↓ / j k, PgUp / PgDn", "", "scroll", "scroll this page"),
    key(Help, "esc / ? / q", "", "close", "close this page"),
];

/// What the bar needs to know.
pub(super) struct BarState<'a> {
    pub no_project: bool,
    /// a session row is selected: `Some(is_main)`
    pub session: Option<bool>,
    pub status: &'a str,
    pub log: bool,
    pub delivery_failed: bool,
}

/// How many entries the bar shows at most, `? keys` included.
pub(super) const BAR_MAX: usize = 6;

fn applies(k: &Key, s: &BarState) -> bool {
    if k.button || k.show == Show::Never {
        return false;
    }
    if s.no_project {
        return k.show == Show::NoProject;
    }
    if k.show == Show::NoProject {
        return false;
    }
    let ctx_ok = match s.session {
        Some(main) => k.ctx == Sessions || k.ctx == Board || (main && k.ctx == MainRow),
        None => k.ctx == Task || k.ctx == Board,
    };
    ctx_ok && (k.st.is_empty() || k.st.contains(&s.status)) && (!k.delivery || s.delivery_failed)
}

/// The entries of the bottom bar for the state: most useful first, at most `BAR_MAX`, ending with
/// `? keys`, and as many as fit in `width` columns (each costs key + label + padding).
pub(super) fn bar(s: &BarState, width: usize) -> Vec<(&'static str, &'static str)> {
    let mut v: Vec<&Key> = KEYS.iter().filter(|k| applies(k, s)).collect();
    v.sort_by_key(|k| k.rank);
    let cost = |k: &str, l: &str| k.chars().count() + l.chars().count() + 5;
    let mut left = width.saturating_sub(cost("?", "keys"));
    let mut out = vec![];
    for k in v.into_iter().take(BAR_MAX - 1) {
        let label = if s.log && k.keys == "l" { "card" } else { k.label };
        let c = cost(k.keys, label);
        if c > left {
            break;
        }
        left -= c;
        out.push((k.keys, label));
    }
    out.push(("?", "keys"));
    out
}

/// The lines of the `?` page: a heading per context, then one line per key.
pub(super) fn help_lines() -> Vec<(bool, String)> {
    let kw = KEYS.iter().map(|k| k.keys.chars().count()).max().unwrap_or(10).min(32);
    let mut out = vec![];
    for (ctx, title) in CTXS {
        if !out.is_empty() {
            out.push((false, String::new()));
        }
        out.push((true, title.to_string()));
        for k in KEYS.iter().filter(|k| k.ctx == *ctx) {
            let mut d = k.desc.to_string();
            if !k.st.is_empty() && *ctx == Task {
                d.push_str(&format!(" [{}]", k.st.join(", ")));
            }
            out.push((false, format!("  {:<kw$}  {}", k.keys, d)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The characters a source file matches keys on (`KeyCode::Char('x')`), digits left out (1–9 is a range there).
    fn handled(src: &str) -> BTreeSet<char> {
        let mut out = BTreeSet::new();
        let pat = "KeyCode::Char('";
        let mut rest = src;
        while let Some(i) = rest.find(pat) {
            rest = &rest[i + pat.len()..];
            if let Some(c) = rest.chars().next() {
                if !c.is_ascii_digit() {
                    out.insert(c);
                }
            }
        }
        out
    }

    fn table(ctxs: &[Ctx]) -> BTreeSet<char> {
        KEYS.iter().filter(|k| ctxs.contains(&k.ctx)).flat_map(|k| k.chars.chars()).filter(|c| !c.is_ascii_digit()).collect()
    }

    fn same(file: &str, src: &str, ctxs: &[Ctx]) {
        let (h, t) = (handled(src), table(ctxs));
        let missing: Vec<_> = h.difference(&t).collect();
        let dead: Vec<_> = t.difference(&h).collect();
        assert!(missing.is_empty(), "{file}: handled but not in the keymap table: {missing:?}");
        assert!(dead.is_empty(), "{file}: in the keymap table but not handled: {dead:?}");
    }

    #[test]
    fn every_handled_key_is_in_the_table_and_back() {
        same("keys.rs", include_str!("keys.rs"), &[Board, Task, Sessions, MainRow, Help]);
        same("settings.rs", include_str!("settings.rs"), &[Settings]);
        same("general.rs", include_str!("general.rs"), &[General]);
        same("toolsui.rs", include_str!("toolsui.rs"), &[Tools]);
    }

    fn st(status: &'static str) -> BarState<'static> {
        BarState { no_project: false, session: None, status, log: false, delivery_failed: false }
    }

    fn check_bar(name: &str, s: &BarState, ctxs: &[Ctx]) -> Vec<&'static str> {
        for width in [80usize, 60, 40, 20] {
            let b = bar(s, width);
            assert!(b.len() <= BAR_MAX, "{name}: {} entries", b.len());
            assert_eq!(b.last(), Some(&("?", "keys")), "{name}: must end with ? keys");
            let used: usize = b.iter().map(|(k, l)| k.chars().count() + l.chars().count() + 5).sum();
            assert!(used <= width.max(9), "{name}: {used} columns > {width}");
        }
        let b = bar(s, 80);
        for (k, l) in &b[..b.len() - 1] {
            let e = KEYS
                .iter()
                .find(|e| e.keys == *k && (e.label == *l || *l == "card"))
                .unwrap_or_else(|| panic!("{name}: {k} {l} not in the table"));
            assert!(!e.button, "{name}: {k} has an on-screen button");
            assert!(ctxs.contains(&e.ctx), "{name}: {k} is not a key of this context");
        }
        b.iter().map(|(k, _)| *k).collect()
    }

    #[test]
    fn bar_per_context() {
        let task = [Task, Board];
        for status in ["backlog", "todo", "needs_input", "impediment", "review", "in_progress", "done", "failed", "cancelled"] {
            let keys = check_bar(status, &st(status), &task);
            assert!(!keys.contains(&"q") && !keys.contains(&"D"), "{status}: {keys:?}");
        }
        assert_eq!(check_bar("review", &st("review"), &task)[..3], ["y", "r", "E"]);
        assert!(check_bar("done+delivery", &BarState { delivery_failed: true, ..st("done") }, &task).contains(&"p"));
        assert!(!check_bar("done", &st("done"), &task).contains(&"p"));
        let log = BarState { log: true, ..st("in_progress") };
        assert!(bar(&log, 80).contains(&("l", "card")));
        // sessions list: no button keys (new / close / rename...), adopt only on the main row
        let extra = BarState { session: Some(false), ..st("") };
        let main = BarState { session: Some(true), ..st("") };
        let k = check_bar("session", &extra, &[Sessions, Board]);
        assert!(!k.contains(&"A") && !k.contains(&"N") && !k.contains(&"x"), "{k:?}");
        assert!(check_bar("main row", &main, &[Sessions, Board, MainRow]).contains(&"A"));
        // no project: only the keys that make sense
        let none = BarState { no_project: true, ..st("") };
        let b: Vec<_> = bar(&none, 80).iter().map(|e| e.0).collect();
        assert_eq!(b, ["q / ctrl+c", "?"]);
    }

    #[test]
    fn help_page_lists_every_context() {
        let text: Vec<String> = help_lines().into_iter().map(|l| l.1).collect();
        for (_, title) in CTXS {
            assert!(text.iter().any(|l| l == title), "missing {title}");
        }
        for k in KEYS {
            assert!(text.iter().any(|l| l.contains(k.desc)), "missing {}", k.desc);
        }
    }

    #[test]
    fn readmes_agree_with_the_table() {
        let private = include_str!("../../../../README.md");
        assert!(private.contains("press `?`"), "README.md should point to the ? page");
        let public = include_str!("../../../../public/README.md");
        assert!(public.contains("press `?`"), "public/README.md should point to the ? page");
        // the keys listed in the public table exist in the keymap
        let all = table(&[Board, Task, Sessions, MainRow]);
        let sect = public
            .split("Keys in the TUI that matter most:")
            .nth(1)
            .unwrap_or("")
            .lines()
            .take_while(|l| l.starts_with('|') || l.trim().is_empty());
        for row in sect.filter(|l| l.starts_with("| `")) {
            let first = row.split('|').nth(1).unwrap_or("");
            for tok in first.split('`').skip(1).step_by(2) {
                if tok.len() <= 2 && tok.is_ascii() {
                    for c in tok.chars() {
                        assert!(c.is_ascii_digit() || all.contains(&c), "public README lists `{c}`, not in the keymap");
                    }
                }
            }
        }
    }
}
