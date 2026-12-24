//! Rules of changing a project's folder. Paths only: nothing here looks at the disk.
//!
//! `former_paths` in PROJECT.md lists the folders the project had before, so that what was begun
//! there (conversations) can be recognised. It never holds the current folder, nor a folder twice.

use crate::front::Front;
use std::path::{Path, PathBuf};

const FORMER: &str = "former_paths";

pub fn former_paths(front: &Front) -> Vec<PathBuf> {
    let Some(v) = front.get(FORMER) else { return vec![] };
    // written by tf as a JSON list; a list typed by hand (`[/a, /b]`) is read too
    serde_json::from_str::<Vec<String>>(&v).unwrap_or_else(|_| front.get_list(FORMER)).into_iter().map(PathBuf::from).collect()
}

pub fn set_former_paths(front: &mut Front, list: &[PathBuf]) {
    if list.is_empty() {
        front.remove(FORMER);
        return;
    }
    let v: Vec<String> = list.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    // `#` escaped: ` #` would start a comment in the front matter
    front.set_raw(FORMER, &serde_json::Value::from(v).to_string().replace('#', "\\u0023"));
}

/// The former folders after the project moved from `old` to `new`. `same` says whether two paths
/// are one folder.
pub fn former_after(former: &[PathBuf], old: Option<&Path>, new: &Path, same: &dyn Fn(&Path, &Path) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in former.iter().map(PathBuf::as_path).chain(old) {
        if !same(p, new) && !out.iter().any(|o| same(o, p)) {
            out.push(p.to_path_buf());
        }
    }
    out
}

/// Where something kept in `dir` belongs after the move: inside `old`, the same subfolder of `new`
/// if `is_dir` says it is there, else `new` itself. Outside `old`: unchanged (None).
pub fn follow(dir: &Path, old: &Path, new: &Path, is_dir: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let rest = dir.strip_prefix(old).ok()?;
    // the new folder lies inside the old one and `dir` is already in it: it stays
    if new.starts_with(old) && dir.starts_with(new) {
        return None;
    }
    let to = new.join(rest);
    Some(if !rest.as_os_str().is_empty() && is_dir(&to) { to } else { new.to_path_buf() })
}

/// The folder name claude keeps a working folder's data under (`<config dir>/projects/<this>`), as
/// claude makes it: from UTF-16 units, and a long one cut and told apart by a hash of the path.
pub fn claude_dir_name(folder: &Path) -> String {
    const MAX: usize = 200;
    let path = folder.to_string_lossy();
    let name: String =
        path.encode_utf16().map(|u| u8::try_from(u).ok().filter(u8::is_ascii_alphanumeric).map_or('-', char::from)).collect();
    if name.len() <= MAX {
        return name;
    }
    let hash = path.encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(i32::from(u)));
    let (mut n, mut digits) = (hash.unsigned_abs(), Vec::new());
    loop {
        digits.extend(char::from_digit(n % 36, 36));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    format!("{}-{}", &name[..MAX], digits.iter().rev().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn former_list_round_trip() {
        let mut f = Front::from_lines(vec!["name: x".into()]);
        let list = vec![p("/a b/c, d"), p("/e #f: \"g\"")];
        set_former_paths(&mut f, &list);
        assert_eq!(former_paths(&f), list);
        set_former_paths(&mut f, &[]);
        assert_eq!(f.lines(), ["name: x"]);
        let hand = Front::from_lines(vec!["former_paths: [/a, /b]".into()]);
        assert_eq!(former_paths(&hand), [p("/a"), p("/b")]);
    }

    #[test]
    fn former_never_holds_current_nor_repeats() {
        let same = |a: &Path, b: &Path| a == b;
        let step = |f: &[PathBuf], old: &str, new: &str| former_after(f, Some(&p(old)), &p(new), &same);
        let ab = step(&[], "/a", "/b");
        assert_eq!(ab, [p("/a")]);
        assert_eq!(step(&ab, "/b", "/a"), [p("/b")], "A -> B -> A");
        assert_eq!(step(&ab, "/b", "/c"), [p("/a"), p("/b")], "A -> B -> C");
    }

    #[test]
    fn follow_rules() {
        let is_dir = |d: &Path| d == p("/new/sub");
        let f = |d: &str| follow(&p(d), &p("/old"), &p("/new"), &is_dir);
        assert_eq!(f("/old"), Some(p("/new")));
        assert_eq!(f("/old/sub"), Some(p("/new/sub")));
        assert_eq!(f("/old/gone"), Some(p("/new")));
        assert_eq!(f("/oldish"), None);
        assert_eq!(follow(&p("/a/b/x"), &p("/a"), &p("/a/b"), &is_dir), None);
        assert_eq!(claude_dir_name(&p("/Users/x/my.app_1")), "-Users-x-my-app-1");
    }

    /// Names claude 2.1 itself made.
    #[test]
    fn claude_names_as_claude_does() {
        assert_eq!(claude_dir_name(&p("/tmp/uni_é.x y")), "-tmp-uni---x-y");
        assert_eq!(claude_dir_name(&p("/tmp/😀")), "-tmp---");
        let a = "a".repeat(120);
        let long = claude_dir_name(&p(&format!("/private/tmp/tfmem.2etSqv/{a}/{a}")));
        assert_eq!(long.len(), 207);
        assert!(long.starts_with("-private-tmp-tfmem-2etSqv-aaa") && long.ends_with("a-95y56d"), "{long}");
    }
}
