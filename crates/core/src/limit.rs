//! Usage-limit rules, pure: what counts as a limit message, when it resets, how the back-off grows.
//! No files, no clock: `now` and the UTC offsets are parameters. The record on disk is tf's.

/// Back-off when the message gives no reset time: 15 min, doubling, at most 2 h.
pub const BASE_BACKOFF: u64 = 15 * 60;
pub const MAX_BACKOFF: u64 = 2 * 3600;

#[derive(Debug, PartialEq, Clone)]
pub struct Limit {
    pub until: u64,
    pub backoff: u64,
    pub text: String,
}

/// Is this error text a usage / rate limit (status = API error status, if any)?
pub fn is_limit_text(text: &str, status: Option<u64>) -> bool {
    let l = text.to_lowercase();
    status == Some(429)
        || (l.contains("limit")
            && (l.contains("hit your")
                || l.contains("reached")
                || l.contains("exceeded")
                || l.contains("resets")
                || l.contains("usage")
                || l.contains("rate")))
        || l.contains("overloaded")
        || l.contains("rate_limit")
        || l.contains("429")
}

/// The reset moment (unix seconds) in "… resets 6:40pm (Europe/Athens)": the next such time of day
/// after `now`. `local` is the machine's UTC offset in seconds; `zone` gives the offset of a named
/// zone (None = unknown: the time is read in local time). None if no time of day is found.
pub fn parse_reset(text: &str, now: u64, local: i32, zone: &dyn Fn(&str) -> Option<i32>) -> Option<u64> {
    let l = text.to_lowercase();
    let after = &l[l.find("resets")? + "resets".len()..];
    let mut words = after.split_whitespace();
    let mut tok = words.next()?;
    if tok == "at" {
        tok = words.next()?;
    }
    let tok = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ':');
    let (digits, ampm) = match tok.strip_suffix("pm") {
        Some(d) => (d, Some(true)),
        None => match tok.strip_suffix("am") {
            Some(d) => (d, Some(false)),
            None => (tok, None),
        },
    };
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?),
        None => (digits.parse::<u64>().ok()?, 0),
    };
    let h = match ampm {
        Some(pm) if (1..=12).contains(&h) => h % 12 + if pm { 12 } else { 0 },
        Some(_) => return None,
        None => h,
    };
    if h > 23 || m > 59 {
        return None;
    }
    let off =
        text.find('(').and_then(|a| text[a + 1..].find(')').map(|b| &text[a + 1..a + 1 + b])).and_then(|z| zone(z.trim())).unwrap_or(local)
            as i64;
    let local_now = now as i64 + off;
    let mut t = local_now - local_now.rem_euclid(86400) + (h * 3600 + m * 60) as i64;
    if t <= local_now {
        t += 86400;
    }
    Some((t - off) as u64)
}

/// What to write after a limit hit with `text` at `now`, given the record `prev` of the account.
/// None = keep the record as it is (a retry inside the same window: stay quiet).
pub fn next_record(prev: Option<&Limit>, text: &str, now: u64, local: i32, zone: &dyn Fn(&str) -> Option<i32>) -> Option<Limit> {
    let (until, backoff) = match parse_reset(text, now, local, zone) {
        Some(u) => (u, 0),
        None => {
            if prev.is_some_and(|p| p.until > now) {
                return None;
            }
            let b = match prev {
                Some(p) if p.backoff > 0 => (p.backoff * 2).min(MAX_BACKOFF),
                _ => BASE_BACKOFF,
            };
            (now + b, b)
        }
    };
    if prev.is_some_and(|p| p.until > now && p.until >= until) {
        return None;
    }
    Some(Limit { until, backoff, text: text.to_string() })
}

/// Does the record still hold at `now`?
pub fn holds(l: &Limit, now: u64) -> bool {
    l.until > now
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-07 12:00:00 UTC = 14:00 in Athens (+2)
    const NOON: u64 = 1_796_644_800;
    const ATH: i32 = 7200;
    fn z(n: &str) -> Option<i32> {
        (n == "Europe/Athens").then_some(ATH)
    }

    #[test]
    fn limit_texts() {
        assert!(is_limit_text("You've hit your 5-hour limit · resets 6:40pm (Europe/Athens)", None));
        assert!(is_limit_text("API Error: 529 overloaded_error", None));
        assert!(is_limit_text("x", Some(429)));
        assert!(!is_limit_text("tests failed", None));
    }

    #[test]
    fn parses_12h_and_24h_with_and_without_zone() {
        let t = |s: &str, local| parse_reset(s, NOON, local, &z);
        // 14:00 local now; 6:40pm Athens = 16:40 UTC
        assert_eq!(t("resets 6:40pm (Europe/Athens)", 0), Some(NOON + 4 * 3600 + 40 * 60));
        assert_eq!(t("resets 18:40 (Europe/Athens)", 0), t("resets 6:40pm (Europe/Athens)", 0));
        // no zone: local time (here Athens)
        assert_eq!(t("resets 6:40pm", ATH), t("resets 6:40pm (Europe/Athens)", 0));
        // unknown zone falls back to local
        assert_eq!(t("resets 6pm (Mars/Base)", ATH), Some(NOON + 4 * 3600));
        // already past today: tomorrow
        assert_eq!(t("resets 1:00pm (Europe/Athens)", 0), Some(NOON - 3600 + 86400));
        assert_eq!(t("resets 12am (Europe/Athens)", 0), Some(NOON + 10 * 3600));
        assert_eq!(t("resets 12pm (Europe/Athens)", 0), Some(NOON - 2 * 3600 + 86400));
    }

    #[test]
    fn unparseable_is_none() {
        for s in ["resets soon", "no time here", "resets 25:00", "resets 13pm", "resets"] {
            assert_eq!(parse_reset(s, NOON, 0, &z), None, "{s}");
        }
    }

    #[test]
    fn backoff_grows_and_retries_stay_quiet() {
        let n = NOON;
        let first = next_record(None, "overloaded", n, 0, &z).unwrap();
        assert_eq!((first.until, first.backoff), (n + BASE_BACKOFF, BASE_BACKOFF));
        assert!(next_record(Some(&first), "overloaded", n + 5, 0, &z).is_none(), "retry inside the window");
        let later = n + BASE_BACKOFF + 1;
        let second = next_record(Some(&first), "overloaded", later, 0, &z).unwrap();
        assert_eq!(second.backoff, BASE_BACKOFF * 2);
        let mut p = second;
        for _ in 0..10 {
            p = next_record(Some(&p), "overloaded", p.until + 1, 0, &z).unwrap();
        }
        assert_eq!(p.backoff, MAX_BACKOFF);
        // a parsed reset time wins and resets the backoff
        let r = next_record(Some(&p), "resets 6:40pm (Europe/Athens)", later + 86400 * 2, 0, &z).unwrap();
        assert_eq!(r.backoff, 0);
        assert!(holds(&r, r.until - 1) && !holds(&r, r.until));
    }
}
