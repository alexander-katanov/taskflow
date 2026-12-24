//! The spaces panel: groups, favorites and archived projects.

use super::*;
use ratatui::backend::TestBackend;
use std::path::PathBuf;

/// A scratch TASKFLOW_HOME with these projects (name, extra PROJECT.md lines); TF_NO_SOUND set.
struct Home {
    dir: PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Home {
    fn new(tag: &str, projects: &[(&str, &str)]) -> Home {
        let lock = crate::test_env::home_lock();
        let dir = std::env::temp_dir().join(format!("tf-spaces-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        std::env::set_var("TASKFLOW_HOME", &dir);
        std::env::set_var("TF_NO_SOUND", "1");
        for (name, extra) in projects {
            let p = store::init_project(name, "/nowhere").unwrap();
            add_front(&p, extra);
        }
        Home { dir, _lock: lock }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn add_front(p: &Project, extra: &str) {
    let pm = p.dir.join("PROJECT.md");
    let text = fs::read_to_string(&pm).unwrap().replacen("---\n", &format!("---\n{extra}"), 1);
    store::write_atomic(&pm, &text).unwrap();
}

fn waiting_card(home: &Home, project: &str) {
    let path = home.dir.join("projects").join(project).join("tasks/T-1.md");
    store::write_atomic(&path, "---\nid: T-1\ntitle: ask\nstatus: needs_input\n---\n\n## History\n").unwrap();
}

/// favorites: c; projects: b, d; archived: a (also a favorite), e
const MIXED: &[(&str, &str)] =
    &[("a", "favorite: on\narchived: 2026-01-02\n"), ("b", ""), ("c", "favorite: on\n"), ("d", ""), ("e", "archived: 2026-01-02\n")];

fn press(app: &mut App, c: KeyCode) {
    app.on_key(KeyEvent::new(c, KeyModifiers::NONE));
}

fn ch(app: &mut App, c: char) {
    press(app, KeyCode::Char(c));
}

fn draw(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer();
    (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect()).collect()
}

/// The text rows inside the spaces box, without the right padding.
fn panel(app: &mut App, h: u16) -> Vec<String> {
    let screen = draw(app, 100, h);
    let a = app.spaces_area;
    (a.y + 1..a.bottom() - 1)
        .map(|y| screen[y as usize].chars().skip(a.x as usize + 1).take(a.width as usize - 2).collect::<String>())
        .map(|s| s.trim_end().to_string())
        .collect()
}

/// The names / headers of the panel rows.
fn shown(app: &App) -> Vec<String> {
    app.space_rows()
        .iter()
        .map(|r| match r {
            SpaceRow::Project(i) => app.spaces[*i].project.name.clone(),
            SpaceRow::Header { group, open, count, .. } => format!("{group:?}{}{count}", if *open { "+" } else { "-" }),
            SpaceRow::More { hidden, .. } => format!("more{hidden}"),
        })
        .collect()
}

fn cur(app: &App) -> String {
    app.cur_project().unwrap()
}

/// Clicks column `x` of the panel row showing `what`.
fn click_row(app: &mut App, what: &str, x: u16) {
    draw(app, 100, 30);
    let at = shown(app).iter().position(|s| s == what).unwrap();
    let a = app.spaces_area;
    let row = a.y + 1 + (at - app.spaces_off) as u16;
    app.on_mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: a.x + 1 + x, row, modifiers: KeyModifiers::NONE });
}

fn wheel(app: &mut App, down: bool) {
    let a = app.spaces_area;
    let kind = if down { MouseEventKind::ScrollDown } else { MouseEventKind::ScrollUp };
    app.on_mouse(MouseEvent { kind, column: a.x + 2, row: a.y + 1, modifiers: KeyModifiers::NONE });
}

#[test]
fn rows_are_grouped_and_a_closed_group_keeps_the_current_project() {
    let _h = Home::new("rows", MIXED);
    let mut app = App::new(None).unwrap();
    assert_eq!(cur(&app), "b", "the first active project is selected, not the archived a");
    assert_eq!(shown(&app), ["Favorites+1", "c", "Projects+2", "b", "d", "Archived-2"]);
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    assert_eq!(shown(&app), ["Favorites+1", "c", "Projects-2", "b", "more1", "Archived-2"], "the current one stays");
    ch(&mut app, 'g');
    ch(&mut app, 'a');
    assert_eq!(shown(&app), ["Favorites+1", "c", "Projects-2", "b", "more1", "Archived+2", "a", "e"]);
    let text = panel(&mut app, 30);
    assert_eq!(text[0], "▾ FAVORITES (1)");
    assert_eq!(text[2], "▸ PROJECTS (2)");
    assert!(text[1].starts_with("    c w:0") && text[3].starts_with("  › b w:0"), "{text:?}");
    assert_eq!(text[4], "    … 1 more");
    assert_eq!(text[6], "    a", "an archived row is only the name");
}

#[test]
fn without_favorites_and_archived_there_are_no_headers() {
    let h = Home::new("plain", &[("a", ""), ("b", "")]);
    fs::write(h.dir.join("tui-groups"), "projects=closed\n").unwrap();
    let mut app = App::new(None).unwrap();
    assert_eq!(shown(&app), ["a", "b"]);
    press(&mut app, KeyCode::Tab);
    assert_eq!(cur(&app), "b", "a stored closed state is ignored");
    assert!(panel(&mut app, 30)[1].starts_with("› b w:0"));
}

#[test]
fn tab_and_digits_follow_the_open_groups() {
    let _h = Home::new("tab", MIXED);
    let mut app = App::new(None).unwrap();
    let mut seen = vec![];
    for _ in 0..4 {
        press(&mut app, KeyCode::Tab);
        seen.push(cur(&app));
    }
    assert_eq!(seen, ["d", "c", "b", "d"], "shown order, headers and the closed archive skipped");
    press(&mut app, KeyCode::BackTab);
    assert_eq!(cur(&app), "b");
    ch(&mut app, '1');
    assert_eq!(cur(&app), "c");
    ch(&mut app, '3');
    assert_eq!(cur(&app), "d");
    ch(&mut app, '4');
    assert_eq!(cur(&app), "d", "no fourth project");
    // from a row in a closed group: by panel position
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    press(&mut app, KeyCode::Tab);
    assert_eq!(cur(&app), "c");
}

#[test]
fn clicks_hit_headers_rows_and_the_remove_button() {
    let _h = Home::new("click", MIXED);
    let mut app = App::new(None).unwrap();
    click_row(&mut app, "Archived-2", 2);
    assert_eq!(shown(&app).last().unwrap(), "e");
    click_row(&mut app, "d", 2);
    assert_eq!(cur(&app), "d");
    let w = app.spaces_area.width - 2;
    click_row(&mut app, "c", w - 2);
    assert!(app.input().unwrap().prompt.contains("Remove project 'c'"));
    press(&mut app, KeyCode::Esc);
    // an archived row has no ✕: the same column selects it
    click_row(&mut app, "e", w - 2);
    assert!(app.input().is_none());
    assert_eq!(cur(&app), "e");
}

#[test]
fn wheel_and_more_marks_work_scrolled_in_a_small_window() {
    let names: Vec<String> = (0..12).map(|i| format!("p{i:02}")).collect();
    let mut list: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
    list.push(("z", "archived: 2026-01-02\n"));
    let _h = Home::new("wheel", &list);
    let mut app = App::new(None).unwrap();
    // 14 rows: header, 12 projects, header
    let first = panel(&mut app, 16);
    let h = first.len();
    assert!(h < 14 && first[0].starts_with("▾ PROJECTS (12)"), "{first:?}");
    let bottom = |app: &mut App| {
        let s = draw(app, 100, 16);
        s[app.spaces_area.bottom() as usize - 1].clone()
    };
    assert!(bottom(&mut app).contains(&format!("↓ {} more", 14 - h)));
    for _ in 0..20 {
        wheel(&mut app, true);
        draw(&mut app, 100, 16);
    }
    assert_eq!(app.spaces_off, 14 - h, "the wheel reaches the header below the current project");
    assert!(panel(&mut app, 16)[h - 1].starts_with("▸ ARCHIVED (1)"));
    assert!(bottom(&mut app).contains(&format!("↑ {} more", 14 - h)));
    // a click on the last row after scrolling
    let a = app.spaces_area;
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: a.x + 3,
        row: a.bottom() - 2,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(shown(&app).last().unwrap(), "z");
    // moving the current project brings it back, with its group header
    ch(&mut app, '2');
    assert!(panel(&mut app, 16).iter().any(|l| l.starts_with("  › p01")));
    ch(&mut app, '1');
    assert!(panel(&mut app, 16)[0].starts_with("▾ PROJECTS"));
}

#[test]
fn f_marks_and_unmarks_and_the_groups_are_remembered() {
    let h = Home::new("fav", &[("a", ""), ("b", "")]);
    let mut app = App::new(Some("b")).unwrap();
    let pm = h.dir.join("projects/b/PROJECT.md");
    ch(&mut app, 'F');
    assert!(fs::read_to_string(&pm).unwrap().contains("favorite: on"));
    assert_eq!(shown(&app), ["Favorites+1", "b", "Projects+1", "a"]);
    ch(&mut app, 'g');
    assert!(app.msg.as_ref().unwrap().0.starts_with("g: f favorites"));
    ch(&mut app, 'f');
    ch(&mut app, 'g');
    ch(&mut app, 'q');
    assert!(!app.quit, "another key only cancels g");
    let saved = fs::read_to_string(h.dir.join("tui-groups")).unwrap();
    assert_eq!(saved, "favorites=closed\nprojects=open\narchived=closed\n");
    let mut app = App::new(Some("b")).unwrap();
    assert_eq!(shown(&app), ["Favorites-1", "b", "Projects+1", "a"]);
    ch(&mut app, 'F');
    assert!(!fs::read_to_string(&pm).unwrap().contains("favorite"), "unmark removes the line");
    assert_eq!(shown(&app), ["a", "b"]);
}

#[test]
fn an_archived_project_is_read_only() {
    let h = Home::new("readonly", &[("live", ""), ("old", "archived: 2026-01-02\n")]);
    waiting_card(&h, "old");
    let pm = h.dir.join("projects/old/PROJECT.md");
    let card = h.dir.join("projects/old/tasks/T-1.md");
    let before = (fs::read_to_string(&pm).unwrap(), fs::read_to_string(&card).unwrap());
    let mut app = App::new(Some("live")).unwrap();
    ch(&mut app, 'g');
    ch(&mut app, 'a');
    click_row(&mut app, "old", 2);
    app.refresh();
    let old = &app.spaces[app.cur];
    assert_eq!((old.waiting, old.unseen, old.running, app.beeps), (0, 0, 0, 0));
    assert!(matches!(&app.rows[0], Row::Header(t) if t == "ON HOLD"), "listed, with a neutral title");
    assert_eq!(app.rows.len(), 2, "no SESSIONS / TERMINALS");
    let screen = draw(&mut app, 100, 30).join("\n");
    assert!(screen.contains("old · archived (read only)") && screen.contains("ask"), "{screen}");
    for c in "nNTceFAMxRXtsapyrzuCEY".chars() {
        app.msg = None;
        ch(&mut app, c);
        assert!(app.msg.as_ref().is_some_and(|m| m.0.contains("tf project restore old")), "{c}");
        assert!(app.overlays.is_empty() && app.view != View::Session, "{c}");
    }
    for k in ['a', 'x', ']'] {
        app.msg = None;
        app.on_key(KeyEvent::new(KeyCode::Char(k), KeyModifiers::CONTROL));
        assert!(app.msg.as_ref().is_some_and(|m| m.0.contains("tf project restore old")), "ctrl+{k}");
        assert!(app.overlays.is_empty(), "ctrl+{k}");
    }
    app.msg = None;
    app.act(|_| panic!("act must refuse"));
    assert!(app.msg.is_some());
    ch(&mut app, 'l');
    assert_eq!(app.view, View::Log);
    assert_eq!((fs::read_to_string(&pm).unwrap(), fs::read_to_string(&card).unwrap()), before);
}

#[test]
fn archiving_the_selected_project_outside_drops_what_could_act_on_it() {
    let h = Home::new("outside", &[("a", ""), ("b", "")]);
    waiting_card(&h, "a");
    let mut app = App::new(Some("a")).unwrap();
    ch(&mut app, 'a');
    assert!(app.input().is_some());
    add_front(&store::find_any_project("a").unwrap(), "archived: 2026-01-02\n");
    app.refresh();
    assert_eq!(cur(&app), "a", "stays selected");
    assert!(app.input().is_none(), "the answer box is closed");
    assert!(!app.rows.iter().any(|r| matches!(r, Row::Session(_))));
}

#[test]
fn the_card_cache_reads_only_the_selected_archived_project() {
    let h = Home::new("cache", &[("a", ""), ("x", "archived: 2026-01-02\n"), ("y", "archived: 2026-01-02\n")]);
    for p in ["x", "y"] {
        waiting_card(&h, p);
    }
    let mut app = App::new(None).unwrap();
    let reads = app.cards.reads();
    app.refresh();
    assert_eq!(app.cards.reads(), reads);
    assert_eq!(reads, 3, "the three PROJECT.md files; no card of an archived project");
    ch(&mut app, 'g');
    ch(&mut app, 'a');
    ch(&mut app, '2');
    app.refresh();
    assert_eq!((cur(&app).as_str(), app.cards.reads()), ("x", reads + 1));
}

#[test]
fn a_folder_change_cannot_reach_a_project_archived_meanwhile() {
    let h = Home::new("folder", &[("a", ""), ("b", "")]);
    let mut app = App::new(Some("a")).unwrap();
    app.open_folder_picker();
    let a = tf_core::find_any_project("a").unwrap();
    add_front(&a, "archived: 2026-01-02\n");
    let before = fs::read_to_string(a.dir.join("PROJECT.md")).unwrap();
    // before the next refresh: the choice is refused
    app.confirm_folder("a", &h.dir);
    assert!(app.msg.as_ref().unwrap().0.contains("tf project restore a"));
    assert!(!app.has_overlay(OverlayKind::Folder));
    // the refresh closes the open picker
    app.refresh();
    assert!(app.picker().is_none());
    assert_eq!(fs::read_to_string(a.dir.join("PROJECT.md")).unwrap(), before);
}

#[test]
fn the_more_row_opens_the_group_and_keys_skip_it() {
    let _h = Home::new("more", MIXED);
    let mut app = App::new(None).unwrap();
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    ch(&mut app, '2');
    assert_eq!(cur(&app), "b");
    ch(&mut app, '3');
    assert_eq!(cur(&app), "b", "the row has no number");
    press(&mut app, KeyCode::Tab);
    assert_eq!(cur(&app), "c");
    assert!(!shown(&app).iter().any(|r| r.starts_with("more")), "the group does not hold the current project");
    press(&mut app, KeyCode::BackTab);
    ch(&mut app, 'g');
    ch(&mut app, 'f');
    assert_eq!(shown(&app), ["Favorites-1", "c", "Projects-2", "Archived-2"], "nothing hidden: no row");
    ch(&mut app, 'g');
    ch(&mut app, 'f');
    click_row(&mut app, "c", 4);
    click_row(&mut app, "Favorites+1", 2);
    ch(&mut app, 'g');
    ch(&mut app, 'f');
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    ch(&mut app, '2');
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    assert_eq!(shown(&app), ["Favorites+1", "c", "Projects-2", "b", "more1", "Archived-2"]);
    click_row(&mut app, "more1", 6);
    assert_eq!(shown(&app), ["Favorites+1", "c", "Projects+2", "b", "d", "Archived-2"]);
    assert_eq!(cur(&app), "b");
}

#[test]
fn the_more_row_comes_into_view_and_is_counted_when_scrolling() {
    let names: Vec<String> = (0..12).map(|i| format!("p{i:02}")).collect();
    let mut list: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "favorite: on\n")).collect();
    list.extend([("q0", ""), ("q1", ""), ("q2", "")]);
    let _h = Home::new("morescroll", &list);
    let mut app = App::new(Some("q0")).unwrap();
    ch(&mut app, 'g');
    ch(&mut app, 'p');
    // 16 rows: header, 12 favorites, header, q0, "… 2 more"
    let text = panel(&mut app, 16);
    let h = text.len();
    assert_eq!(text[h - 1], "    … 2 more", "{text:?}");
    assert!(text[h - 2].starts_with("  › q0"));
    assert_eq!(app.spaces_off, 16 - h);
    wheel(&mut app, false);
    let s = draw(&mut app, 100, 16);
    assert!(s[app.spaces_area.bottom() as usize - 1].contains("↓ 1 more"), "{s:?}");
}

#[test]
fn a_narrow_indented_row_keeps_the_figures_and_the_button() {
    let _h = Home::new("narrow", &[("a-very-long-project-name", ""), ("f", "favorite: on\n")]);
    let mut app = App::new(Some("a-very-long-project-name")).unwrap();
    app.spaces[app.cur].waiting = 12;
    let t: String = project_line(&app.spaces[app.cur], true, true, 23, true).spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(t.chars().count(), 23, "{t:?}");
    assert!(t.starts_with("  › a-v") && t.contains(" w:0") && t.contains(" ◉") && t.ends_with("12 ✕ "), "{t:?}");
}
