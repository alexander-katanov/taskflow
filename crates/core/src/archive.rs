//! Archiving of old closed tasks. An archived task keeps its file and stays in the tracker (ids are
//! never reused, blockers, usage and `tf show` work as before); it only carries `archived: <date>`
//! in its frontmatter and the lists skip it.

use crate::card::Card;
use chrono::{Datelike, Duration, Local, NaiveDate, Weekday};

pub const DEFAULT_AFTER: u32 = 3;

pub fn is_closed(c: &Card) -> bool {
    matches!(c.status().as_str(), "done" | "failed" | "cancelled")
}

pub fn is_archived(c: &Card) -> bool {
    c.front.get("archived").is_some_and(|v| !v.trim().is_empty())
}

/// The project's `archive_after` in working days; None = off (`off`, `0`, `false`). Unset = 3.
pub fn threshold(project: &Card) -> Option<u32> {
    threshold_of(&project.front)
}

/// [`threshold`] from the project's front alone.
pub fn threshold_of(front: &crate::front::Front) -> Option<u32> {
    match front.get("archive_after").map(|v| v.trim().to_lowercase()) {
        None => Some(DEFAULT_AFTER),
        Some(v) if v.is_empty() => Some(DEFAULT_AFTER),
        Some(v) => match v.as_str() {
            "off" | "false" | "no" => None,
            _ => match v.parse::<u32>() {
                Ok(0) => None,
                Ok(n) => Some(n),
                Err(_) => Some(DEFAULT_AFTER),
            },
        },
    }
}

/// Date of the last `→ Done` / `→ Failed` History line (`- MM-DD HH:MM who: Review → Done: ...`).
/// History has no year: the latest such date that is not after `today`.
pub fn closed_on(c: &Card, today: NaiveDate) -> Option<NaiveDate> {
    let h = c.section("History")?;
    let line = h.lines().rev().find(|l| l.contains("→ Done") || l.contains("→ Failed") || l.contains("→ Cancelled"))?;
    let md = line.trim().strip_prefix("- ")?.get(..5)?;
    let (m, d) = md.split_once('-')?;
    let (m, d): (u32, u32) = (m.parse().ok()?, d.parse().ok()?);
    let try_year = |y: i32| NaiveDate::from_ymd_opt(y, m, d);
    match try_year(today.year()) {
        Some(x) if x <= today => Some(x),
        _ => try_year(today.year() - 1).or_else(|| try_year(today.year() - 2)),
    }
}

/// Mon–Fri days in `(from, to]`.
pub fn working_days_between(from: NaiveDate, to: NaiveDate) -> u32 {
    let mut n = 0;
    let mut d = from;
    while d < to {
        d += Duration::days(1);
        if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            n += 1;
        }
    }
    n
}

/// True when the card is a closed, not yet archived task that was closed more than `after` working days ago.
/// Done tasks whose delivery failed need the human and are never archived.
pub fn due(c: &Card, after: u32, today: NaiveDate) -> bool {
    if c.parent().is_some() || !is_closed(c) || is_archived(c) {
        return false;
    }
    if c.status() == "done" && c.front.get("delivered").as_deref() == Some("failed") {
        return false;
    }
    let back = c.front.get("unarchived").and_then(|v| NaiveDate::parse_from_str(v.trim(), "%Y-%m-%d").ok());
    closed_on(c, today).max(back).is_some_and(|d| working_days_between(d, today) > after)
}

#[allow(clippy::disallowed_methods)] // the clock reader; rules get `now` as a parameter
pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(status: &str, hist: &str) -> Card {
        Card::parse("x".into(), &format!("---\nid: T-1\nstatus: {status}\n---\n\n## History\n{hist}\n")).unwrap()
    }
    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn friday_close_is_shown_until_wednesday_and_archived_thursday() {
        // 2026-12-04 is a Friday
        let c = card("done", "- 12-04 10:00 you: Review → Done: accepted");
        for (day, expect) in [(5, false), (6, false), (7, false), (8, false), (9, false), (10, true), (11, true)] {
            assert_eq!(due(&c, 3, d(2026, 12, day)), expect, "Dec {day}");
        }
    }

    #[test]
    fn four_working_days_ago_is_due_and_weekends_do_not_count() {
        let c = card("failed", "- 12-01 10:00 you: Review → Failed");
        assert!(due(&c, 3, d(2026, 12, 7))); // Tue → Mon = 4
        assert!(!due(&c, 3, d(2026, 12, 4))); // 3
                                              // closed on a Saturday: counting starts Monday
        let c = card("done", "- 12-05 10:00 you: Review → Done");
        assert!(!due(&c, 3, d(2026, 12, 9)));
        assert!(due(&c, 3, d(2026, 12, 10)));
    }

    #[test]
    fn year_is_inferred_and_last_close_wins() {
        let c = card("done", "- 12-30 10:00 you: Review → Done\n- 01-02 10:00 you: Done → Review\n- 01-03 10:00 you: Review → Done");
        assert_eq!(closed_on(&c, d(2026, 1, 20)), Some(d(2026, 1, 3)));
        let c = card("done", "- 12-30 10:00 you: Review → Done");
        assert_eq!(closed_on(&c, d(2026, 1, 20)), Some(d(2025, 12, 30)));
    }

    #[test]
    fn settings_and_exceptions() {
        let p = |v: &str| Card::parse("p".into(), &format!("---\nname: x\n{v}---\n")).unwrap();
        assert_eq!(threshold(&p("")), Some(3));
        assert_eq!(threshold(&p("archive_after: 5\n")), Some(5));
        assert_eq!(threshold(&p("archive_after: 0\n")), None);
        assert_eq!(threshold(&p("archive_after: off\n")), None);
        let old = "- 11-02 10:00 you: Review → Done";
        assert!(!due(&card("review", old), 3, d(2026, 12, 4)));
        let mut c = card("done", old);
        c.front.set_raw("delivered", "failed");
        assert!(!due(&c, 3, d(2026, 12, 4)));
        let mut c = card("done", old);
        c.front.set_raw("archived", "2026-12-04");
        assert!(is_archived(&c) && !due(&c, 3, d(2026, 12, 4)));
    }

    #[test]
    fn unarchive_restarts_the_clock() {
        let mut c = card("done", "- 11-02 10:00 you: Review → Done");
        assert!(due(&c, 3, d(2026, 12, 4)));
        c.front.set_raw("unarchived", "2026-12-04");
        assert!(!due(&c, 3, d(2026, 12, 8)));
        assert!(due(&c, 3, d(2026, 12, 10)));
    }
}
