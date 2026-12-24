// No file or process access in here: draw code reads the App model only (see clippy.toml, data.rs).
#![deny(clippy::disallowed_methods)]

use super::*;

pub(super) fn author_color(who: &str) -> Color {
    // `reviewer@tok`: the account does not change the colour
    let w = who.trim().split('@').next().unwrap_or("");
    let w = if w.starts_with("main(") { "main" } else { w };
    if w == "you" {
        Color::Green
    } else if w == "main" {
        Color::Blue
    } else if w == "lead" {
        Color::Magenta
    } else if w.starts_with("worker") {
        Color::Yellow
    } else if w.starts_with("reviewer") {
        Color::Cyan
    } else {
        Color::DarkGray
    }
}

/// The head of a log-style entry, if `l` starts one: the spans before the text (time, author
/// coloured, `↳` for an answer), the text, and whether it is a top-level question (a new round).
/// History/Decisions: `- MM-DD HH:MM who: text`; Questions: `- [MM-DD HH:MM who] text`, answers
/// indented `  - [MM-DD HH:MM you] text`.
pub(super) fn entry_head(l: &str) -> Option<(Vec<Span<'static>>, String, bool)> {
    let indent = l.len() - l.trim_start().len();
    let rest = l.trim_start().strip_prefix("- ")?;
    if rest.len() > 12 && rest.as_bytes()[2] == b'-' && rest.as_bytes()[5] == b' ' {
        let (ts, after) = rest.split_at(11);
        if let Some((who, text)) = after.trim_start().split_once(": ") {
            let head = vec![
                Span::raw(" ".repeat(indent + 2)),
                Span::styled(ts[6..].to_string(), Style::new().fg(Color::DarkGray)),
                Span::raw(" "),
                Span::styled(format!("{who:<6}"), Style::new().fg(author_color(who))),
                Span::raw(" "),
            ];
            return Some((head, text.to_string(), false));
        }
    }
    let (meta, text) = rest.strip_prefix('[')?.split_once("] ")?;
    // "MM-DD HH:MM who"; anything else (say "- [ ] item" inside a question) is plain text
    if meta.len() < 13 || meta.as_bytes()[2] != b'-' || meta.as_bytes()[5] != b' ' {
        return None;
    }
    let who = meta.get(12..).unwrap_or("");
    let answer = indent > 0;
    let head = vec![
        Span::raw("  "),
        Span::raw(if answer { "  ↳ " } else { "" }),
        Span::styled(meta.get(6..11).unwrap_or("").to_string(), Style::new().fg(Color::DarkGray)),
        Span::raw(" "),
        Span::styled(format!("{who:<6}"), Style::new().fg(author_color(who))),
        Span::raw(" "),
    ];
    Some((head, text.to_string(), !answer))
}

/// Questions/Decisions/History, `width` columns wide. An entry's continuation lines (stored as raw
/// lines after it) and its wrapped rows sit under the entry's text column, so they read as part of
/// it. With `rounds` (Questions), a dim rule comes before each lead question but the first: one
/// round (a question and the answers to it) per block.
pub(super) fn entry_lines(s: &str, width: usize, rounds: bool) -> Vec<Line<'static>> {
    let mut out = vec![];
    let mut indent = 2;
    let mut first_round = true;
    for l in s.lines() {
        let (head, text) = match entry_head(l) {
            Some((head, text, new_round)) => {
                if rounds && new_round {
                    if !first_round {
                        out.push(Line::styled(
                            format!("  {}", "─".repeat(width.saturating_sub(4).max(1))),
                            Style::new().fg(Color::DarkGray),
                        ));
                    }
                    first_round = false;
                }
                indent = head.iter().map(|s| s.width()).sum();
                (head, text)
            }
            None => (vec![Span::raw(" ".repeat(indent))], l.trim_end().to_string()),
        };
        if text.trim().is_empty() {
            out.push(Line::from(head));
            continue;
        }
        for (i, row) in wrap_words(&text, width.saturating_sub(indent).max(20)).into_iter().enumerate() {
            let lead = if i == 0 { head.clone() } else { vec![Span::raw(" ".repeat(indent))] };
            out.push(Line::from([lead, vec![Span::raw(row)]].concat()));
        }
    }
    out
}

pub(super) fn checkbox_line(l: &str) -> Line<'static> {
    let t = l.trim_start();
    for (pfx, mark, color) in [("- [ ] ", "☐ ", Color::Reset), ("- [x] ", "☑ ", Color::Green), ("- [X] ", "☑ ", Color::Green)] {
        if let Some(rest) = t.strip_prefix(pfx) {
            return Line::from(vec![Span::raw("  "), Span::styled(mark, Style::new().fg(color)), Span::raw(rest.to_string())]);
        }
    }
    Line::from(format!("  {l}"))
}

pub(super) fn heading(s: &str) -> Line<'static> {
    let name = if s == "Summary" { "Summary from the lead" } else { s };
    Line::from(Span::styled(format!(" {name} "), Style::new().reversed().bold()))
}

pub(super) fn section_lines(c: &Card, name: &str, out: &mut Vec<Line<'static>>, f: fn(&str) -> Line<'static>) {
    let Some(s) = c.section(name) else { return };
    let s = s.trim_matches('\n');
    if s.trim().is_empty() {
        return;
    }
    out.push(Line::raw(""));
    out.push(heading(name));
    for l in s.lines() {
        out.push(f(l));
    }
}

/// The right pane for a task: status line, then sections in reading order.
/// For a task that waits for you: what it waits for and the keys to answer, in the card's top banner.
pub(super) fn attention_banner(c: &Card) -> Option<(Color, Vec<Line<'static>>)> {
    let key = |k: &str| Span::styled(format!(" {k} "), Style::new().fg(Color::Black).bg(Color::Gray));
    let st = c.status();
    let (color, head, keys): (Color, String, Vec<Span>) = match st.as_str() {
        "review" => {
            let outcome = c.front.get("outcome");
            if !matches!(outcome.as_deref(), Some("success" | "failed")) {
                let head =
                    "◆ Waiting for you: review. The lead set no outcome (success / failed): read the Summary and decide.".to_string();
                let keys = vec![
                    key("y"),
                    Span::raw(" accept → Done   "),
                    key("f"),
                    Span::raw(" accept → Failed   "),
                    key("r"),
                    Span::raw(" send back to ToDo   "),
                    key("C"),
                    Span::raw(" close"),
                ];
                return Some((Color::Magenta, vec![Line::styled(head, Style::new().fg(Color::Magenta).bold()), Line::from(keys)]));
            }
            let failed = outcome.as_deref() == Some("failed");
            let head = if failed {
                "◆ Waiting for you: review. The lead could not do it (outcome failed), see Summary.".to_string()
            } else {
                "◆ Waiting for you: review. Read the lead's Summary below and try its \"How to check\" steps.".to_string()
            };
            let to = if failed { " accept → Failed   " } else { " accept → Done   " };
            (
                Color::Magenta,
                head,
                vec![
                    key("y"),
                    Span::raw(to),
                    key("r"),
                    Span::raw(" send back to ToDo with what to fix   "),
                    key("C"),
                    Span::raw(" close (cancel)"),
                ],
            )
        }
        "needs_input" => (
            Color::Yellow,
            format!("? Waiting for you: the lead asks: {}", last_question(c)),
            vec![key("a"), Span::raw(" answer   "), key("C"), Span::raw(" close (cancel)")],
        ),
        "impediment" => (
            Color::Red,
            format!("⚠ Waiting for you: the lead is blocked: {}", impediment_reason(c)),
            vec![
                key("p"),
                Span::raw(" fixed it, resume   "),
                key("t"),
                Span::raw(" back to ToDo   "),
                key("C"),
                Span::raw(" close (cancel)"),
            ],
        ),
        "done" if c.front.get("delivered").as_deref() == Some("failed") => {
            (Color::Red, "⚠ Waiting for you: delivery failed, see History.".to_string(), vec![key("p"), Span::raw(" retry delivery")])
        }
        _ => return None,
    };
    Some((color, vec![Line::styled(head, Style::new().fg(color).bold()), Line::from(keys)]))
}

pub(super) fn card_lines(t: &Tracker, c: &Card, width: usize, io: &CardIo) -> Vec<Line<'static>> {
    let st = c.status();
    let mut out = vec![];
    let mut meta = vec![Span::styled(model::label(&st), Style::new().fg(status_color(&st)).bold())];
    let mut add = |s: String| {
        meta.push(Span::styled(" · ", Style::new().fg(Color::DarkGray)));
        meta.push(Span::raw(s));
    };
    if let Some(r) = c.front.get("risk") {
        add(format!("risk {r}"));
    }
    if let Some(b) = c.front.get("base").filter(|b| !b.is_empty()) {
        add(format!("base {b}"));
    }
    let auto = c.front.get("lead_using_auto").as_deref() == Some("yes");
    if let Some(l) = io.models.lead_label(c.front.get("lead_using").as_deref(), auto) {
        add(l);
    } else if let Some(m) = c.front.get("lead_model") {
        add(format!("lead {m}"));
    }
    if let Some(w) = io.models.workers.get(&c.id()) {
        add(format!("worker {}", tf_core::models::display(w)));
    }
    if let Some(r) = io.models.reviewer_label().filter(|_| c.parent().is_none()) {
        add(format!("last reviewer {r}"));
    }
    if let Some(a) = &io.acct {
        add(format!("acct {a}"));
    }
    let eff_browser = c.front.get("browser").filter(|b| !b.is_empty()).or_else(|| t.project.card.front.get("browser"));
    if (c.front.get("lead_browser").as_deref() == Some("chrome") && io.lead_running) || eff_browser.as_deref() == Some("chrome") {
        add("🌐 chrome".into());
    }
    if let Some(h) = &io.browser_wait {
        add(format!("⏳ waiting for browser ({h})"));
    }
    let mut phase_span = None;
    if let Some(v) = &io.phase {
        let col = match v.level {
            crate::phase::Level::Warn => Color::Yellow,
            crate::phase::Level::Dim => Color::DarkGray,
            crate::phase::Level::Normal => Color::Green,
        };
        phase_span = Some(Span::styled(format!("{} {}", v.icon, v.long), Style::new().fg(col)));
    }
    let spent = io.spent;
    if !spent.is_empty() {
        add(format!("≈ {}", spent.label()));
    }
    if let Some(o) = c.front.get("outcome") {
        add(format!("outcome {o}"));
    }
    if let Some(d) = c.front.get("delivered") {
        add(format!("delivered {d}"));
    }
    if let Some(fi) = c.front.get("found_in") {
        add(format!("found in {fi}"));
    }
    // the author is a link (click / o): first line under the title
    if let Some(l) = io.author.clone().or_else(|| crate::ops::author_line(c, &[])) {
        out.push(Line::styled(l, Style::new().fg(Color::Cyan).add_modifier(ratatui::style::Modifier::UNDERLINED)));
    }
    out.push(Line::from(meta));
    if let Some(sp) = phase_span {
        out.push(Line::from(sp));
    }
    let b = blockers_str(t, c);
    if !b.is_empty() {
        out.push(Line::styled(format!("waiting for {}", b.trim_start_matches("⛔ ").trim()), Style::new().fg(Color::Red)));
    }

    // in Review, what you need comes first (the lead's Summary, then Acceptance); the rest is dimmed
    let review = st == "review";
    section_lines(c, "Summary", &mut out, summary_line);
    for name in ["PR status", "Review feedback"] {
        section_lines(c, name, &mut out, |l| Line::from(format!("  {l}")));
    }
    if review {
        section_lines(c, "Acceptance", &mut out, checkbox_line);
    }
    let dim_from = out.len();
    section_lines(c, "Description", &mut out, |l| Line::from(format!("  {l}")));
    if !review {
        section_lines(c, "Acceptance", &mut out, checkbox_line);
    }
    section_lines(c, "Plan", &mut out, |l| Line::from(format!("  {l}")));

    let subs = t.subtree(&c.id());
    if !subs.is_empty() {
        let (d, n) = progress(&subs);
        out.push(Line::raw(""));
        out.push(heading(&format!("Subtasks {d}/{n}")));
        for s in subs {
            let depth = s.id().matches('.').count();
            let sst = s.status();
            let model_ = io.models.worker(&s.id(), &s.front.get("model").unwrap_or_default());
            let att = s.front.get("attempts").filter(|a| a != "0").map(|a| format!(" #{a}")).unwrap_or_default();
            let mut spans = vec![
                Span::raw("  ".repeat(depth)),
                Span::styled(format!("{} ", model::icon(&sst)), Style::new().fg(status_color(&sst))),
                Span::styled(format!("{:<7} ", s.id()), Style::new().fg(Color::DarkGray)),
                Span::raw(s.title()),
                Span::styled(att, Style::new().fg(Color::Yellow)),
                Span::styled(format!("  worker({model_}, {})", crate::worker_effort_label(t)), Style::new().fg(Color::Yellow)),
            ];
            if let Some(a) = &io.acct {
                spans.push(Span::styled(format!(" · {a}"), Style::new().fg(Color::DarkGray)));
            }
            let b = blockers_str(t, s);
            if !b.is_empty() {
                spans.push(Span::styled(format!("  {}", b.trim()), Style::new().fg(Color::Red)));
            }
            out.push(Line::from(spans));
            let review = s.section("Review").and_then(|r| r.lines().rev().find(|l| !l.trim().is_empty()).map(String::from));
            if let Some(r) = review {
                out.push(Line::styled(
                    format!("{}    review: {}", "  ".repeat(depth), one_line(&r, 200)),
                    Style::new().fg(Color::DarkGray),
                ));
            }
        }
    }

    for (name, rounds) in [("Questions", true), ("Decisions", false), ("History", false)] {
        if let Some(s) = c.section(name).filter(|s| !s.trim().is_empty()) {
            out.push(Line::raw(""));
            out.push(heading(name));
            out.extend(entry_lines(s.trim_matches('\n'), width, rounds));
        }
    }
    if review {
        for l in &mut out[dim_from..] {
            *l = std::mem::take(l).patch_style(Style::new().dim());
        }
    }
    out
}

/// Summary lines: a "Label:" at the start (Result:, How to check:, Changed: …) is bold.
pub(super) fn summary_line(l: &str) -> Line<'static> {
    let t = l.trim_start();
    if let Some((label, rest)) = t.split_once(':') {
        if !label.is_empty() && label.len() <= 24 && label.chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '/') {
            return Line::from(vec![Span::raw("  "), Span::styled(format!("{label}:"), Style::new().bold()), Span::raw(rest.to_string())]);
        }
    }
    Line::from(format!("  {l}"))
}

/// A log entry: time, actor padded to the widest actor in this run (colored), text.
/// One log entry, wrapped to `width`; continuation lines are indented under the text.
pub(super) fn log_lines(ts: &str, actor: &str, text: &str, w: usize, width: usize) -> Vec<Line<'static>> {
    let color = if text.starts_with('✗') { Color::Red } else { author_color(actor.split('(').next().unwrap_or(actor)) };
    let text_style = if text.starts_with('✗') { Style::new().fg(Color::Red) } else { Style::new() };
    let indent = ts.chars().count() + 1 + w + 1;
    let chunks = wrap_words(text, width.saturating_sub(indent).max(20));
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let head = if i == 0 {
                vec![
                    Span::styled(format!("{ts} "), Style::new().fg(Color::DarkGray)),
                    Span::styled(format!("{actor:<w$} "), Style::new().fg(color)),
                ]
            } else {
                vec![Span::raw(" ".repeat(indent))]
            };
            Line::from([head, vec![Span::styled(chunk, text_style)]].concat())
        })
        .collect()
}

/// Splits text into lines of at most `width` chars, breaking at spaces where it can.
pub(super) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out = vec![];
    for para in text.split('\n') {
        let mut rest: Vec<char> = para.chars().collect();
        loop {
            if rest.len() <= width {
                out.push(rest.iter().collect());
                break;
            }
            let cut = rest[..=width].iter().rposition(|c| *c == ' ').filter(|&i| i > width / 2).unwrap_or(width);
            out.push(rest[..cut].iter().collect::<String>().trim_end().to_string());
            let skip = if rest.get(cut) == Some(&' ') { cut + 1 } else { cut };
            rest = rest[skip..].to_vec();
        }
    }
    out
}
