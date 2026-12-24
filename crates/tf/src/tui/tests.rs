use super::settings::*;
use super::*;
use std::collections::BTreeMap;

fn test_form(status: &str) -> Form {
    Form {
        id: Some("T-1".into()),
        tab: 0,
        row: 0,
        status: status.into(),
        title: "Fix it".into(),
        model: "sonnet".into(),
        effort: "default".into(),
        browser: String::new(),
        base: String::new(),
        orig_title: "Fix it".into(),
        orig_model: "sonnet".into(),
        orig_effort: "default".into(),
        orig_browser: String::new(),
        orig_base: String::new(),
        repos: vec![],
        orig_repos: vec![],
        project_repos: vec!["a".into(), "b".into(), "c".into()],
        pick: None,
        orig_desc: String::new(),
        model_set: false,
        effort_set: false,
        blocked_by: String::new(),
        risk: "medium".into(),
        project_model: "sonnet".into(),
        project_effort: "medium".into(),
        project_browser: "off".into(),
        desc: Input::new(InputKind::NewSession, String::new()),
        text: None,
        rect: Default::default(),
    }
}

#[test]
fn editor_choices_cycle_and_lock_after_start() {
    assert!(test_form("todo").early() && test_form("backlog").early());
    assert!(!test_form("in_progress").early());
    let mut f = test_form("in_progress");
    assert!(!f.step(1, 1) && !f.step(2, 1), "model and effort are locked after the lead started");
    assert!(f.step(3, 1));
    assert_eq!(f.browser, "off");
    let rows = f.rows();
    assert!(rows[1].source.contains("only in Backlog / ToDo") && rows[1].dim);
}

#[test]
fn form_repos_row_picks_some_of_the_projects_repos() {
    let f = test_form("todo");
    let r = f.rows();
    assert_eq!(r[7].label, "repos");
    assert_eq!(r[7].value, "all");
    let mut app = app_with_sessions();
    app.show_form(f);
    let key = |app: &mut App, c: KeyCode| app.form_key(KeyEvent::new(c, KeyModifiers::NONE));
    app.form_mut().unwrap().row = 7;
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.form().unwrap().pick, Some(0));
    key(&mut app, KeyCode::Char(' ')); // toggles a
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char(' ')); // and c
    key(&mut app, KeyCode::Enter);
    let f = app.form().unwrap();
    assert!(f.pick.is_none());
    assert_eq!(f.repos, vec!["a".to_string(), "c".to_string()]);
    assert_eq!(f.rows()[7].value, "a, c");
    // locked once the lead has started, and with a single repo
    assert!(test_form("in_progress").rows()[7].source.contains("only in Backlog / ToDo"));
    let mut one = test_form("todo");
    one.project_repos = vec!["a".into()];
    assert!(one.rows()[7].source.contains("one repo"));
}

#[test]
fn form_rows_show_source_and_inheritance() {
    let mut f = test_form("todo");
    let r = f.rows();
    assert_eq!(r.len(), 8);
    assert!(r[3].value == "project" && r[3].source.contains("(= off)") && r[3].dim && !r[3].bold, "browser inherited");
    assert!(r[1].dim && r[1].source.contains("(project: sonnet)"), "model inherited");
    f.step(3, 1);
    f.step(3, 1);
    let r = f.rows();
    assert_eq!(r[3].value, "🌐 chrome");
    assert!(r[3].bold && !r[3].dim && r[3].source.contains("project: off"));
    f.step(1, 1);
    let r = f.rows();
    assert!(r[1].bold && !r[1].dim, "a model that differs from the project is bold");
    assert!(r[5].source.contains("read-only") && r[6].source.contains("set by the lead"));
}

#[test]
fn form_draws_and_keys_work() {
    let mut app = app_with_sessions();
    app.show_form(test_form("todo"));
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    let text = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| -> String {
        t.backend().buffer().content().iter().map(|c| c.symbol()).collect()
    };
    t.draw(|f| app.draw_form(f, f.area())).unwrap();
    let s = text(&t);
    for w in ["Settings", "Description", "browser", "(= off)", "ctrl+s save", "base branch", "(repo default)"] {
        assert!(s.contains(w), "missing {w:?}");
    }
    // arrows: down to browser (row 3), right → off, right → chrome
    for k in ["down", "down", "down", "right", "right"] {
        for e in key(k) {
            app.on_key(e);
        }
    }
    assert_eq!(app.form().unwrap().browser, "chrome");
    // ctrl+o alias cycles on
    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert_eq!(app.form().unwrap().browser, "");
    // tab → description tab: typing edits the description only
    for e in key("tab") {
        app.on_key(e);
    }
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let f = app.form().unwrap();
    assert_eq!((f.tab, f.desc.buf.as_str()), (1, "x"));
    t.draw(|f| app.draw_form(f, f.area())).unwrap();
    assert!(text(&t).contains("alt+enter newline"));
    // esc cancels
    for e in key("esc") {
        app.on_key(e);
    }
    assert!(app.form().is_none());
}

#[test]
fn form_click_changes_a_value_and_switches_tabs() {
    let mut app = app_with_sessions();
    app.show_form(test_form("todo"));
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    t.draw(|f| app.draw_form(f, f.area())).unwrap();
    let r = app.form().unwrap().rect.get();
    // the browser row is the 4th: click it
    app.form_click(r.x + 20, r.y + 3 + 3);
    assert_eq!(app.form().unwrap().browser, "off");
    assert_eq!(app.form().unwrap().row, 3);
    // the Description tab label
    let (a, _) = form_tab_ranges()[1];
    app.form_click(r.x + 1 + a + 2, r.y + 1);
    assert_eq!(app.form().unwrap().tab, 1);
}

fn inp(text: &str) -> Input {
    let mut i = Input::new(InputKind::NewSession, String::new());
    i.set(text.into());
    i
}
fn press(i: &mut Input, code: KeyCode, m: KeyModifiers) {
    assert!(edit_key(i, &KeyEvent::new(code, m)));
}

#[test]
fn shift_enter_and_alt_enter_insert_a_newline() {
    for m in [KeyModifiers::SHIFT, KeyModifiers::ALT] {
        let mut i = inp("ab");
        press(&mut i, KeyCode::Enter, m);
        i.insert("c");
        assert_eq!(i.buf, "ab\nc");
    }
    // plain enter is not an editing key: it sends
    let mut i = inp("ab");
    assert!(!edit_key(&mut i, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
}

#[test]
fn input_edits_in_the_middle_by_chars() {
    let mut i = inp("αβγδεζ ηθι");
    for _ in 0..3 {
        press(&mut i, KeyCode::Left, KeyModifiers::NONE);
    }
    press(&mut i, KeyCode::Char('ω'), KeyModifiers::NONE);
    assert_eq!(i.buf, "αβγδεζ ωηθι");
    press(&mut i, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut i, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(i.buf, "αβγδεζ θι");
    i.insert("κλ");
    assert_eq!(i.buf, "αβγδεζ κλθι");
}

#[test]
fn input_words_and_ctrl_w() {
    let mut i = inp("αβγδ εζη θικ");
    press(&mut i, KeyCode::Char('b'), KeyModifiers::ALT);
    assert_eq!(i.cur, 9);
    press(&mut i, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(i.cur, 5);
    press(&mut i, KeyCode::Right, KeyModifiers::ALT);
    assert_eq!(i.cur, 8);
    press(&mut i, KeyCode::Char('f'), KeyModifiers::ALT);
    assert_eq!(i.cur, 12);
    press(&mut i, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(i.buf, "αβγδ εζη ");
    press(&mut i, KeyCode::Left, KeyModifiers::ALT);
    press(&mut i, KeyCode::Left, KeyModifiers::ALT);
    press(&mut i, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(i.buf, "αβγδ εζη ");
    i.cur = 8;
    press(&mut i, KeyCode::Char('w'), KeyModifiers::CONTROL);
    assert_eq!(i.buf, "αβγδ  ");
    press(&mut i, KeyCode::Char('\u{17}'), KeyModifiers::NONE);
    assert_eq!(i.buf, " ");
}

#[test]
fn input_moves_between_lines() {
    let mut i = inp("abcd\nef\nghijk");
    i.cur = 3;
    i.down();
    assert_eq!(i.cur, 7); // end of "ef"
    i.down();
    assert_eq!(i.cur, 10); // col 2 of "ghijk"
    i.down();
    assert_eq!(i.cur, 13);
    i.up();
    i.up();
    assert_eq!(i.cur, 2);
    i.up();
    assert_eq!(i.cur, 0);
    i.cur = 7;
    i.home();
    assert_eq!(i.cur, 5);
    i.end();
    assert_eq!(i.cur, 7);
    i.kill_to_start();
    assert_eq!(i.buf, "abcd\n\nghijk");
    press(&mut i, KeyCode::Enter, KeyModifiers::ALT);
    assert_eq!(i.buf, "abcd\n\n\nghijk");
}

#[test]
fn input_cursor_layout_wraps() {
    let mut i = inp("abcdef\nxy");
    let (rows, pos) = i.layout(4);
    assert_eq!(rows, vec!["abcd", "ef", "xy"]);
    assert_eq!(pos, (2, 2));
    i.cur = 4;
    assert_eq!(i.layout(4).1, (1, 0));
    i.cur = 6;
    assert_eq!(i.layout(4).1, (1, 2));
    let i = inp("abcd");
    assert_eq!(i.layout(4).1, (1, 0));
}
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyEventState;
use ratatui::Terminal;

fn key(s: &str) -> Vec<KeyEvent> {
    let k = |code, m| KeyEvent { code, modifiers: m, kind: KeyEventKind::Press, state: KeyEventState::NONE };
    let none = KeyModifiers::NONE;
    match s {
        "down" => vec![k(KeyCode::Down, none)],
        "up" => vec![k(KeyCode::Up, none)],
        "tab" => vec![k(KeyCode::Tab, none)],
        "enter" => vec![k(KeyCode::Enter, none)],
        "esc" => vec![k(KeyCode::Esc, none)],
        "pgdn" => vec![k(KeyCode::PageDown, none)],
        "ctrl]" => vec![k(KeyCode::Char(']'), KeyModifiers::CONTROL)],
        "ctrlu" => vec![k(KeyCode::Char('u'), KeyModifiers::CONTROL)],
        "left" => vec![k(KeyCode::Left, none)],
        "right" => vec![k(KeyCode::Right, none)],
        "home" => vec![k(KeyCode::Home, none)],
        "bs" => vec![k(KeyCode::Backspace, none)],
        _ => match s.strip_prefix("text:") {
            Some(t) => t.replace('_', " ").chars().map(|c| k(KeyCode::Char(c), none)).collect(),
            None => s.chars().map(|c| k(KeyCode::Char(c), none)).collect(),
        },
    }
}

/// Scrolling the log down stops at the end: the draw (follow mode) must not pull it back up.
#[test]
fn log_scroll_stops_at_end() {
    let (lines, h) = (100usize, 20u16);
    let draw = |scroll: u16, follow: bool| if follow { max_scroll(lines, h, true) as u16 } else { scroll };
    let (mut scroll, mut follow) = (0u16, false);
    for _ in 0..20 {
        let before = scroll;
        (scroll, follow) = scroll_step(scroll, h as i32 / 2, lines, h, true);
        scroll = draw(scroll, follow);
        assert!(scroll >= before, "scrolled down from {before} but ended at {scroll}");
    }
    assert_eq!(scroll, 80, "last line at the bottom of the pane");
    assert!(follow, "at the bottom: follow new entries");
    (scroll, follow) = scroll_step(scroll, -3, lines, h, true);
    assert_eq!((draw(scroll, follow), follow), (77, false), "scrolling up releases follow");
    (scroll, follow) = scroll_step(scroll, 3, lines, h, true);
    assert_eq!((draw(scroll, follow), follow), (80, true), "back at the bottom: follow again");
    // the wheel (3 lines) reaches the same end
    let (s, f) = scroll_step(78, 3, lines, h, true);
    assert_eq!((s, f), (80, true));
}

#[test]
fn short_log_stays_at_top() {
    assert_eq!(scroll_step(0, 10, 5, 20, true), (0, true));
    assert_eq!(scroll_step(0, -3, 5, 20, true), (0, false));
}

/// A long question wraps into many screen rows; scrolling the card must still reach the
/// answers under it and the last History line (T-7).
#[test]
fn card_scrolls_past_wrapped_question_to_answers() {
    let para = "Plan (details in Plan/Acceptance): a workflow gives every push to main the next version, tags the commit, builds tf, and publishes a release whose notes are the commit messages since the previous version.";
    let mut q = format!("- [12-03 01:03 lead] {para}");
    for i in 1..=4 {
        q.push_str(&format!("\n\n{i}) {para}"));
    }
    q.push_str("\n  - [12-03 01:05 you] change; only tag\n  - [12-03 01:07 you] change release tag instead of master commit");
    let mut hist: String = (0..5).map(|i| format!("- 12-03 01:0{i} lead: history line {i}\n")).collect();
    hist.push_str("- 12-03 01:09 lead: the last history line");
    let (w, h) = (60u16, 16u16);
    // wrapped as if the pane were wider than it is, so the Paragraph wraps them again
    let mut lines = vec![heading("Questions")];
    lines.extend(entry_lines(&q, 200, true));
    lines.push(heading("History"));
    lines.extend(entry_lines(&hist, 200, false));
    let unwrapped = lines.len();
    let p = card_paragraph(lines);
    let max = max_scroll(card_rows(&p, w), h, false);
    assert!(max > max_scroll(unwrapped, h, false), "the question wraps: more rows than lines");
    let screen = |scroll: usize| {
        let area = Rect::new(0, 0, w, h);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(p.clone().scroll((scroll as u16, 0)), area, &mut buf);
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>()).collect::<Vec<_>>().join("\n")
    };
    assert!((0..=max).any(|s| screen(s).contains("only tag")), "first answer reachable");
    assert!((0..=max).any(|s| screen(s).contains("instead of master")), "second answer reachable");
    assert!(screen(max).contains("the last history line"), "end of the card reachable");
}

fn plain(lines: &[Line]) -> Vec<String> {
    lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect()
}

/// T-4's two rounds, as the card stores them (T-8).
const T4_QUESTIONS: &str = "- [12-03 01:05 lead] Plan: rewrite history.
Questions:
1) Save a copy first?
Reply 'ok' to approve.
  - [12-03 01:07 you] 1. ok; keep copy
2. ok; it is np
- [12-03 01:12 lead] Something changed.
Options:
A) rewrite both
  - [12-03 01:15 you] rewrite it too";

#[test]
fn questions_rounds_are_separated() {
    let rows = plain(&entry_lines(T4_QUESTIONS, 60, true));
    let rules: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.trim_start().starts_with('─')).map(|(i, _)| i).collect();
    assert_eq!(rules.len(), 1, "one rule between two rounds, none before the first: {rows:#?}");
    assert!(rows[rules[0] - 1].contains("2. ok; it is np"), "the rule ends round 1: {rows:#?}");
    assert!(rows[rules[0] + 1].contains("01:12 lead"), "round 2 starts after it: {rows:#?}");
    assert!(rows.iter().all(|r| r.chars().count() <= 60), "the rule fits the pane");
    // Decisions/History get no rules
    let hist = plain(&entry_lines("- 12-03 01:20 main: created\n- 12-03 01:38 you: Backlog → ToDo", 60, false));
    assert_eq!(hist.len(), 2);
}

#[test]
fn continuation_lines_sit_under_their_entry() {
    let rows = plain(&entry_lines(T4_QUESTIONS, 60, true));
    let col = |needle: &str| {
        let r = rows.iter().find(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle} missing: {rows:#?}"));
        r.find(needle).map(|b| r[..b].chars().count()).unwrap()
    };
    // the lead's question: "  01:05 lead   Plan…", the lines after it start under "Plan"
    assert_eq!(col("Plan: rewrite"), 15);
    for l in ["Questions:", "1) Save a copy", "Reply 'ok'", "Options:", "A) rewrite both"] {
        assert_eq!(col(l), 15, "{l}");
    }
    // the answer: "    ↳ 01:07 you    1. ok…", its second line under "1."
    assert_eq!(col("1. ok; keep copy"), 19);
    assert_eq!(col("2. ok; it is np"), 19, "a multi-line answer keeps its shape");
    assert_eq!(col("rewrite it too"), 19);
}

#[test]
fn long_entries_wrap_under_their_text() {
    let long = "word ".repeat(40);
    for (s, rounds) in [(format!("- [12-03 01:05 lead] {long}"), true), (format!("- 12-03 01:05 lead: {long}"), false)] {
        let rows = plain(&entry_lines(&s, 50, rounds));
        assert!(rows.len() > 3, "wraps: {rows:#?}");
        assert!(rows.iter().all(|r| r.chars().count() <= 50), "fits the pane: {rows:#?}");
        assert!(rows[1..].iter().all(|r| r.starts_with(&" ".repeat(15)) && !r[15..].starts_with(' ')), "hanging indent: {rows:#?}");
    }
    // a checklist line inside a question is its text, not a new round
    let rows = plain(&entry_lines("- [12-03 01:05 lead] Pick:\n- [ ] one\n  - [12-03 01:07 you] one", 50, true));
    assert!(rows.iter().all(|r| !r.contains('─')), "{rows:#?}");
    assert_eq!(rows[1], format!("{}- [ ] one", " ".repeat(15)));
    // not an entry: plain text keeps the old 2-space margin
    assert_eq!(plain(&entry_lines("just text", 50, false)), vec!["  just text"]);
}

#[test]
fn sessions_group_lists_main_first_then_extras_in_order() {
    let rows = session_rows(&["research".to_string(), "session 2".to_string()]);
    let text: Vec<String> = rows
        .iter()
        .map(|r| match r {
            Row::Header(h) => format!("H:{h}"),
            Row::Session(n) => format!("S:{n}"),
            Row::Dispatcher => "D".into(),
            _ => "?".into(),
        })
        .collect();
    assert_eq!(text, ["H:SESSIONS", "D", "S:main", "S:research", "S:session 2"]);
    assert_eq!(session_rows(&[]).len(), 3, "the dispatcher and main are always there");
}

fn line_text(l: &Line) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn dispatcher_row_shows_state_and_a_button_only_when_it_makes_sense() {
    let running = line_text(&dispatcher_line(W, Dot::Running));
    let stopped = line_text(&dispatcher_line(W, Dot::Stopped));
    let old = line_text(&dispatcher_line(W, Dot::OldBuild));
    assert!(running.contains("dispatcher") && !running.contains("start") && !running.contains("restart"));
    assert!(stopped.contains("stopped") && stopped.trim_end().ends_with("start"));
    assert!(old.contains("old build") && old.trim_end().ends_with("restart"));
    for l in [&running, &stopped, &old] {
        assert_eq!(l.chars().count(), W, "fills the row: {l:?}");
    }
    assert_eq!(session_button(&Row::Dispatcher, W, W - 1), Some(SessBtn::Dispatcher));
    assert_eq!(session_button(&Row::Dispatcher, W, 2), None);
}

#[test]
fn dispatcher_row_opens_a_read_only_view_and_cannot_be_closed_or_renamed() {
    let mut app = app_with_sessions();
    app.daemon_on = true;
    app.outdated.clear();
    // rows: T-1, T-2, header, dispatcher
    click(&mut app, 3, 1 + 3);
    assert_eq!(app.view, View::Dispatcher);
    assert_eq!(app.sel_sess.as_deref(), Some(DISP_KEY));
    assert!(app.sess.is_none(), "no process behind it");
    app.close_selected_session();
    app.rename_selected_session();
    assert!(app.input().is_none());
    assert_eq!(app.sel_sess.as_deref(), Some(DISP_KEY), "still there");
    // running and current: the button end only opens the view
    click(&mut app, 1 + (W - 1) as u16, 1 + 3);
    assert_eq!(app.view, View::Dispatcher);
    // it draws the view's own filter line; the header text and events come from the real dispatcher
    // state of this machine (status/gh files, scrolled to the end), so they are not asserted here
    // (the header content is covered in dispatch_events tests)
    // (the filter is read from <home>/tui-dispfilter by App::new, so set it here)
    app.disp_filter = dispatch_events::LogFilter::All;
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
    t.draw(|f| app.draw_dispatcher(f, f.area())).unwrap();
    let s: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
    assert!(s.contains("filter: all"), "{s}");
    // moving to a task leaves the view
    app.move_sel(1);
    assert_eq!(app.view, View::Card);
}

fn test_project(name: &str, front: &str) -> Project {
    let card = Card::parse(std::path::PathBuf::from("PROJECT.md"), &format!("---\nname: {name}\n{front}---\n")).unwrap();
    Project { name: name.into(), dir: std::path::PathBuf::new(), path: None, card }
}

#[test]
fn max_leads_help_says_in_place_runs_one() {
    assert!(max_leads_help(&test_project("a", "max_leads: 3\n")).contains("1 at a time"), "in_place by default");
    assert!(max_leads_help(&test_project("a", "workspace: in_place\nmax_leads: 2\n")).contains("1 at a time"));
    assert_eq!(max_leads_help(&test_project("a", "workspace: copy\nmax_leads: 2\n")), "tasks of this project worked on at the same time");
}

#[test]
fn lead_limit_reads_max_leads_like_the_dispatcher() {
    assert_eq!(run::lead_limit(&test_project("a", "")), 1, "in_place by default: one lead");
    assert_eq!(run::lead_limit(&test_project("a", "max_leads: 3\n")), 1, "in_place caps max_leads");
    assert_eq!(run::lead_limit(&test_project("a", "workspace: in_place   # in_place | copy\nmax_leads: 2\n")), 1);
    assert_eq!(run::lead_limit(&test_project("a", "workspace: copy\n")), 1, "default 1");
    assert_eq!(run::lead_limit(&test_project("a", "workspace: copy\nmax_leads: 3\n")), 3);
    assert_eq!(run::lead_limit(&test_project("a", "workspace: copy\nmax_leads: 0\n")), 1, "at least 1");
    assert_eq!(run::lead_limit(&test_project("a", "workspace: copy\nmax_leads: lots\n")), 1, "junk → 1");
}

#[test]
fn leads_label_shows_limit_only_when_more_can_run() {
    assert_eq!(leads_label(1, &test_project("a", "max_leads: 2\n")), "w:1");
    assert_eq!(leads_label(0, &test_project("a", "workspace: in_place\n")), "w:0");
    assert_eq!(leads_label(1, &test_project("a", "workspace: copy\nmax_leads: 2\n")), "w:1/2");
}

#[test]
fn space_row_fits_and_keeps_leads_live_mark_and_count() {
    let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let s = Space { project: test_project("taskflow", ""), waiting: 2, unseen: 1, running: 1 };
    let l = space_line(&s, true, true, 29);
    assert_eq!(text(&l), "● taskflow w:1 ◉         2 ✕ ");
    assert_eq!(l.spans[2].style.fg, Some(Color::Green), "running leads are green");
    let long =
        Space { project: test_project("a-very-long-project-name", "workspace: copy\nmax_leads: 3\n"), waiting: 12, unseen: 0, running: 0 };
    let l = space_line(&long, false, true, 23);
    let t = text(&l);
    assert_eq!(t.chars().count(), 23, "fills the row exactly: {t:?}");
    assert!(t.starts_with("  a-very") && t.contains(" w:0/3 ◉") && t.ends_with("12 ✕ "), "{t:?}");
    assert_eq!(l.spans[2].style.fg, Some(Color::DarkGray), "idle is dim");
}

fn draw_text(w: u16, h: u16, app: &mut App) -> (String, Option<ratatui::layout::Position>) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw_input(f, f.area())).unwrap();
    let buf = term.backend().buffer();
    let text = (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    let cur = term.get_cursor_position().ok();
    (text, cur)
}

#[test]
fn tall_input_stays_inside_the_screen() {
    let mut app = App::new(None).unwrap();
    let long: String = (0..200).map(|i| format!("line {i}\n")).collect::<String>() + "the very end";
    for (w, h) in [(170, 50), (60, 20), (20, 8), (10, 3), (4, 1), (1, 1)] {
        for kind in [InputKind::Answer("T-1".into()), InputKind::Confirm("x".into(), Action::Accept)] {
            let mut inp = Input::new(kind, "prompt".into());
            inp.set(long.clone());
            app.show_input(inp);
            let (text, cur) = draw_text(w, h, &mut app);
            if w >= 60 && matches!(app.input().unwrap().kind, InputKind::Answer(_)) {
                assert!(text.contains("the very end"), "cursor row visible at {w}x{h}:\n{text}");
                let cur = cur.expect("cursor set");
                assert!(cur.y < h && cur.x < w);
            }
        }
    }
}

#[test]
fn popups_fit_tiny_screens() {
    let a = Rect::new(0, 0, 20, 8);
    for (w, h, y) in [(100, 90, 2), (3, 3, 7), (0, 0, 0), (20, 8, 5)] {
        let r = popup_rect(a, w, h, y);
        assert!(r.x >= a.x && r.y >= a.y && r.right() <= a.right() && r.bottom() <= a.bottom(), "{r:?}");
    }
    let r = popup_rect(Rect::new(0, 0, 170, 50), 100, 48, 16);
    assert_eq!((r.y, r.height), (2, 48), "tall box moves up");
    let r = popup_rect(Rect::new(0, 0, 170, 50), 100, 10, 16);
    assert_eq!(r.y, 16, "box that fits stays at the 1/3 mark");
}

#[test]
fn scrub_removes_controls() {
    use ratatui::{buffer::Buffer, layout::Rect, text::Line, widgets::Widget};
    let mut b = Buffer::empty(Rect::new(0, 0, 20, 1));
    Line::raw("a\rb\x1b[31m\x08c\td").render(Rect::new(0, 0, 20, 1), &mut b);
    super::draw::scrub(&mut b);
    assert!(b.content.iter().all(|c| !c.symbol().chars().any(|x| x.is_control())));
}

#[test]
fn base64_pads() {
    assert_eq!(base64(b"hello"), "aGVsbG8=");
    assert_eq!(base64(b"ab"), "YWI=");
    assert_eq!(base64(b"abc"), "YWJj");
    assert_eq!(base64("αβγδεζ".as_bytes()), "zrHOss6zzrTOtc62");
}

/// Drag over the open card: only cells inside the card are selected, the text comes from the screen.
/// TF_TEST_HOME=<scratch home with project calc and task T-1> cargo test card_drag_selects -- --ignored
#[test]
#[ignore]
fn card_drag_selects() {
    let mut app = App::new(Some("calc")).unwrap();
    let mut term = Terminal::new(TestBackend::new(132, 34)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    app.on_key(key("enter").remove(0));
    term.draw(|f| app.draw(f)).unwrap();
    let a = app.card_area;
    assert!(a.width > 10, "card is open");
    let ev = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
    // start outside the card: nothing
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 0, a.y));
    assert!(app.card_sel.is_none());
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), a.x, a.y));
    app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 500, 500));
    term.draw(|f| app.draw(f)).unwrap();
    let (_, end) = app.card_sel.unwrap();
    assert_eq!(end, (a.right() - 1, a.bottom() - 1), "clamped to the card");
    assert!(app.card_sel_text.split('\n').count() as u16 == a.height, "{}", app.card_sel_text);
    assert!(app.card_sel_text.lines().all(|l| l.chars().count() <= a.width as usize));
    println!("{}", app.card_sel_text);
}

#[test]
fn session_history_scrolls_deeper_than_one_screen() {
    let mut p = vt100::Parser::new(5, 20, session::SCROLLBACK);
    for i in 0..100 {
        p.process(format!("line {i}\r\n").as_bytes());
    }
    scroll_history(&mut p, 50);
    assert_eq!(p.screen().scrollback(), 50);
    assert!(p.screen().contents().contains("line 4"), "{}", p.screen().contents());
    scroll_history(&mut p, 1000);
    assert!(p.screen().contents().starts_with("line 0"));
    scroll_history(&mut p, -3);
    scroll_history(&mut p, i32::MIN);
    assert_eq!(p.screen().scrollback(), 0);
    // the alternate screen has no history to scroll
    p.process(b"\x1b[?1049h");
    scroll_history(&mut p, 5);
    assert_eq!(p.screen().scrollback(), 0);
}

#[test]
fn wheel_report_for_claude() {
    assert_eq!(wheel_bytes(true, 3, 4, vt100::MouseProtocolEncoding::Sgr), b"\x1b[<64;3;4M");
    assert_eq!(wheel_bytes(false, 3, 4, vt100::MouseProtocolEncoding::Default), vec![27, b'[', b'M', 97, 35, 36]);
}

#[test]
fn card_keeps_half_screen_overscroll() {
    assert_eq!(max_scroll(100, 20, false), 90);
    assert_eq!(scroll_step(85, 10, 100, 20, false).0, 90);
    assert_eq!(max_scroll(100, 20, true), 80);
}

#[test]
#[ignore]
/// TF_TEST_HOME=<scratch home with project calc and task T-7> cargo test beep_on_new_attention -- --ignored
fn beep_on_new_attention() {
    let _env = crate::test_env::home_lock();
    std::env::set_var("TF_NO_SOUND", "1");
    let mut app = App::new(Some("calc")).unwrap();
    app.refresh();
    assert_eq!(app.beeps, 0, "nothing new yet");
    let before = app.spaces[app.cur].unseen;
    let mut t = Tracker::load(app.spaces[app.cur].project.clone()).unwrap();
    ops::change_status(&mut t, "T-7", "todo", "you", None, false).unwrap();
    ops::change_status(&mut t, "T-7", "in_progress", "tf", None, false).unwrap();
    ops::change_status(&mut t, "T-7", "needs_input", "lead", Some("question"), false).unwrap();
    app.refresh();
    assert_eq!(app.beeps, 1);
    assert_eq!(app.spaces[app.cur].unseen, before + 1);
    app.refresh();
    assert_eq!(app.beeps, 1, "no second beep for the same thing");
    app.sel = Some("T-7".into());
    app.mark_seen();
    assert_eq!(app.spaces[app.cur].unseen, before);
}

/// Manual visual check, prints the screen after the keys:
/// TF_TEST_HOME=… TF_NO_SOUND=1 TF_SNAP_KEYS="down l" cargo test snapshot -- --ignored --nocapture
#[test]
#[ignore]
fn snapshot() {
    let keys = std::env::var("TF_SNAP_KEYS").unwrap_or_default();
    let project = std::env::var("TF_SNAP_PROJECT").ok();
    let mut app = App::new(project.as_deref()).unwrap();
    let mut term =
        Terminal::new(TestBackend::new(std::env::var("TF_SNAP_W").ok().and_then(|v| v.parse().ok()).unwrap_or(132), 34)).unwrap();
    for k in keys.split_whitespace() {
        app.pump_session();
        term.draw(|f| app.draw(f)).unwrap();
        if let Some(secs) = k.strip_prefix("wait:") {
            std::thread::sleep(Duration::from_secs_f64(secs.parse().unwrap()));
            continue;
        }
        // click:x,y (left button) or wheel:x,y,±1
        if let Some(xy) = k.strip_prefix("click:").or_else(|| k.strip_prefix("wheel:")) {
            let v: Vec<i32> = xy.split(',').map(|n| n.parse().unwrap()).collect();
            let kind = if k.starts_with("click:") {
                MouseEventKind::Down(MouseButton::Left)
            } else if v[2] > 0 {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            };
            app.on_mouse(MouseEvent { kind, column: v[0] as u16, row: v[1] as u16, modifiers: KeyModifiers::NONE });
            continue;
        }
        for e in key(k) {
            app.on_key(e);
        }
    }
    app.pump_session();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    for y in 0..buf.area.height {
        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect();
        println!("{}", line.trim_end());
    }
}

#[test]
fn review_banner_without_outcome_says_so() {
    let text = "---\nid: T-1\ntitle: \"t\"\nstatus: review\noutcome:\n---\n\n## History\n";
    let c = Card::parse(std::path::PathBuf::from("T-1.md"), text).unwrap();
    let (_, lines) = attention_banner(&c).unwrap();
    let all: String = lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("no outcome") && all.contains("accept → Done") && all.contains("accept → Failed"), "{all}");
}

fn click(app: &mut App, x: u16, y: u16) {
    app.on_mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y, modifiers: KeyModifiers::NONE });
}

/// An app with a SESSIONS group (main, research, a very long name) and two tasks above it,
/// the left list at (0,0) 38 wide.
fn app_with_sessions() -> App {
    let mut app = App::new(None).unwrap();
    let long = "an-extremely-long-session-name-that-cannot-fit".to_string();
    app.rows = vec![Row::Task("T-1".into()), Row::Task("T-2".into())];
    app.rows.extend(session_rows(&["research".to_string(), long]));
    app.tasks_area = Rect::new(0, 0, 38, 20);
    app.list = ListState::default();
    app.spaces = vec![Space { project: test_project("p", ""), waiting: 0, unseen: 0, running: 0 }];
    app.cur = 0;
    app.groups = Groups::default();
    app.groups_path = None;
    app.sel = Some("T-1".into());
    app.sel_sess = None;
    app.close_overlay(OverlayKind::Input);
    app.close_overlay(OverlayKind::Picker);
    app.close_overlay(OverlayKind::Settings);
    app.live.clear();
    app
}

// list row i is on screen row i + 1 (border); inner columns start at x = 1, 36 cells wide
const W: usize = 36;

#[test]
fn session_button_hit_testing() {
    let header = Row::Header(SESSIONS_HEADER.into());
    let extra = Row::Session("research".into());
    let main = Row::Session(session::MAIN.into());
    assert_eq!(session_button(&header, W, W - 1), Some(SessBtn::Add));
    assert_eq!(session_button(&header, W, W - 3), Some(SessBtn::Add));
    assert_eq!(session_button(&header, W, 2), None);
    assert_eq!(session_button(&Row::Header("TODO".into()), W, W - 1), None);
    assert_eq!(session_button(&extra, W, W - 1), Some(SessBtn::Close));
    assert_eq!(session_button(&extra, W, W - 2), Some(SessBtn::Close));
    assert_eq!(session_button(&extra, W, W - 3), Some(SessBtn::Rename));
    assert_eq!(session_button(&extra, W, W - 5), Some(SessBtn::Rename));
    assert_eq!(session_button(&extra, W, W - 6), None);
    assert_eq!(session_button(&extra, W, 3), None, "the name is a plain click");
    for c in 0..W {
        let want = if (W - 9..=W - 7).contains(&c) {
            Some(SessBtn::Restart)
        } else if (W - 12..=W - 10).contains(&c) {
            Some(SessBtn::Copy)
        } else {
            None
        };
        assert_eq!(session_button(&main, W, c), want, "main has only ⧉ ↻");
    }
}

#[test]
fn session_rows_keep_buttons_and_truncate_names() {
    let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let h = text(&sessions_header_line(W));
    assert!(h.starts_with("SESSIONS") && h.ends_with("[+]") && h.chars().count() == W, "{h:?}");
    let m = text(&session_line("main", W, false, true));
    assert!(!m.contains('✎') && !m.contains('✕'), "{m:?}");
    let r = text(&session_line("research", W, true, false));
    assert_eq!(r.chars().count(), W, "{r:?}");
    assert!(r.starts_with("●") && r.contains("research") && r.trim_end().ends_with('✕') && r.contains('✎'), "{r:?}");
    let long = text(&session_line("an-extremely-long-session-name-that-cannot-fit", W, false, false));
    assert_eq!(long.chars().count(), W, "{long:?}");
    assert!(long.contains('…') && long.contains('✎') && long.trim_end().ends_with('✕'), "{long:?}");
    // the button columns match what hit-testing says
    let cells: Vec<char> = long.chars().collect();
    let row = Row::Session("x".into());
    assert_eq!(cells[W - 1 - 1], '✕');
    assert_eq!(session_button(&row, W, W - 2), Some(SessBtn::Close));
    assert_eq!(cells[W - 5], '✎');
    assert_eq!(session_button(&row, W, W - 5), Some(SessBtn::Rename));
    assert_eq!(cells[W - 8], '↻');
    assert_eq!(session_button(&row, W, W - 8), Some(SessBtn::Restart));
    assert_eq!(cells[W - 11], '⧉');
    assert_eq!(session_button(&row, W, W - 11), Some(SessBtn::Copy));
    let main_line = text(&session_line("main", W, false, true));
    assert_eq!(main_line.chars().nth(W - 8), Some('↻'), "{main_line:?}");
    // even a tiny pane doesn't panic
    for w in 0..12 {
        let _ = session_line("research", w, false, false);
        let _ = sessions_header_line(w);
    }
}

#[test]
fn header_button_click_opens_the_new_session_prompt() {
    let mut app = app_with_sessions();
    let header_y = 1 + 2; // after the two tasks
    click(&mut app, 1 + (W - 2) as u16, header_y);
    assert!(matches!(app.input().map(|i| &i.kind), Some(InputKind::NewSession)));
    // elsewhere on the header: nothing
    app.close_overlay(OverlayKind::Input);
    click(&mut app, 3, header_y);
    assert!(app.input().is_none());
}

#[test]
fn spaces_plus_button_opens_the_project_picker() {
    let mut app = app_with_sessions();
    app.spaces_area = Rect::new(0, 0, 40, 4);
    click(&mut app, 10, 0);
    assert!(app.picker().is_some());
    app.close_overlay(OverlayKind::Picker);
    click(&mut app, 3, 0); // on the word 'spaces': nothing
    assert!(app.picker().is_none());
}

#[test]
fn project_picker_over_the_session_takes_the_keys() {
    let mut app = app_with_sessions();
    app.view = View::Session;
    app.spaces_area = Rect::new(0, 0, 40, 4);
    click(&mut app, 10, 0);
    assert!(app.picker().is_some());
    let sel = app.picker().unwrap().sel;
    for e in key("down") {
        app.on_key(e);
    }
    assert_ne!(app.picker().expect("still open").sel, sel, "down moved the picker");
    for e in key("esc") {
        app.on_key(e);
    }
    assert!(app.picker().is_none(), "esc closed the picker");
    assert_eq!(app.view, View::Session);
}

fn conv(id: &str, title: &str) -> session::Conversation {
    session::Conversation { id: id.into(), title: title.into(), mtime: 0 }
}

const ID1: &str = "11111111-1111-4111-8111-111111111111";
const ID2: &str = "22222222-2222-4222-8222-222222222222";

#[test]
fn pick_step_navigates_and_returns_the_chosen_id() {
    let mut app = app_with_sessions();
    app.open_pick(Some("work".into()), vec![conv(ID1, "first"), conv(ID2, "second")]);
    for k in ["down", "down", "down", "up"] {
        for e in key(k) {
            app.on_key(e);
        }
    }
    let Some(InputKind::Pick(st)) = app.input().map(|i| &i.kind) else { panic!("pick step") };
    assert_eq!(st.sel, Some(0), "down x3 stops at the last, up goes one back");
    for e in key("up") {
        app.on_key(e);
    }
    let Some(InputKind::Pick(st)) = app.input().map(|i| &i.kind) else { panic!() };
    assert_eq!(st.sel, None, "up from the first: the new-conversation entry");
}

#[test]
fn name_step_leads_to_the_pick_step() {
    let mut app = app_with_sessions();
    app.open_input(InputKind::NewSession, "New session".into());
    for e in key("text:ab").into_iter().chain(key("enter")) {
        app.on_key(e);
    }
    let inp = app.input().expect("second step");
    assert!(matches!(&inp.kind, InputKind::Pick(st) if st.new_name.as_deref() == Some("ab")));
}

#[test]
fn pick_enter_with_a_bad_id_flashes_an_error_and_esc_skips() {
    // a new session asks for an account when TASKFLOW_HOME (set by other tests) has two
    let _home_lock = crate::test_env::home_lock();
    let mut app = app_with_sessions();
    app.open_pick(Some("x".into()), vec![]);
    for e in key("text:nope").into_iter().chain(key("enter")) {
        app.on_key(e);
    }
    assert!(app.input().is_none());
    let (m, err, _) = app.msg.clone().expect("error flash");
    assert!(err, "{m}");
}

#[test]
fn adopt_pick_leads_to_a_confirmation_about_main_old() {
    let mut app = app_with_sessions();
    app.sel_sess = Some(session::MAIN.into());
    app.open_pick(None, vec![conv(ID1, "first")]);
    for e in key("down").into_iter().chain(key("enter")) {
        app.on_key(e);
    }
    let inp = app.input().expect("confirmation");
    assert!(matches!(&inp.kind, InputKind::Confirm(id, Action::AdoptMain) if id == ID1));
    assert!(inp.prompt.contains("main (old)"), "{}", inp.prompt);
    // esc in the adopt pick cancels, nothing follows
    app.close_overlay(OverlayKind::Input);
    app.open_pick(None, vec![conv(ID1, "first")]);
    for e in key("esc") {
        app.on_key(e);
    }
    assert!(app.input().is_none());
    // enter with nothing picked: nothing
    app.open_pick(None, vec![conv(ID1, "first")]);
    for e in key("enter") {
        app.on_key(e);
    }
    assert!(app.input().is_none());
}

#[test]
fn pick_popup_draws() {
    let mut app = app_with_sessions();
    app.open_pick(Some("work".into()), vec![conv(ID1, "first"), conv(ID2, "second")]);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw_input(f, f.area())).unwrap();
    let s: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
    assert!(s.contains("first") && s.contains("second") && s.contains("(new conversation)"));
}

#[test]
fn rename_button_opens_a_prefilled_prompt_and_close_asks_for_a_live_session() {
    let mut app = app_with_sessions();
    let research_y = 1 + 5;
    click(&mut app, 1 + (W - 4) as u16, research_y);
    let inp = app.input().expect("rename prompt");
    assert!(matches!(&inp.kind, InputKind::RenameSession(n) if n == "research"));
    assert_eq!(inp.buf, "research");
    assert_eq!(app.sel_sess.as_deref(), Some("research"), "the row got selected");
    app.close_overlay(OverlayKind::Input);
    app.live = vec![session::LiveSession { project: "p".into(), name: "research".into(), pid: 1, clients: 0, last_output: 1 }];
    click(&mut app, 1 + (W - 1) as u16, research_y);
    let inp = app.input().expect("confirmation");
    assert!(matches!(&inp.kind, InputKind::Confirm(n, Action::CloseSession) if n == "research"), "{:?}", inp.prompt);
    // main: no buttons; a click on its right edge just opens it (nothing to confirm)
    app.close_overlay(OverlayKind::Input);
    let main_row = app.rows.iter().position(|r| matches!(r, Row::Session(n) if n == session::MAIN)).expect("main's row");
    click(&mut app, 1 + (W - 1) as u16, 1 + main_row as u16);
    assert_eq!(app.sel_sess.as_deref(), Some(session::MAIN), "the click landed on main");
    assert!(app.input().is_none());
}

#[test]
fn prompt_keys_go_to_the_prompt_not_to_claude_and_esc_returns_to_the_session() {
    let mut app = app_with_sessions();
    app.view = View::Session;
    click(&mut app, 1 + (W - 2) as u16, 1 + 2);
    assert!(app.input().is_some());
    for e in key("N").into_iter().chain(key("a")) {
        app.on_key(e);
    }
    assert_eq!(app.input().unwrap().buf, "Na", "typed into the prompt");
    for e in key("esc") {
        app.on_key(e);
    }
    assert!(app.input().is_none());
    assert_eq!(app.view, View::Session, "focus is back on the session");
    app.on_paste("x");
}

#[test]
fn task_click_leaves_the_session_view() {
    let mut app = app_with_sessions();
    app.view = View::Session;
    click(&mut app, 5, 1 + 1);
    assert_eq!(app.view, View::Card, "only the card is shown");
    assert_eq!(app.sel.as_deref(), Some("T-2"));
    assert!(app.sess.is_none());
    // clicking the same task again keeps the card
    click(&mut app, 5, 1 + 1);
    assert_eq!(app.view, View::Card);
}

#[test]
fn unseen_marker_shows_for_a_session_off_screen() {
    let mut app = app_with_sessions();
    app.live = vec![session::LiveSession { project: "p".into(), name: "research".into(), pid: 1, clients: 0, last_output: 10 }];
    app.last_seen.insert(("p".into(), "research".into()), 5);
    app.view = View::Card;
    assert!(app.has_unseen("p", "research"));
    assert!(session_line("research", W, app.has_unseen("p", "research"), true).spans[0].content.starts_with('●'));
    app.mark_viewed();
    assert!(app.has_unseen("p", "research"), "a card on screen doesn't mark it seen");
}

fn scr(rows: u16, cols: u16, data: &str) -> vt100::Parser {
    let mut p = vt100::Parser::new(rows, cols, 100);
    p.process(data.as_bytes());
    p
}

#[test]
fn screen_text_plain_wide_wrapped_and_scrolled() {
    let p = scr(3, 10, "hello  \r\nαβγδεζ ηθι\r\n你好x");
    let s = p.screen();
    assert_eq!(screen_text(s, (0, 0), (9, 2)), "hello\nαβγδεζ ηθι\n你好x");
    assert_eq!(screen_text(s, (9, 2), (0, 0)), "hello\nαβγδεζ ηθι\n你好x");
    assert_eq!(screen_text(s, (2, 0), (3, 1)), "llo\nαβγδ");
    assert_eq!(screen_text(s, (0, 2), (3, 2)), "你好");
    let w = scr(2, 5, "abcdefgh");
    assert_eq!(screen_text(w.screen(), (0, 0), (4, 1)), "abcdefgh");
    let mut h = scr(2, 6, "one\r\ntwo\r\nthree\r\nfour");
    h.set_scrollback(2);
    assert_eq!(screen_text(h.screen(), (0, 0), (5, 1)), "one\ntwo");
}

#[test]
fn session_drag_arms() {
    let mut app = App::new(None).unwrap();
    app.view = View::Session;
    app.sess_area = Rect::new(10, 5, 20, 8);
    app.screen.process(b"hello world");
    let ev = |kind, column, row, modifiers| MouseEvent { kind, column, row, modifiers };
    let n = KeyModifiers::NONE;
    // a plain click selects nothing
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 12, 6, n));
    app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 12, 6, n));
    assert!(app.sess_sel.is_none());
    // outside the pane: nothing starts
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 5, 6, n));
    assert!(app.sess_sel.is_none());
    // a drag past the pane is clamped to it
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 10, 5, n));
    app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 200, 90, n));
    assert_eq!(app.sess_sel.map(|s| (s.0, s.1)), Some(((0, 0), (19, 7))));
    // a key to claude clears it
    app.sess_sel_text = "x".into();
    app.on_key(KeyEvent::new(KeyCode::Char('a'), n));
    assert!(app.sess_sel.is_none() && app.sess_sel_text.is_empty());
    // claude with mouse reporting: a plain drag still selects (tf never forwards drags)
    app.screen.process(b"\x1b[?1002h\x1b[?1006h");
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 11, 6, n));
    assert!(app.sess_sel.is_some());
}

#[test]
fn click_report_for_claude() {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
    assert_eq!(click_bytes(3, 4, Mode::ButtonMotion, Enc::Sgr), b"\x1b[<0;3;4M\x1b[<0;3;4m");
    assert_eq!(click_bytes(3, 4, Mode::Press, Enc::Sgr), b"\x1b[<0;3;4M");
    assert_eq!(click_bytes(3, 4, Mode::PressRelease, Enc::Default), b"\x1b[M #$\x1b[M##$");
    assert!(click_bytes(3, 4, Mode::None, Enc::Sgr).is_empty());
    assert!(click_bytes(224, 4, Mode::PressRelease, Enc::Default).is_empty(), "never a wrong cell");
}

#[test]
fn session_click_goes_to_claude_but_drags_do_not() {
    use std::io::Read;
    let mut app = App::new(None).unwrap();
    app.view = View::Session;
    app.sess_area = Rect::new(10, 5, 20, 8);
    app.screen = vt100::Parser::new(8, 20, 100);
    let (sess, mut server) = crate::session::Attached::fake();
    server.set_nonblocking(true).unwrap();
    app.sess = Some(sess);
    let mut gesture = |app: &mut App, to: u16| {
        let ev = |kind, column| MouseEvent { kind, column, row: 6, modifiers: KeyModifiers::NONE };
        app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 12));
        if to != 12 {
            app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), to));
        }
        app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), to));
        let mut buf = [0u8; 256];
        let n = server.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    assert_eq!(gesture(&mut app, 12), "", "claude didn't ask for the mouse");
    app.screen.process(b"\x1b[?1002h\x1b[?1006h");
    // (12, 6) on the terminal is cell (3, 2) of claude's screen
    assert!(gesture(&mut app, 12).ends_with("\x1b[<0;3;2M\x1b[<0;3;2m"));
    assert!(app.sess_sel.is_none());
    // blank cells: the drag selects nothing worth copying, and claude gets nothing
    assert_eq!(gesture(&mut app, 15), "", "a drag stays in tf");
    assert!(app.sess_sel.is_some());
    // scrolled back: the click is dropped
    app.screen.process("line\r\n".repeat(30).as_bytes());
    app.screen.set_scrollback(5);
    assert_eq!(gesture(&mut app, 12), "", "scrolled back");
}

#[test]
fn list_offset_reaches_headers_above_the_selection() {
    // ToDo header, 1 task, CLOSED toggle, 30 closed tasks
    let mut rows = vec![Row::Header("TODO".into()), Row::Task("T-1".into()), Row::Toggle("c", "CLOSED".into())];
    rows.extend((2..32).map(|i| Row::Task(format!("T-{i}"))));
    let h = 8;
    // selection near the bottom: scrolled down, selection visible
    let off = list_offset(&rows, Some(30), 0, h);
    assert_eq!(off, 30 + 1 - h);
    // moving up one row at a time never loses the selection, and the CLOSED header shows up
    let mut off = off;
    for sel in (3..=30).rev() {
        off = list_offset(&rows, Some(sel), off, h);
        assert!(off <= sel && sel < off + h);
    }
    assert_eq!(off, 2, "CLOSED header is the top row at the first closed task");
    // the first task: the very top (ToDo header)
    assert_eq!(list_offset(&rows, Some(1), off, h), 0);
    // a short list never scrolls
    assert_eq!(list_offset(&rows[..3], Some(1), 0, h), 0);
}

fn counts(pairs: &[(&str, &str, u64)]) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut m: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for (r, t, n) in pairs {
        m.entry(r.to_string()).or_default().insert(t.to_string(), *n);
    }
    m
}

/// An app whose only project keeps its PROJECT.md in a temp dir, with the tools screen open on
/// tools Bash / WebFetch / WebSearch (+ skills): Bash called by the worker, WebSearch requested.
fn app_with_tools(tag: &str) -> (App, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("tf-tools-ui-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("PROJECT.md");
    let text = "---\nname: p\nworker_tools_off:\nlead_tools_off:\nreviewer_tools_off:\nlead_skills: on\nworker_skills: on\nreviewer_skills: on\n---\n";
    std::fs::write(&path, text).unwrap();
    let mut app = app_with_sessions();
    let card = Card::parse(path.clone(), text).unwrap();
    app.spaces =
        vec![Space { project: Project { name: "p".into(), dir: dir.clone(), path: None, card }, waiting: 0, unseen: 0, running: 0 }];
    app.set_settings(0);
    app.show_tools(ToolsView {
        general: false,
        row: 0,
        col: 0,
        items: vec!["Bash".into(), "WebFetch".into(), "WebSearch".into()],
        skills_known: 5,
        calls: counts(&[("tf-worker", "Bash", 3)]),
        req: counts(&[("lead", "WebSearch", 2)]),
        have_stats: true,
    });
    (app, path)
}

fn tpress(app: &mut App, s: &str) {
    for k in key(s) {
        app.on_key(k);
    }
}

fn text_of(t: &Terminal<TestBackend>) -> String {
    t.backend().buffer().content().iter().map(|c| c.symbol()).collect()
}

#[test]
fn tools_screen_renders_rows_columns_and_notes() {
    let (app, _) = app_with_tools("draw");
    let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
    t.draw(|f| app.draw_tools(f, f.area())).unwrap();
    let s = text_of(&t);
    for want in
        ["lead", "worker", "reviewer", "Built-in", "WebFetch", "skills (all)", "5 known", "Bash", "(3)", "?2", "~6.8k", "~4.7k", "prompt"]
    {
        assert!(s.contains(want), "missing {want:?} in {s}");
    }
}

#[test]
fn tools_space_toggles_and_persists_to_project_md() {
    let (mut app, path) = app_with_tools("toggle");
    tpress(&mut app, "down"); // WebFetch
    tpress(&mut app, "right"); // worker
    tpress(&mut app, "text:_");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("worker_tools_off: WebFetch"), "{text}");
    assert!(text.contains("lead_tools_off:\n"), "{text}");
    tpress(&mut app, "text:_");
    assert!(std::fs::read_to_string(&path).unwrap().contains("worker_tools_off:\n"));
    // skills row, reviewer column: all-or-nothing, one key
    tpress(&mut app, "down");
    tpress(&mut app, "down");
    tpress(&mut app, "right");
    tpress(&mut app, "text:_");
    assert!(std::fs::read_to_string(&path).unwrap().contains("reviewer_skills: off"));
    // the lead's essential tool refuses to go off
    app.tools_mut().unwrap().row = 0;
    app.tools_mut().unwrap().col = 0;
    tpress(&mut app, "text:_");
    assert!(std::fs::read_to_string(&path).unwrap().contains("lead_tools_off:\n"));
    // esc goes back to settings, not out of them
    tpress(&mut app, "esc");
    assert!(app.tools().is_none() && app.settings().is_some());
}

#[test]
fn tools_u_asks_then_turns_off_unused_except_essentials() {
    let (mut app, path) = app_with_tools("unused");
    tpress(&mut app, "u");
    assert!(matches!(&app.input().expect("confirm").kind, InputKind::Confirm(_, Action::ToolsUnused)));
    tpress(&mut app, "n");
    assert!(app.input().is_none());
    assert!(std::fs::read_to_string(&path).unwrap().contains("worker_tools_off:\n"), "no confirm, no change");
    tpress(&mut app, "u");
    tpress(&mut app, "y");
    let text = std::fs::read_to_string(&path).unwrap();
    // Bash was called, WebSearch requested: both stay; WebFetch and skills had nothing
    assert!(text.contains("worker_tools_off: WebFetch\n"), "{text}");
    assert!(text.contains("reviewer_tools_off: WebFetch\n"), "{text}");
    assert!(text.contains("lead_tools_off: WebFetch\n"), "{text}");
    assert!(text.contains("lead_skills: off") && text.contains("worker_skills: off"), "{text}");
}

#[test]
fn tools_unused_never_picks_the_lead_essentials() {
    let (mut app, _) = app_with_tools("prot");
    let mut v = app.take_tools().unwrap();
    v.calls.clear();
    v.req.clear();
    let cells = unused_cells(&v);
    assert!(!cells.contains(&(0, 0)), "lead Bash is protected");
    assert!(cells.contains(&(1, 0)) && cells.contains(&(2, 0)), "worker and reviewer may lose Bash");
}

#[test]
fn settings_auto_rows_live_in_their_own_tab() {
    let (mut app, path) = app_with_tools("autotab");
    app.close_overlay(OverlayKind::Tools);
    let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
    // project tab: no auto_* rows, even with auto on
    t.draw(|f| app.draw_settings(f, f.area())).unwrap();
    let s = text_of(&t);
    assert!(s.contains("Project") && s.contains("Auto model") && s.contains("Tools") && !s.contains("auto_low"), "{s}");
    // off: the tab only says so; space turns it on
    tpress(&mut app, "tab");
    assert_eq!(app.settings_tab, 1);
    t.draw(|f| app.draw_settings(f, f.area())).unwrap();
    assert!(text_of(&t).contains("turn it on in Project"));
    tpress(&mut app, "text:_");
    assert!(std::fs::read_to_string(&path).unwrap().contains("lead_model_auto: on"));
    // matrix: 4 rows, cycle high / model
    t.draw(|f| app.draw_settings(f, f.area())).unwrap();
    let s = text_of(&t);
    for want in ["not rated", "low", "medium", "high", "lead model", "lead effort"] {
        assert!(s.contains(want), "missing {want:?}");
    }
    tpress(&mut app, "up"); // high
    tpress(&mut app, "text:_");
    let text = std::fs::read_to_string(&path).unwrap();
    // from opus, the next of default · opus · sonnet · haiku · fable
    assert!(text.contains("auto_high_model: sonnet"), "{text}");
    tpress(&mut app, "esc");
    assert_eq!((app.settings_tab, app.settings().is_some()), (0, true));
    // click on the Auto model tab
    t.draw(|f| app.draw_settings(f, f.area())).unwrap();
    let r = app.settings_rect.get();
    let (a, _) = tab_ranges(TABS)[1];
    app.settings_click(r.x + 1 + a + 1, r.y + 1);
    assert_eq!(app.settings_tab, 1);
}

#[test]
fn ctrl_a_archives_and_a_restore_outside_shows_up() {
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-archive-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TASKFLOW_HOME", &home);
    for name in ["a", "b"] {
        store::init_project(name, "/nowhere").unwrap();
    }
    let names = |app: &App| app.spaces.iter().map(|s| s.project.name.clone()).collect::<Vec<_>>();
    let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
    let mut app = App::new(Some("a")).unwrap();
    app.on_key(ctrl_a);
    let asked = app.input().map(|i| i.prompt.clone()).unwrap();
    assert!(asked.contains("tf project restore a"), "{asked}");
    tpress(&mut app, "esc");
    assert_eq!(names(&app), ["a", "b"]);
    app.on_key(ctrl_a);
    tpress(&mut app, "y");
    // listed under ARCHIVED, and an active project is selected
    assert_eq!(names(&app), ["a", "b"]);
    assert!(app.spaces[0].project.archived().is_some());
    assert_eq!(app.cur_project().as_deref(), Some("b"));
    let err = App::new(Some("a")).err().unwrap().to_string();
    assert!(err.contains("tf project restore a"), "{err}");
    ops::restore_project("a").unwrap();
    app.refresh();
    assert_eq!(names(&app), ["a", "b"]);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn an_unchanged_refresh_reads_no_card_and_flashes_an_approval_once() {
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-refresh-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TASKFLOW_HOME", &home);
    let p = store::init_project("a", "/nowhere").unwrap();
    let card = p.tasks_dir().join("T-1.md");
    let write = |title: &str| store::write_atomic(&card, &format!("---\nid: T-1\ntitle: {title}\nstatus: todo\n---\n")).unwrap();
    write("one");
    let mut app = App::new(Some("a")).unwrap();
    let title = |app: &App| app.tracker.as_ref().unwrap().get("T-1").unwrap().title();
    let reads = app.cards.reads();
    app.refresh();
    assert_eq!(app.cards.reads(), reads);
    write("two");
    app.refresh();
    assert_eq!((title(&app), app.cards.reads()), ("two".to_string(), reads + 1));

    let mut ev = dispatch_events::Event::new("pr_approved", "PR approved");
    ev.ts += 5;
    dispatch_events::emit(ev);
    app.msg = None;
    app.refresh();
    assert_eq!(app.msg.take().map(|m| m.0).as_deref(), Some("PR approved"));
    app.refresh();
    assert!(app.msg.is_none(), "no second flash");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn the_card_shows_the_recorded_versions_and_reads_them_only_when_changed() {
    use tf_core::models::{Models, Reviewer};
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-card-models-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TASKFLOW_HOME", &home);
    let p = store::init_project("a", "/nowhere").unwrap();
    let write = |name: &str, text: &str| store::write_atomic(&p.tasks_dir().join(name), text).unwrap();
    write("T-1.md", "---\nid: T-1\ntitle: one\nstatus: in_progress\nlead_using: opus/medium\nlead_using_auto: yes\n---\n");
    write("T-1/T-1.1.md", "---\nid: T-1.1\ntitle: s\nstatus: done\nparent: T-1\nmodel: sonnet\n---\n");
    write("T-1/T-1.2.md", "---\nid: T-1.2\ntitle: s2\nstatus: todo\nparent: T-1\nmodel: haiku\n---\n");
    let mut app = App::new(Some("a")).unwrap();
    app.view = View::Card;
    app.sel = Some("T-1".into());
    let card = |app: &mut App| {
        app.load_view();
        let t = app.tracker.as_ref().unwrap();
        let io = &app.io.card.as_ref().unwrap().1;
        let lines = card_lines(t, t.get("T-1").unwrap(), 100, io);
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect::<String>()).collect::<Vec<_>>().join("\n")
    };
    // nothing recorded: the aliases, no reviewer
    let out = card(&mut app);
    assert!(out.contains("lead opus / medium (auto)") && out.contains("worker(sonnet, "), "{out}");
    assert!(!out.contains("last reviewer"), "{out}");

    let ran = Models {
        lead: Some("claude-opus-5".into()),
        workers: [("T-1.1".to_string(), "claude-sonnet-5-6".to_string())].into(),
        reviewer: Some(Reviewer { on: Some("T-1.1".into()), model: "claude-haiku-4-5".into() }),
    };
    ran.save(&p.runs_dir().join("T-1")).unwrap();
    let out = card(&mut app);
    for want in ["lead Opus 5 / medium (auto)", "worker(Sonnet 5.6, ", "worker(haiku, ", "last reviewer Haiku 4.5 (T-1.1)"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let reads = app.models_cache.reads();
    card(&mut app);
    assert_eq!(app.models_cache.reads(), reads);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn saving_a_project_setting_keeps_a_newer_edit_of_project_md() {
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-save-project-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TASKFLOW_HOME", &home);
    let p = store::init_project("a", "/nowhere").unwrap();
    let mut app = App::new(Some("a")).unwrap();
    // another process edits PROJECT.md after the last refresh
    let pm = p.dir.join("PROJECT.md");
    let text = std::fs::read_to_string(&pm).unwrap().replace("## Conventions", "## Conventions\nadded outside");
    store::write_atomic(&pm, &text).unwrap();
    app.save_project("max_leads", Some("3"));
    let now = std::fs::read_to_string(&pm).unwrap();
    assert!(now.contains("added outside") && now.contains("max_leads: 3"), "{now}");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn form_saves_edits_and_creates_a_task() {
    let _home_lock = crate::test_env::home_lock();
    // saving reloads every project from $TASKFLOW_HOME: point it at a scratch home, never the real one
    let home = std::env::temp_dir().join(format!("tf-form-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("TASKFLOW_HOME", &home);
    let dir = home.join("projects/x");
    std::fs::create_dir_all(dir.join("tasks")).unwrap();
    std::fs::write(dir.join("tasks/T-1.md"), "---\nid: T-1\ntitle: \"old\"\nstatus: todo\n---\n\n## Description\nbody\n\n## History\n")
        .unwrap();
    let text = "---\nname: x\nlead_model: sonnet\nbrowser: off\n---\n";
    let card = Card::parse(dir.join("PROJECT.md"), text).unwrap();
    let project = Project { name: "x".into(), dir: dir.clone(), path: None, card };
    let mut app = app_with_sessions();
    app.tracker = Some(Tracker::load(project.clone()).unwrap());
    let mine = project.clone();
    app.spaces = vec![Space { project, waiting: 0, unseen: 0, running: 0 }];
    app.open_editor("T-1");
    let f = app.form().expect("form opens");
    assert_eq!((f.title.as_str(), f.model.as_str(), f.desc.buf.as_str()), ("old", "sonnet", "body"));
    tpress(&mut app, "down");
    tpress(&mut app, "down");
    tpress(&mut app, "down");
    tpress(&mut app, "right");
    tpress(&mut app, "right"); // browser → chrome
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(app.form().is_none());
    let t = Tracker::load(mine.clone()).unwrap();
    assert_eq!(t.get("T-1").unwrap().front.get("browser").as_deref(), Some("chrome"));
    assert_eq!(t.get("T-1").unwrap().title(), "old");
    // new task: the title field is open first
    app.spaces = vec![Space { project: mine.clone(), waiting: 0, unseen: 0, running: 0 }];
    app.cur = 0;
    app.open_new_task();
    assert!(app.form().unwrap().text.is_some());
    for c in "New one".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    tpress(&mut app, "enter");
    for _ in 0..3 {
        tpress(&mut app, "down");
    }
    tpress(&mut app, "right");
    tpress(&mut app, "right");
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    let t = Tracker::load(mine.clone()).unwrap();
    let c = t.get("T-2").expect("created");
    assert_eq!((c.title().as_str(), c.status().as_str(), c.front.get("browser").as_deref()), ("New one", "backlog", Some("chrome")));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn terminal_rows_buttons_and_lines() {
    let rows = terminal_rows(&["terminal 1".to_string()]);
    assert_eq!(rows.len(), 2);
    assert!(matches!(&rows[0], Row::Header(h) if h == TERMINALS_HEADER));
    assert!(matches!(&rows[1], Row::Terminal(n) if n == "terminal 1"));
    assert_eq!(terminal_rows(&[]).len(), 1, "the header with [+] stays");
    let header = &rows[0];
    assert_eq!(session_button(header, W, W - 1), Some(SessBtn::AddTerm));
    assert_eq!(session_button(header, W, 2), None);
    let t = &rows[1];
    assert_eq!(session_button(t, W, W - 1), Some(SessBtn::Close));
    assert_eq!(session_button(t, W, W - 3), Some(SessBtn::Rename));
    assert_eq!(session_button(t, W, W - 7), Some(SessBtn::Restart));
    assert_eq!(session_button(t, W, W - 10), None, "no copy button on a terminal");
    assert_eq!(session_button(t, W, 3), None);
    let text = |l: Line| l.spans.iter().map(|s| s.content.to_string()).collect::<String>();
    let head = text(terminals_header_line(W));
    assert!(head.starts_with("TERMINALS") && head.ends_with("[+]") && head.chars().count() == W);
    let live = text(terminal_line("terminal 1", W, true));
    assert!(live.contains('◉') && live.contains('↻') && live.contains('✎') && live.contains('✕'));
    assert_eq!(live.chars().count(), W);
    let ended = text(terminal_line("terminal 1", W, false));
    assert!(ended.contains("(ended)") && !ended.contains('◉'));
    assert_eq!(ended.chars().count(), W);
}

#[test]
fn author_line_is_first_and_meta_has_no_author() {
    let dir = std::env::temp_dir().join(format!("tf-author-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tasks")).unwrap();
    std::fs::write(
        dir.join("tasks/T-1.md"),
        "---\nid: T-1\ntitle: \"a\"\nstatus: todo\ncreated_by: \"p/s2 · claude 450f8b00-1111 · via T-9\"\n---\n\n## History\n",
    )
    .unwrap();
    std::fs::write(dir.join("tasks/T-2.md"), "---\nid: T-2\ntitle: \"b\"\nstatus: todo\n---\n\n## History\n").unwrap();
    let card = Card::parse(dir.join("PROJECT.md"), "---\nname: x\n---\n").unwrap();
    let t = Tracker::load(Project { name: "x".into(), dir: dir.clone(), path: None, card }).unwrap();
    let text = |l: &Line| l.spans.iter().map(|s| s.content.to_string()).collect::<String>();
    let lines = card_lines(&t, t.get("T-1").unwrap(), 80, &CardIo::load(&t, t.get("T-1").unwrap(), &[], &mut Default::default(), &[]));
    assert_eq!(text(&lines[0]), "by p/s2 (claude 450f8b00) via T-9");
    // the id belongs to a session of another project: that one is named
    let known = [crate::ops::KnownSession { project: "shop".into(), name: "ideas".into(), id: "450f8b00-1111".into() }];
    let real = card_lines(&t, t.get("T-1").unwrap(), 80, &CardIo::load(&t, t.get("T-1").unwrap(), &[], &mut Default::default(), &known));
    assert_eq!(text(&real[0]), "by shop/ideas (claude 450f8b00) via T-9");
    assert!(!text(&lines[1]).contains("by p/s2"), "meta line: {}", text(&lines[1]));
    let old = card_lines(&t, t.get("T-2").unwrap(), 80, &CardIo::load(&t, t.get("T-2").unwrap(), &[], &mut Default::default(), &[]));
    assert!(!text(&old[0]).starts_with("by "));
}

#[test]
fn header_and_subtasks_show_the_lead_account_with_two_accounts() {
    let dir = std::env::temp_dir().join(format!("tf-acct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tasks")).unwrap();
    std::fs::write(
        dir.join("tasks/T-1.md"),
        "---\nid: T-1\ntitle: \"a\"\nstatus: in_progress\nlead_using: sonnet/medium\nlead_account: tok\n---\n\n## History\n",
    )
    .unwrap();
    std::fs::write(dir.join("tasks/T-1.1.md"), "---\nid: T-1.1\ntitle: \"s\"\nstatus: doing\nparent: T-1\n---\n\n## History\n").unwrap();
    let card = Card::parse(dir.join("PROJECT.md"), "---\nname: x\n---\n").unwrap();
    let t = Tracker::load(Project { name: "x".into(), dir: dir.clone(), path: None, card }).unwrap();
    let acc = |n: &str, tok: &str| crate::accounts::Account { name: n.into(), config_dir: String::new(), chrome: false, token: tok.into() };
    let text =
        |ls: &[Line]| ls.iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect::<String>()).collect::<Vec<_>>().join("\n");
    let c = t.get("T-1").unwrap();
    let two = [acc("main", ""), acc("tok", "keychain:x")];
    let out = text(&card_lines(&t, c, 80, &CardIo::load(&t, c, &two, &mut Default::default(), &[])));
    assert!(out.contains("lead sonnet / medium · acct tok (token)"), "{out}");
    assert!(out.contains("worker(") && out.contains(" · tok (token)"), "{out}");
    for accs in [&two[..0], &two[..1]] {
        let out = text(&card_lines(&t, c, 80, &CardIo::load(&t, c, accs, &mut Default::default(), &[])));
        assert!(!out.contains("acct") && !out.contains("(token)"), "{out}");
    }
}

#[test]
fn phase_line_gets_the_subagent_account_only_with_two_accounts() {
    let card = Card::parse("T-1.md".into(), "---\nid: T-1\ntitle: a\nstatus: in_progress\nlead_account: tok\n---\n").unwrap();
    let acc = |n: &str, tok: &str| crate::accounts::Account { name: n.into(), config_dir: String::new(), chrome: false, token: tok.into() };
    let two = [acc("main", ""), acc("tok", "keychain:x")];
    let v = || {
        Some(crate::phase::View {
            icon: "▶",
            short: "running · waiting for subagent reviewer running 5s".into(),
            long: "running · waiting for subagent reviewer running 5s · run 9s".into(),
            level: crate::phase::Level::Normal,
        })
    };
    let got = super::data::phase_with_account(v(), &super::data::lead_account(&card, &two)).unwrap();
    assert_eq!(got.short, "running · reviewer · tok (token) · running 5s");
    assert_eq!(got.long, "running · reviewer · acct tok (token) · running 5s · run 9s");
    for accs in [&two[..0], &two[..1]] {
        let same = super::data::phase_with_account(v(), &super::data::lead_account(&card, accs)).unwrap();
        assert_eq!(same.short, v().unwrap().short);
    }
}

#[test]
fn banner_click_asks_and_only_y_restarts() {
    let mut app = app_with_sessions();
    // nothing old: a click on the banner row does nothing (App::new reads the real dispatcher state)
    app.outdated.clear();
    app.banner_area = Rect::default();
    app.ask_restart_tf();
    assert!(app.input().is_none());
    app.outdated = vec!["dispatcher"];
    app.banner_area = Rect::new(0, 0, 80, 1);
    for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n'), KeyCode::Char(' ')] {
        click(&mut app, 5, 0);
        let inp = app.input().expect("confirm dialog");
        assert!(matches!(inp.kind, InputKind::Confirm(_, Action::RestartTf)));
        assert!(inp.prompt.contains("dispatcher") && !inp.prompt.contains("sessions"), "{}", inp.prompt);
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(app.input().is_none());
        assert!(app.msg.is_none(), "{code:?} must not restart anything");
    }
}

#[test]
fn restart_questions_name_busy_and_background_sessions_apart() {
    let mut app = app_with_sessions();
    app.outdated = vec!["sessions"];
    app.ask_restart_tf_about(crate::restart::Active { busy: vec!["p/a".into()], background: vec!["p/b".into()] });
    let q = app.input().expect("confirm").prompt.clone();
    assert!(q.contains("Busy, the turn in progress is cut: p/a."), "{q}");
    assert!(q.contains("Background command stops (claude does not start it again): p/b."), "{q}");
    // a long question is shown whole, not cut off in the title
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let s: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
    assert!(s.contains("p/a") && s.contains("p/b") && s.contains("any other key: no"), "{s}");

    app.ask_restart_tf_about(crate::restart::Active { busy: vec![], background: vec!["p/b".into()] });
    let q = app.input().expect("confirm").prompt.clone();
    assert!(q.contains("p/b") && !q.contains("Busy"), "{q}");
}

#[test]
fn restart_of_one_session_asks_by_state() {
    let mut app = app_with_sessions();
    app.restart_or_ask("research", crate::session::Activity::Background);
    let inp = app.input().expect("confirm");
    assert!(matches!(inp.kind, InputKind::Confirm(_, Action::RestartBackground)));
    assert!(inp.prompt.contains("background command will stop") && !inp.prompt.contains("busy"), "{}", inp.prompt);
    app.restart_or_ask("research", crate::session::Activity::Busy);
    let inp = app.input().expect("confirm");
    assert!(matches!(inp.kind, InputKind::Confirm(_, Action::RestartSession)));
    assert!(inp.prompt.contains("Claude is busy"), "{}", inp.prompt);
}

#[test]
fn question_mark_opens_the_help_page_and_it_scrolls_and_closes() {
    let mut app = app_with_sessions();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    let text = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| -> String {
        t.backend().buffer().content().iter().map(|c| c.symbol()).collect()
    };
    t.draw(|f| app.draw(f)).unwrap();
    assert!(text(&t).contains("? "), "footer ends with ? keys");
    for k in key("?") {
        app.on_key(k);
    }
    assert_eq!(app.help(), Some(0));
    t.draw(|f| app.draw(f)).unwrap();
    let s = text(&t);
    assert!(s.contains("Board") && s.contains("esc / ? / q close"), "first page");
    for k in key("pgdn") {
        app.on_key(k);
    }
    assert!(app.help().unwrap() > 0, "scrolled");
    for k in key("?") {
        app.on_key(k);
    }
    assert_eq!(app.help(), None);
}

#[test]
fn update_banner_u_opens_the_info_page_and_esc_closes_it() {
    let mut app = app_with_sessions();
    let key = |app: &mut App, c| app.on_key(KeyEvent::new(c, KeyModifiers::NONE));
    // no newer release known: U does nothing
    app.update = None;
    key(&mut app, KeyCode::Char('U'));
    assert!(!app.has_overlay(OverlayKind::UpdateInfo));
    app.update = Some(crate::update::Release { version: "9.9.9".into(), url: "https://example.test/r".into(), title: "T".into() });
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    assert!(app.update_area.height == 1, "banner row drawn");
    let y = app.update_area.y;
    click(&mut app, 5, y);
    assert!(app.has_overlay(OverlayKind::UpdateInfo), "click on the banner opens the page");
    key(&mut app, KeyCode::Esc);
    assert!(!app.has_overlay(OverlayKind::UpdateInfo));
    key(&mut app, KeyCode::Char('U'));
    assert!(app.has_overlay(OverlayKind::UpdateInfo));
    key(&mut app, KeyCode::Char('q'));
    assert!(!app.has_overlay(OverlayKind::UpdateInfo));
}

#[test]
fn confirm_box_is_loud_yellow() {
    let mut app = App::new(None).unwrap();
    app.show_input(Input::new(InputKind::Confirm("T-1".into(), Action::Accept), "Accept T-1 → Done? (y / esc)".into()));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.draw_input(f, f.area())).unwrap();
    let buf = term.backend().buffer();
    let cell =
        (0..24).flat_map(|y| (0..80).map(move |x| (x, y))).find(|&(x, y)| buf[(x, y)].symbol() == "A" && y > 0).expect("prompt drawn");
    let st = buf[cell].style();
    assert_eq!(st.bg, Some(ratatui::style::Color::Yellow));
    assert!(st.add_modifier.contains(ratatui::style::Modifier::BOLD));
}

#[test]
fn spaces_window_keeps_current_visible() {
    // 11 projects, 8 visible rows
    assert_eq!(spaces_window(0, 0, 11, 8), 0);
    assert_eq!(spaces_window(10, 0, 11, 8), 3);
    assert_eq!(spaces_window(2, 3, 11, 8), 2);
    assert_eq!(spaces_window(5, 3, 11, 8), 3);
    assert_eq!(spaces_window(4, 9, 11, 8), 3, "offset is clamped");
    assert_eq!(spaces_window(1, 5, 5, 8), 0, "short list never scrolls");
}

#[test]
fn space_click_row_maps_through_the_offset() {
    assert_eq!(space_at(0, 3, 11), Some(3));
    assert_eq!(space_at(7, 3, 11), Some(10));
    assert_eq!(space_at(8, 3, 11), None);
    assert_eq!(space_at(2, 0, 2), None);
}

#[test]
fn dispatcher_padding_has_no_background_without_an_action() {
    let l = dispatcher_line(30, Dot::Running);
    assert!(l.spans.iter().all(|s| s.style.bg.is_none()));
    let l = dispatcher_line(30, Dot::Stopped);
    assert!(l.spans.iter().any(|s| s.style.bg == Some(Color::Green)));
}

#[test]
fn dispatcher_view_scrolls_up_and_releases_follow() {
    let mut app = app_with_sessions();
    app.view = View::Dispatcher;
    app.follow = true;
    app.pane_lines = 100;
    app.pane_height = 20;
    app.scroll = 80;
    app.scroll_by(-3);
    assert_eq!((app.scroll, app.follow), (77, false));
    app.scroll_by(10);
    assert_eq!((app.scroll, app.follow), (80, true), "back at the bottom: follow again");
}

thread_local! {
    static CLIP: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(vec![]) };
}

fn fake_clip(t: &str) {
    CLIP.with(|c| c.borrow_mut().push(t.to_string()));
}

/// Sets TASKFLOW_HOME for the whole process, so it runs alone: cargo test dispatcher_drag -- --ignored
#[test]
#[ignore]
fn dispatcher_drag_copies_joined_lines_and_pins_scroll() {
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-dispsel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("TASKFLOW_HOME", &home);
    let ev = |text: &str| dispatch_events::Event {
        ts: 1_700_000_000,
        kind: "system".into(),
        project: None,
        task: None,
        pr: None,
        text: text.into(),
    };
    let long = "x".repeat(150);
    for i in 0..40 {
        dispatch_events::emit(ev(&format!("event {i}")));
    }
    dispatch_events::emit(ev(&long));
    let mut app = app_with_sessions();
    app.clip = fake_clip;
    app.view = View::Dispatcher;
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let a = app.card_area;
    assert!(a.width > 10 && app.follow);
    let m = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
    // a plain click copies nothing
    app.on_mouse(m(MouseEventKind::Down(MouseButton::Left), a.x + 2, a.y + 2));
    app.on_mouse(m(MouseEventKind::Up(MouseButton::Left), a.x + 2, a.y + 2));
    term.draw(|f| app.draw(f)).unwrap();
    assert!(CLIP.with(|c| c.borrow().is_empty()));
    // drag over the last rows (the long event wraps)
    let scroll = app.scroll;
    app.on_mouse(m(MouseEventKind::Down(MouseButton::Left), a.x, a.y));
    app.on_mouse(m(MouseEventKind::Drag(MouseButton::Left), 500, a.bottom() - 1));
    // new events arrive mid-drag: the scroll stays
    dispatch_events::emit(ev("late event"));
    term.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.scroll, scroll);
    app.on_mouse(m(MouseEventKind::Up(MouseButton::Left), 500, a.bottom() - 1));
    term.draw(|f| app.draw(f)).unwrap();
    let copied = CLIP.with(|c| c.borrow().clone());
    assert_eq!(copied.len(), 1);
    assert!(copied[0].contains(&long), "wrapped pieces rejoin into one line: {}", copied[0]);
    assert_eq!(app.scroll, scroll);
    assert!(app.msg.as_ref().is_some_and(|m| m.0.starts_with("copied ")));
}

// ---- several Claude accounts ----

fn acct(name: &str, dir: &str, chrome: bool) -> crate::accounts::Account {
    crate::accounts::Account { name: name.into(), config_dir: dir.into(), chrome, ..Default::default() }
}

fn two_accounts() -> Vec<crate::accounts::Account> {
    vec![acct("main", "~/.claude", true), acct("second", "~/.claude-2", false), acct("third", "~/.claude-3", false)]
}

#[test]
fn account_question_preselects_the_strategy_pick_and_shows_limits() {
    use crate::accounts::Strategy;
    let accs = two_accounts();
    let target = || AcctTarget::NewSession("w".into(), None);
    let none = HashMap::new();
    assert_eq!(account_pick(target(), &accs, Strategy::First, &none, 0).sel, 0);
    assert_eq!(account_pick(target(), &accs, Strategy::Others, &none, 0).sel, 1);
    // first limited: first strategy moves on, and the label carries the reset time
    let lim = HashMap::from([(0usize, 1_800_000_000u64)]);
    let p = account_pick(target(), &accs, Strategy::First, &lim, 0);
    assert_eq!(p.sel, 1);
    assert!(p.labels[0].starts_with("main (limited until ") && p.labels[1] == "second", "{:?}", p.labels);
    // moving main: the first free account after the first
    let lim = HashMap::from([(0usize, 1u64), (1usize, 2u64)]);
    assert_eq!(account_pick(AcctTarget::MoveMain, &accs, Strategy::First, &lim, 0).sel, 2);
}

#[test]
fn extra_session_asks_the_account_only_with_several() {
    let mut app = app_with_sessions();
    app.accounts = (vec![acct("only", "", false)], Default::default());
    assert!(!app.ask_account(AcctTarget::NewSession("w".into(), None)), "one account: no question");
    assert!(app.input().is_none());
    app.accounts = (two_accounts(), Default::default());
    assert!(app.ask_account(AcctTarget::NewSession("w".into(), None)));
    tpress(&mut app, "down");
    let Some(InputKind::Account(p)) = app.input().map(|i| &i.kind) else { panic!("account question") };
    assert_eq!((p.sel, p.names.len()), (1, 3));
    tpress(&mut app, "esc");
    assert!(app.input().is_none());
}

#[test]
fn main_move_needs_several_accounts_and_a_limited_first() {
    let mut app = app_with_sessions();
    app.accounts = (vec![acct("only", "", false)], Default::default());
    app.ask_move_main();
    assert!(app.input().is_none() && app.msg.is_some());
    app.accounts = (two_accounts(), Default::default());
    app.ask_move_main(); // the first is not limited (no limit records in a clean home)
    assert!(app.input().is_none() || matches!(app.input().unwrap().kind, InputKind::Account(_)));
}

#[test]
fn sessions_list_shows_the_account() {
    let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let l = text(&session_line_on("research", W, false, false, Some("second")));
    assert!(l.contains("research · second"), "{l}");
    assert_eq!(text(&session_line_on("research", W, false, false, None)), text(&session_line("research", W, false, false)));
}

#[test]
fn settings_accounts_tab_edits_config_and_keeps_other_keys() {
    let _home_lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-acct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("TASKFLOW_HOME", &home);
    std::fs::write(home.join("config.yml"), "stats_repo: me/x\n").unwrap();
    let mut app = app_with_sessions();
    app.accounts = Default::default();
    app.open_general();
    tpress(&mut app, "v");
    assert_eq!(app.gen_tab, crate::tui::general::ACCT_TAB);
    // add an account: name, then dir
    tpress(&mut app, "down");
    tpress(&mut app, "text:n");
    for e in key("text:work").into_iter().chain(key("enter")) {
        app.on_key(e);
    }
    assert!(matches!(app.input().map(|i| &i.kind), Some(InputKind::AcctText(0, AcctField::Dir))), "{:?}", app.msg);
    for e in key("text:~/.claude-work").into_iter().chain(key("enter")) {
        app.on_key(e);
    }
    let text = std::fs::read_to_string(home.join("config.yml")).unwrap();
    assert!(text.contains("stats_repo: me/x") && text.contains("name: work") && text.contains("config_dir: ~/.claude-work"), "{text}");
    // chrome flag and strategy
    tpress(&mut app, "text:c");
    tpress(&mut app, "up");
    tpress(&mut app, "right");
    let (accs, strat) = crate::accounts::load();
    assert!(accs[0].chrome);
    assert_eq!(strat, crate::accounts::Strategy::Others);
    assert!(std::fs::read_to_string(home.join("config.yml")).unwrap().contains("stats_repo: me/x"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn dispatcher_filter_modal_keys() {
    let mut app = app_with_sessions();
    app.view = View::Dispatcher;
    app.disp_filter = dispatch_events::LogFilter::Errors;
    app.open_disp_pick();
    let (choices, at) = app.disp_pick().cloned().expect("open");
    assert_eq!(choices[at], dispatch_events::LogFilter::Errors, "opens on the current filter");
    let press = |app: &mut App, s: &str| {
        for e in key(s) {
            app.on_key(e);
        }
    };
    // esc closes without a change
    press(&mut app, "down");
    press(&mut app, "esc");
    assert!(app.disp_pick().is_none());
    assert_eq!(app.disp_filter, dispatch_events::LogFilter::Errors);
    // up/down move, enter picks; the other keys do not leak to the board
    app.open_disp_pick();
    press(&mut app, "down");
    press(&mut app, "enter");
    assert!(app.disp_pick().is_none());
    assert_eq!(app.disp_filter, choices[at + 1]);
    assert_eq!(app.view, View::Dispatcher);
    // at the ends the cursor stays
    app.open_disp_pick();
    press(&mut app, "home");
    press(&mut app, "up");
    assert_eq!(app.disp_pick().unwrap().1, 0);
    press(&mut app, "esc");
}

#[test]
fn dispatcher_filter_modal_draws_with_the_current_one_marked() {
    let mut app = app_with_sessions();
    app.disp_filter = dispatch_events::LogFilter::Github;
    app.open_disp_pick();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    t.draw(|f| app.draw_disp_pick(f, f.area())).unwrap();
    let s: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
    assert!(s.contains("✓ github") && s.contains("errors") && s.contains("leads"), "{s}");
}

#[test]
fn dispatcher_search_keys() {
    let mut app = app_with_sessions();
    app.view = View::Dispatcher;
    let press = |app: &mut App, s: &str| {
        for e in key(s) {
            app.on_key(e);
        }
    };
    press(&mut app, "text:/");
    assert!(app.has_overlay(OverlayKind::DispSearch) && app.disp_search.is_empty());
    // typed keys edit the query and do not reach the board (q would quit)
    for c in ["q", "A", "b"] {
        press(&mut app, &format!("text:{c}"));
    }
    assert_eq!(app.disp_search, "qAb");
    assert!(!app.quit);
    press(&mut app, "bs");
    assert_eq!(app.disp_search, "qA");
    // enter closes the input, the search stays; / reopens with the last query
    press(&mut app, "enter");
    assert!(!app.has_overlay(OverlayKind::DispSearch) && app.disp_search == "qA");
    press(&mut app, "text:/");
    assert!(app.has_overlay(OverlayKind::DispSearch) && app.disp_search == "qA");
    // esc in the input clears and closes
    press(&mut app, "esc");
    assert!(!app.has_overlay(OverlayKind::DispSearch) && app.disp_search.is_empty());
    // esc with a search applied and no input clears it
    app.disp_search = "x".into();
    press(&mut app, "esc");
    assert!(app.disp_search.is_empty());
}

#[test]
fn dispatcher_search_draws_title_input_and_no_matches() {
    let mut app = app_with_sessions();
    app.view = View::Dispatcher;
    app.disp_search = "zzq-none".into();
    app.push_overlay(Overlay::DispSearch);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let s: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
    assert!(s.contains("search: zzq-none") && s.contains("no matches") && s.contains("/zzq-none▏"), "{s}");
}

#[test]
fn pane_sizes_clamp_parse_and_save() {
    let auto = PaneSizes::default();
    assert_eq!(auto.left_width(100), 38);
    assert_eq!(auto.left_width(50), 25);
    let z = PaneSizes { left_w: Some(5), sp_h: Some(1) };
    assert_eq!(z.left_width(100), 20);
    assert_eq!(PaneSizes { left_w: Some(90), sp_h: None }.left_width(100), 80);
    assert_eq!(z.spaces_height(30, 3), 3);
    assert_eq!(PaneSizes { left_w: None, sp_h: Some(99) }.spaces_height(30, 3), 27);
    assert_eq!(auto.spaces_height(30, 3), 5);
    // a terminal too small for the minimums falls back to the automatic width
    assert_eq!(PaneSizes { left_w: Some(30), sp_h: None }.left_width(30), 15);
    let s = PaneSizes { left_w: Some(41), sp_h: Some(7) };
    assert_eq!(PaneSizes::parse(&s.render()), s);
    assert_eq!(PaneSizes::parse("junk\nleft=x\n"), auto);
    let p = std::env::temp_dir().join(format!("tf-layout-test-{}", std::process::id()));
    s.save(&p);
    assert_eq!(PaneSizes::load(&p), s);
    auto.save(&p);
    assert_eq!(PaneSizes::load(&p), auto);
}

#[test]
fn border_drag_and_double_click() {
    let mut app = App::new(None).unwrap();
    app.layout_path = None;
    app.sizes = PaneSizes::default();
    app.view = View::Session;
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let ev = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
    let (l, sp) = (app.spaces_area, app.spaces_area);
    let vx = l.right() - 1;
    assert_eq!(app.border_at(vx, 5), Some(Border::Vertical));
    assert_eq!(app.border_at(vx + 1, 5), Some(Border::Vertical));
    assert_eq!(app.border_at(sp.x + 3, sp.bottom() - 1), Some(Border::Horizontal));
    assert_eq!(app.border_at(sp.x + 3, 1), None);
    // drag the vertical border
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), vx, 5));
    assert!(app.sess_sel.is_none() && app.drag_border == Some(Border::Vertical));
    app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 49, 5));
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.spaces_area.width, 50);
    app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 49, 5));
    assert!(app.drag_border.is_none());
    assert_eq!(app.sizes.left_w, Some(50));
    // drag far right: clamped, the right pane keeps 20
    let vx = app.spaces_area.right() - 1;
    app.last_border_click = None;
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), vx, 5));
    app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 119, 5));
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.right.width, 20);
    app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 119, 5));
    // the horizontal border
    app.last_border_click = None;
    let y = app.spaces_area.bottom() - 1;
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 3, y));
    app.on_mouse(ev(MouseEventKind::Drag(MouseButton::Left), 3, 10));
    t.draw(|f| app.draw(f)).unwrap();
    assert_eq!(app.spaces_area.height, 11 - app.spaces_area.y);
    app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 3, 10));
    // double click: back to automatic
    let y = app.spaces_area.bottom() - 1;
    app.last_border_click = None;
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 3, y));
    app.on_mouse(ev(MouseEventKind::Up(MouseButton::Left), 3, y));
    app.on_mouse(ev(MouseEventKind::Down(MouseButton::Left), 3, y));
    assert_eq!(app.sizes.sp_h, None);
    assert!(app.sizes.left_w.is_some());
}

/// One of each overlay kind, built the way the app opens them (not touching the disk).
fn sample_overlays() -> Vec<(&'static str, Overlay)> {
    vec![
        ("help", Overlay::Help(0)),
        ("update", Overlay::UpdateInfo),
        ("input", Overlay::Input(Input::new(InputKind::Answer("T-1".into()), "T-1: answer".into()))),
        ("picker", Overlay::Picker(Picker::new(std::env::temp_dir(), vec![]))),
        ("disp_pick", Overlay::DispPick((vec![dispatch_events::LogFilter::default()], 0))),
        ("form", Overlay::Form(Box::new(test_form("todo")))),
        ("settings", Overlay::Settings(0)),
    ]
}

#[test]
fn with_an_overlay_open_keys_reach_neither_the_session_nor_the_board() {
    for (name, ov) in sample_overlays() {
        // over the session: the history offset is reset by any key that reaches claude
        let mut app = app_with_sessions();
        app.view = View::Session;
        app.screen.process("line\r\n".repeat(60).as_bytes());
        app.screen.set_scrollback(5);
        app.push_overlay(ov);
        for c in ['D', 'b', 'x'] {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.screen.screen().scrollback(), 5, "{name}: a key reached the session");
        assert!(!app.quit, "{name}");
    }
    for (name, ov) in sample_overlays() {
        // over the board: keys of the board (D dispatcher, b backlog, d closed) do nothing
        let mut app = app_with_sessions();
        let before = (app.view, app.show_backlog, app.show_closed, app.sel.clone());
        app.push_overlay(ov);
        for c in ['D', 'b', 'd', 'j'] {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!((app.view, app.show_backlog, app.show_closed, app.sel.clone()), before, "{name}: a key reached the board");
    }
}

#[test]
fn with_an_overlay_open_the_mouse_does_not_reach_the_board() {
    for (name, ov) in sample_overlays() {
        let mut app = app_with_sessions();
        let before = (app.view, app.sel.clone(), app.sel_sess.clone());
        app.push_overlay(ov);
        // a click on the first task row of the list
        click(&mut app, 3, 3);
        click(&mut app, 3, 4);
        assert_eq!((app.view, app.sel.clone(), app.sel_sess.clone()), before, "{name}: a click reached the board");
    }
}

#[test]
fn esc_closes_only_the_top_overlay() {
    let mut app = app_with_sessions();
    let esc = |app: &mut App| app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    // settings, then an account text asked over it
    app.set_settings(0);
    app.show_input(Input::new(InputKind::Answer("T-1".into()), "q".into()));
    assert_eq!(app.top_kind(), Some(OverlayKind::Input));
    esc(&mut app);
    assert_eq!(app.top_kind(), Some(OverlayKind::Settings), "esc closed the input only");
    assert_eq!(app.overlays.len(), 1);
    esc(&mut app);
    assert!(app.overlays.is_empty());
    // help over a form: esc closes the help, the form stays
    app.show_form(test_form("todo"));
    app.push_overlay(Overlay::Help(0));
    esc(&mut app);
    assert_eq!(app.top_kind(), Some(OverlayKind::Form));
    assert_eq!(app.overlays.len(), 1);
}

#[test]
fn pushing_a_kind_twice_keeps_one_and_puts_it_on_top() {
    let mut app = app_with_sessions();
    app.set_settings(0);
    app.show_input(Input::new(InputKind::Answer("T-1".into()), "one".into()));
    app.push_overlay(Overlay::Help(3));
    app.show_input(Input::new(InputKind::Answer("T-1".into()), "two".into()));
    assert_eq!(app.overlays.len(), 3);
    assert_eq!(app.top_kind(), Some(OverlayKind::Input));
    assert_eq!(app.input().unwrap().prompt, "two");
}

#[test]
fn drawing_uses_the_loaded_model_only() {
    // no load_view() / refresh(): whatever is on this machine's disk must not matter
    let mut app = app_with_sessions();
    app.io.disp.events = vec![dispatch_events::Event { kind: "error".into(), text: "boom from the model".into(), ..Default::default() }];
    app.disp_filter = dispatch_events::LogFilter::All;
    let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
    for view in [View::Dispatcher, View::Log, View::Card, View::Empty] {
        app.view = view;
        t.draw(|f| app.draw(f)).unwrap();
        if view == View::Dispatcher {
            assert!(text_of(&t).contains("boom from the model"), "{}", text_of(&t));
        }
    }
    // overlays that used to read files while drawing
    app.push_overlay(Overlay::UpdateInfo);
    t.draw(|f| app.draw(f)).unwrap();
    assert!(text_of(&t).contains("no newer release is known"));
}

// ---- project and general settings screens ----

/// A scratch TASKFLOW_HOME with this config.yml; the home lock is held while the test runs.
fn settings_home(tag: &str, config: &str) -> (std::sync::MutexGuard<'static, ()>, std::path::PathBuf) {
    let lock = crate::test_env::home_lock();
    let home = std::env::temp_dir().join(format!("tf-settings-ui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("TASKFLOW_HOME", &home);
    std::fs::write(home.join("config.yml"), config).unwrap();
    (lock, home)
}

fn screen(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    text_of(&t)
}

#[test]
fn folder_row_picks_confirms_and_shows_refusals() {
    let (_lock, home) = settings_home("folder", "");
    for d in ["old", "new"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let home = home.canonicalize().unwrap();
    let (old, new) = (home.join("old"), home.join("new"));
    store::init_project("x", &old.to_string_lossy()).unwrap();
    let pm = home.join("projects/x/PROJECT.md");
    let text = || std::fs::read_to_string(&pm).unwrap();
    let before = text();
    let mut app = App::new(Some("x")).unwrap();
    let pick = |app: &mut App| {
        app.overlays.clear();
        tpress(app, "e");
        app.set_settings(PROJECT_ROWS.len() - 1);
        tpress(app, "enter");
        let p = app.picker_mut().expect("the folder picker");
        assert_eq!((p.change.as_deref(), p.dir.as_path()), (Some("x"), old.as_path()));
        p.go(new.clone(), None);
        tpress(app, "enter");
    };
    pick(&mut app);
    let s = screen(&mut app, 200, 40);
    for want in ["Change the project folder?", "→", "claude has no memory of", "trust"] {
        assert!(s.contains(want), "{want}: {s}");
    }
    tpress(&mut app, "esc");
    assert_eq!(text(), before);
    assert!(app.settings().is_some());

    std::fs::write(home.join("projects/x/tasks/T-1.md"), "---\nid: T-1\ntitle: t\nstatus: in_progress\n---\n").unwrap();
    pick(&mut app);
    assert!(app.msg.as_ref().is_some_and(|m| m.1 && m.0.contains("work in progress")), "{:?}", app.msg);
    assert_eq!(app.top_kind(), Some(OverlayKind::Settings));

    std::fs::remove_file(home.join("projects/x/tasks/T-1.md")).unwrap();
    pick(&mut app);
    tpress(&mut app, "y");
    assert!(text().contains(&format!("path: {}", new.display())), "{}", text());
    assert_eq!(app.spaces[app.cur].project.path.as_deref(), Some(new.as_path()));
}

const SECRET_CONFIG: &str =
    "# mine\nfoo: 1\npr_watch: off # why\nstats_repo: https://u:pa55@h/r.git\naccounts:\n  - name: tok\n    token: sk-raw-SECRET\n";

#[test]
fn project_screen_shows_sources_and_x_resets() {
    let (_lock, _home) = settings_home("project", SECRET_CONFIG);
    let (mut app, path) = app_with_tools("src");
    app.close_overlay(OverlayKind::Tools);
    app.load_view();
    let s = screen(&mut app, 130, 45);
    assert!(s.contains("p: project settings (this project only)") && !s.contains("Accounts"), "{s}");
    assert!(s.contains("[general]") && s.contains("[default]") && s.contains("models_unavailable"), "{s}");
    let at = PROJECT_ROWS.iter().position(|k| *k == "pr_watch").unwrap();
    app.set_settings(at);
    tpress(&mut app, "right");
    assert!(std::fs::read_to_string(&path).unwrap().contains("pr_watch: on"));
    assert!(screen(&mut app, 130, 45).contains("[project]"));
    tpress(&mut app, "x");
    assert!(!std::fs::read_to_string(&path).unwrap().contains("pr_watch"));
    // a typed key: invalid input is refused, a good one is written
    app.set_settings(PROJECT_ROWS.iter().position(|k| *k == "escalate_max_rounds").unwrap());
    tpress(&mut app, "enter");
    tpress(&mut app, "lots");
    tpress(&mut app, "enter");
    assert!(app.msg.as_ref().is_some_and(|m| m.1), "{:?}", app.msg);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("escalate_max_rounds"));
    tpress(&mut app, "enter");
    tpress(&mut app, "ctrlu");
    tpress(&mut app, "7");
    tpress(&mut app, "enter");
    assert!(std::fs::read_to_string(&path).unwrap().contains("escalate_max_rounds: 7"));
    // a small terminal still shows the selected last row
    app.set_settings(PROJECT_ROWS.len() - 1);
    assert!(screen(&mut app, 100, 14).contains("archive_after"));
    // tools: x removes the role's line
    tpress(&mut app, "t");
    assert!(screen(&mut app, 130, 45).contains("tools from"));
    tpress(&mut app, "x");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("lead_tools_off") && text.contains("worker_tools_off"), "{text}");
}

#[test]
fn general_screen_keeps_comments_and_hides_secrets() {
    let (_lock, home) = settings_home("general", SECRET_CONFIG);
    let config = || std::fs::read_to_string(home.join("config.yml")).unwrap();
    let mut app = app_with_sessions();
    // the Tools tab reads every project's run stats: keep them in the scratch home
    app.spaces[0].project.dir = home.clone();
    tpress(&mut app, "S");
    let s = screen(&mut app, 130, 45);
    assert!(s.contains("General settings: all projects") && s.contains("hub_url") && !s.contains("pa55"), "{s}");
    tpress(&mut app, "right"); // pr_watch off -> on
    assert!(config().contains("pr_watch: on # why") && config().starts_with("# mine\nfoo: 1\n"), "{}", config());
    tpress(&mut app, "x");
    assert!(!config().contains("pr_watch") && config().contains("foo: 1"));
    // a secret value is not prefilled, and an empty box keeps it
    let at = crate::tui::general::rows().iter().position(|s| s.key == "stats_repo").unwrap();
    app.set_general(at);
    tpress(&mut app, "enter");
    assert_eq!(app.input().map(|i| i.buf.clone()), Some(String::new()));
    tpress(&mut app, "enter");
    assert!(config().contains("pa55"));
    tpress(&mut app, "v");
    let s = screen(&mut app, 130, 45);
    assert!(s.contains("token: set") && !s.contains("sk-raw"), "{s}");
    // tab click on the general screen
    tpress(&mut app, "g");
    screen(&mut app, 130, 45);
    let r = app.settings_rect.get();
    let (a, _) = tab_ranges(crate::tui::general::TABS)[1];
    click(&mut app, r.x + 1 + a + 1, r.y + 1);
    assert!(app.tools().is_some_and(|t| t.general));
    tpress(&mut app, "text:_"); // lead / first tool off, or refused
    tpress(&mut app, "right");
    tpress(&mut app, "text:_");
    assert!(config().contains("worker_tools_off: ") && config().contains("token: sk-raw-SECRET"), "{}", config());
    tpress(&mut app, "x");
    assert!(!config().contains("worker_tools_off"));
}

#[test]
fn settings_keys_are_in_the_help() {
    let help: Vec<String> = keymap::help_lines().into_iter().map(|l| l.1).collect();
    for want in ["Project settings (e): this project only", "General settings (S): all projects"] {
        assert!(help.iter().any(|l| l == want), "missing {want}");
    }
}

#[test]
fn settings_screens_fit_80_by_24() {
    let config = "escalate: sonnet:low, sonnet:high, opus:medium, opus:high, fable:max\nmodels_unavailable: [claude-a-very-long-model-id-one, claude-a-very-long-model-id-two]\nlead_tools_off: [WebFetch, WebSearch, NotebookEdit, SomeOtherLongToolName]\naccounts:\n  - name: a-very-long-account-name-indeed\n    config_dir: /a/very/long/config/dir/that/goes/on/and/on\n    chrome: true\n";
    let (_lock, home) = settings_home("narrow", config);
    let mut app = app_with_sessions();
    app.spaces[0].project.dir = home.clone();
    for (open, title) in [("S", "General settings: all projects"), ("e", "p: project settings")] {
        app.overlays.clear();
        tpress(&mut app, open);
        for key in ["escalate", "models_unavailable", "lead_tools_off"] {
            let rows = crate::tui::general::rows();
            let at = if open == "S" { rows.iter().position(|s| s.key == key) } else { PROJECT_ROWS.iter().position(|k| *k == key) };
            let Some(at) = at else { continue };
            if open == "S" {
                app.set_general(at);
            } else {
                app.set_settings(at);
            }
            let s = screen(&mut app, 80, 24);
            let from = s.find(&format!(" {key} ")).unwrap_or_else(|| panic!("no {key} row: {s}"));
            let row: String = s[from..].chars().take(75).collect();
            assert!(row.contains('…') && row.contains("[general]"), "{row}");
            assert!(s.contains(title) && s.contains("esc close"), "{s}");
        }
    }
    app.overlays.clear();
    tpress(&mut app, "S");
    tpress(&mut app, "v");
    let s = screen(&mut app, 80, 24);
    assert!(s.contains("chrome: yes") && s.contains("a-very-long-ac… "), "{s}");
}

#[test]
fn saves_leave_config_private() {
    use std::os::unix::fs::PermissionsExt;
    let (_lock, home) = settings_home("mode", "foo: 1\n");
    let cfg = home.join("config.yml");
    let mode = || std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
    let widen = || std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (mut app, _path) = app_with_tools("mode");
    type Save = fn(&mut App);
    let saves: [Save; 2] = [|a| a.save_general("pr_watch", Some("off")), |a| a.save_accounts(vec![], crate::accounts::Strategy::Even)];
    for save in saves {
        widen();
        save(&mut app);
        assert_eq!(mode(), 0o600);
        std::fs::remove_file(&cfg).unwrap();
        save(&mut app);
        assert_eq!(mode(), 0o600);
    }
}

/// Counts what reaches the terminal.
struct Counting(TestBackend, std::rc::Rc<std::cell::Cell<usize>>);

impl ratatui::backend::Backend for Counting {
    fn draw<'a, I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>>(&mut self, c: I) -> std::io::Result<()> {
        self.1.set(self.1.get() + 1);
        self.0.draw(c)
    }
    fn hide_cursor(&mut self) -> std::io::Result<()> {
        self.1.set(self.1.get() + 1);
        self.0.hide_cursor()
    }
    fn show_cursor(&mut self) -> std::io::Result<()> {
        self.1.set(self.1.get() + 1);
        self.0.show_cursor()
    }
    fn get_cursor_position(&mut self) -> std::io::Result<ratatui::layout::Position> {
        self.0.get_cursor_position()
    }
    fn set_cursor_position<P: Into<ratatui::layout::Position>>(&mut self, p: P) -> std::io::Result<()> {
        self.1.set(self.1.get() + 1);
        self.0.set_cursor_position(p)
    }
    fn clear(&mut self) -> std::io::Result<()> {
        self.0.clear()
    }
    fn size(&self) -> std::io::Result<ratatui::layout::Size> {
        self.0.size()
    }
    fn window_size(&mut self) -> std::io::Result<ratatui::backend::WindowSize> {
        self.0.window_size()
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[test]
fn an_unchanged_frame_writes_nothing() {
    use ratatui::widgets::Paragraph;
    let n = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut t = Terminal::new(Quiet::new(Counting(TestBackend::new(20, 3), n.clone()))).unwrap();
    let mut frame = |text: &'static str, cursor: Option<u16>| {
        let before = n.get();
        t.draw(|f| {
            f.render_widget(Paragraph::new(text), f.area());
            if let Some(x) = cursor {
                f.set_cursor_position((x, 0));
            }
        })
        .unwrap();
        n.get() - before
    };
    assert!(frame("a", None) > 0);
    assert_eq!(frame("a", None), 0);
    assert_eq!(frame("b", None), 1, "the cells only");
    assert_eq!(frame("b", Some(1)), 2, "show and place the cursor");
    assert_eq!(frame("b", Some(1)), 0);
    assert_eq!(frame("b", Some(2)), 1);
    assert_eq!(frame("c", Some(2)), 2, "writing moved the cursor: placed again");
    assert_eq!(frame("c", None), 1, "hidden once");
    t.clear().unwrap();
    let before = n.get();
    t.draw(|f| f.render_widget(Paragraph::new("c"), f.area())).unwrap();
    assert!(n.get() > before, "after a clear everything is sent again");
}

#[test]
fn a_frame_is_due_only_after_a_change_and_output_is_limited() {
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut p = Pace::default();
    assert_eq!(p.due_in(t), None);
    p.changed();
    assert_eq!(p.due_in(t), Some(ms(0)));
    p.drawn(t);
    assert_eq!(p.due_in(t + ms(500)), None, "idle");
    p.output();
    assert_eq!(p.due_in(t + ms(10)), Some(OUTPUT_GAP - ms(10)));
    assert_eq!(p.due_in(t + OUTPUT_GAP), Some(ms(0)), "the last state is drawn");
    p.drawn(t + OUTPUT_GAP);
    // a key is drawn at once, and so is its echo right behind it
    let k = t + ms(40);
    p.typed(k);
    assert_eq!(p.due_in(k), Some(ms(0)));
    p.drawn(k);
    p.output();
    assert!(p.due_in(k + ms(6)).unwrap().is_zero());
    // later output waits for the frame limit again
    p.drawn(k + ms(200));
    p.output();
    assert_eq!(p.due_in(k + ms(201)), Some(OUTPUT_GAP - ms(1)));
}

#[test]
fn flash_end_session_output_and_refresh_ask_for_a_frame() {
    let mut app = app_with_sessions();
    app.tick(&mut Pace::default());
    let mut pace = Pace::default();
    app.tick(&mut pace);
    assert_eq!(pace.due_in(Instant::now()), None, "nothing happened");
    app.flash("hi", false);
    assert!(!app.expire_flash(Instant::now()));
    app.msg.as_mut().unwrap().2 = Instant::now() - FLASH;
    app.tick(&mut pace);
    assert!(app.msg.is_none() && pace.due_in(Instant::now()).is_some());
    pace.drawn(Instant::now());
    app.last_refresh = Instant::now() - REFRESH;
    app.tick(&mut pace);
    assert!(pace.due_in(Instant::now()).is_some());
}

#[test]
fn typing_in_a_busy_session_adds_only_the_echo_frames() {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let mut p = Pace::default();
    let (mut frames, keys) = (0, 12);
    // one second of output every millisecond, with 12 keys in it
    for ms in 0..1000u64 {
        let at = start + Duration::from_millis(ms);
        if ms % (1000 / keys) == 40 {
            p.typed(at);
        }
        p.output();
        if p.due_in(at).is_some_and(|d| d.is_zero()) {
            p.drawn(at);
            frames += 1;
        }
    }
    assert!(frames <= 31 + 2 * (keys + 1), "{frames}");
}
