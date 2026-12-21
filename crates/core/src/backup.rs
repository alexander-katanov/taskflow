//! Pure rules for backups of `~/.taskflow`: what is included, archive names,
//! retention and a change fingerprint. No clock: `now` is a parameter.

use std::path::{Component, Path, PathBuf};

/// Is this path (relative to the taskflow home) part of a backup?
pub fn included(rel: &Path) -> bool {
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    if parts.len() != rel.components().count() || parts.is_empty() {
        return false;
    }
    match parts.as_slice() {
        ["config.yml"] | ["terminals.json"] => true,
        [f] => f.starts_with("main-session"),
        ["projects", _, "PROJECT.md"] | ["projects", _, "sessions.json"] => true,
        ["projects", _, "tasks", _, ..] => true,
        _ => false,
    }
}

/// Sorted relative paths of all included files under `home`.
pub fn list_files(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(home, Path::new(""), &mut out);
    out.sort();
    out
}

fn walk(home: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(home.join(rel)) else {
        return;
    };
    for e in rd.flatten() {
        let r = rel.join(e.file_name());
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            // prune excluded top-level and per-project dirs early
            let top = rel.as_os_str().is_empty();
            let name = e.file_name();
            let name = name.to_string_lossy();
            let in_project = rel.components().count() == 2 && rel.starts_with("projects");
            if (top && name != "projects") || (in_project && name != "tasks") {
                continue;
            }
            walk(home, &r, out);
        } else if ft.is_file() && included(&r) {
            out.push(r);
        }
    }
}

/// `<machine>-<YYYYMMDDTHHMMSSZ>.tar.gz.age`
pub fn backup_name(machine: &str, now_unix: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(now_unix);
    format!("{machine}-{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z.tar.gz.age")
}

/// Inverse of [`backup_name`]: (machine, unix time).
pub fn parse_name(name: &str) -> Option<(String, i64)> {
    let base = name.strip_suffix(".tar.gz.age")?;
    if base.len() < 18 || !base.is_char_boundary(base.len() - 17) {
        return None;
    }
    let (m, ts) = base.split_at(base.len() - 16);
    let machine = m.strip_suffix('-')?;
    if machine.is_empty() {
        return None;
    }
    let b = ts.as_bytes();
    if b[8] != b'T' || b[15] != b'Z' || !b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit) {
        return None;
    }
    let n = |a: usize, z: usize| ts[a..z].parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0, 4)?, n(4, 6)?, n(6, 8)?, n(9, 11)?, n(11, 13)?, n(13, 15)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let unix = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s;
    Some((machine.to_string(), unix))
}

/// Names to delete: keep the newest backup of each of the 7 most recent UTC
/// days with backups, plus the newest of each of the 4 most recent ISO weeks
/// (Monday start, UTC) with backups.
pub fn to_delete(items: &[(String, i64)], _now: i64) -> Vec<String> {
    let mut sorted: Vec<&(String, i64)> = items.iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut keep: Vec<&str> = Vec::new();
    let (mut days, mut weeks): (Vec<i64>, Vec<i64>) = (vec![], vec![]);
    for (name, t) in &sorted {
        let day = t.div_euclid(86400);
        // 1970-01-01 was a Thursday; days since Monday = (day + 3) mod 7
        let week = (day + 3).div_euclid(7);
        if !days.contains(&day) && days.len() < 7 {
            days.push(day);
            keep.push(name);
        }
        if !weeks.contains(&week) && weeks.len() < 4 {
            weeks.push(week);
            keep.push(name);
        }
    }
    items.iter().filter(|(n, _)| !keep.contains(&n.as_str())).map(|(n, _)| n.clone()).collect()
}

/// Stable FNV-1a 64 hex over (path, content) entries, for change detection.
pub fn fingerprint(entries: &[(PathBuf, Vec<u8>)]) -> String {
    let mut sorted: Vec<&(PathBuf, Vec<u8>)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    for (p, c) in sorted {
        let p = p.to_string_lossy();
        feed(&(p.len() as u64).to_le_bytes());
        feed(p.as_bytes());
        feed(&(c.len() as u64).to_le_bytes());
        feed(c);
    }
    format!("{h:016x}")
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86400;

    #[test]
    fn selection_table() {
        let yes = [
            "config.yml",
            "terminals.json",
            "main-session",
            "main-session.json",
            "projects/a/PROJECT.md",
            "projects/a/sessions.json",
            "projects/a/tasks/T-1.md",
            "projects/a/tasks/sub/x.md",
        ];
        let no = [
            "config.yml.bak",
            "tfd.pid",
            "tfd.sock",
            "x.lock",
            "tui-state.json",
            "stats-repo/a",
            "trace/x",
            "logs/a.log",
            "projects/a/runs/r1/out",
            "projects/a/tasks",
            "projects/PROJECT.md",
            "projects/a/other.md",
            "sub/main-session",
            "../config.yml",
            "/config.yml",
            "",
        ];
        for p in yes {
            assert!(included(Path::new(p)), "{p}");
        }
        for p in no {
            assert!(!included(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn list_files_sorted_filtered() {
        let d = std::env::temp_dir().join(format!("tf-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["config.yml", "tfd.pid", "projects/a/PROJECT.md", "projects/a/runs/x", "projects/a/tasks/T-1.md", "trace/t"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let got = list_files(&d);
        let _ = std::fs::remove_dir_all(&d);
        let want: Vec<PathBuf> = ["config.yml", "projects/a/PROJECT.md", "projects/a/tasks/T-1.md"].iter().map(PathBuf::from).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn names_roundtrip() {
        let t = 1_766_320_800; // 2025-12-21T12:40:00Z
        let n = backup_name("my-mac.local", t);
        assert_eq!(n, "my-mac.local-20251221T124000Z.tar.gz.age");
        assert_eq!(parse_name(&n), Some(("my-mac.local".to_string(), t)));
        assert_eq!(backup_name("m", 0), "m-19700101T000000Z.tar.gz.age");
        assert!(n.len() <= 128 && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)));
        for bad in [
            "",
            "x.tar.gz.age",
            "-20251221T124000Z.tar.gz.age",
            "m-20251321T124000Z.tar.gz.age",
            "m-20251221T124000Z.tar.gz",
            "m-2025122AT124000Z.tar.gz.age",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    fn it(n: &str, t: i64) -> (String, i64) {
        (n.to_string(), t)
    }

    #[test]
    fn retention_keeps_newest_per_day() {
        // 2025-12-21 is a Sunday; day0 = that day.
        let d0 = parse_name("m-20251221T000000Z.tar.gz.age").unwrap().1;
        let items = vec![it("a", d0 + 100), it("b", d0 + 200), it("c", d0 + 50)];
        let del = to_delete(&items, d0 + DAY);
        assert_eq!(del.len(), 2);
        assert!(!del.contains(&"b".to_string()));
    }

    #[test]
    fn retention_days_and_weeks() {
        let d0 = parse_name("m-20251221T000000Z.tar.gz.age").unwrap().1; // Sunday
                                                                         // one backup per day for 40 days back
        let items: Vec<_> = (0..40).map(|i| it(&format!("n{i}"), d0 - i * DAY + 3600)).collect();
        let del = to_delete(&items, d0 + DAY);
        let kept: Vec<_> = items.iter().filter(|(n, _)| !del.contains(n)).map(|x| x.0.clone()).collect();
        // days 0..7 kept; weeks: Sunday d0 week (already), then the newest of prior
        // 3 weeks = their Sundays (i=7,14,21)
        let mut want: Vec<String> = (0..7).map(|i| format!("n{i}")).collect();
        want.extend([7, 14, 21].map(|i| format!("n{i}")));
        let mut k = kept.clone();
        k.sort();
        want.sort();
        assert_eq!(k, want);
    }

    #[test]
    fn retention_gaps_and_empty() {
        assert!(to_delete(&[], 0).is_empty());
        // sparse: 3 backups far apart are all kept (days with backups only)
        let items = vec![it("a", 0), it("b", 100 * DAY), it("c", 200 * DAY)];
        assert!(to_delete(&items, 300 * DAY).is_empty());
        // 10 weekly backups (Mondays): the 7 newest days are kept, older ones are not
        let items: Vec<_> = (0..10).map(|i| it(&format!("w{i}"), (4 + i * 7) * DAY)).collect();
        let del = to_delete(&items, 40 * DAY);
        assert_eq!(del, ["w0", "w1", "w2"]);
    }

    #[test]
    fn week_boundary_monday() {
        // 1970-01-05 is Monday. Sunday 01-04 and Monday 01-05 are different weeks.
        let items = vec![it("sun", 3 * DAY + 10), it("mon", 4 * DAY + 10)];
        assert!(to_delete(&items, 5 * DAY).is_empty());
    }

    #[test]
    fn fingerprint_stable_and_sensitive() {
        let a = vec![(PathBuf::from("a"), b"1".to_vec()), (PathBuf::from("b"), b"2".to_vec())];
        let b = vec![a[1].clone(), a[0].clone()];
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert_eq!(fingerprint(&a).len(), 16);
        let c = vec![(PathBuf::from("a"), b"1".to_vec()), (PathBuf::from("b"), b"3".to_vec())];
        assert_ne!(fingerprint(&a), fingerprint(&c));
        let d = vec![(PathBuf::from("ab"), b"".to_vec())];
        let e = vec![(PathBuf::from("a"), b"b".to_vec())];
        assert_ne!(fingerprint(&d), fingerprint(&e));
    }
}
