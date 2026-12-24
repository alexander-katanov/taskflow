//! Flat frontmatter: `key: value` lines between `---`.
//! Unknown keys and comments are preserved; nested blocks
//! (indented lines such as `delivery:` in PROJECT.md) are left untouched.

#[derive(Debug, Clone, Default)]
pub struct Front {
    lines: Vec<String>,
}

fn split_comment(rest: &str) -> (&str, &str) {
    // rest is everything after "key:"; returns (value, comment_with_leading_space)
    let t = rest.trim_start();
    if t.starts_with('"') {
        // quoted value: find the closing, unescaped quote
        let b = t.as_bytes();
        let mut i = 1;
        while i < b.len() {
            if b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == b'"' {
                let off = rest.len() - t.len();
                return (&rest[..off + i + 1], &rest[off + i + 1..]);
            }
            i += 1;
        }
        return (rest, "");
    }
    match rest.find(" #") {
        Some(mut p) => {
            // keep the original padding before the comment
            while p > 0 && rest.as_bytes()[p - 1] == b' ' {
                p -= 1;
            }
            (&rest[..p], &rest[p..])
        }
        None => (rest, ""),
    }
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut it = inner.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some('n') => out.push('\n'),
                    Some(o) => out.push(o),
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        v.to_string()
    }
}

fn parse_list(v: Option<String>) -> Vec<String> {
    match v {
        None => vec![],
        Some(v) => {
            let v = v.trim().trim_start_matches('[').trim_end_matches(']');
            v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        }
    }
}

/// Value in a form that is safe to write into a frontmatter line.
pub fn quote_if_needed(v: &str) -> String {
    let needs = v.contains('#')
        || v.contains(':')
        || v.contains('"')
        || v.starts_with('[')
        || v.starts_with(' ')
        || v.ends_with(' ')
        || v.contains('\n');
    if needs {
        let esc = v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        format!("\"{esc}\"")
    } else {
        v.to_string()
    }
}

impl Front {
    pub fn from_lines(lines: Vec<String>) -> Self {
        Front { lines }
    }
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    fn find(&self, key: &str) -> Option<usize> {
        let pfx = format!("{key}:");
        self.lines.iter().position(|l| l.starts_with(&pfx))
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let i = self.find(key)?;
        let rest = &self.lines[i][key.len() + 1..];
        let (v, _) = split_comment(rest);
        let v = unquote(v);
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    }

    pub fn get_list(&self, key: &str) -> Vec<String> {
        parse_list(self.get(key))
    }

    /// Value from a one-level nested block:
    /// ```text
    /// delivery:
    ///   after_accept: [deploy]
    /// ```
    pub fn get_nested(&self, block: &str, key: &str) -> Option<String> {
        let start = self.find(block)?;
        let pfx = format!("{key}:");
        for l in &self.lines[start + 1..] {
            if !l.starts_with(' ') && !l.starts_with('\t') {
                break;
            }
            let t = l.trim_start();
            if let Some(rest) = t.strip_prefix(&pfx) {
                let (v, _) = split_comment(rest);
                let v = unquote(v);
                return if v.is_empty() { None } else { Some(v) };
            }
        }
        None
    }

    pub fn get_nested_list(&self, block: &str, key: &str) -> Vec<String> {
        parse_list(self.get_nested(block, key))
    }

    /// Writes the value verbatim (caller is responsible for quoting).
    pub fn set_raw(&mut self, key: &str, raw: &str) {
        match self.find(key) {
            Some(i) => {
                let rest = self.lines[i][key.len() + 1..].to_string();
                let (_, comment) = split_comment(&rest);
                let sep = if raw.is_empty() { "" } else { " " };
                self.lines[i] = format!("{key}:{sep}{raw}{comment}");
            }
            None => {
                let sep = if raw.is_empty() { "" } else { " " };
                self.lines.push(format!("{key}:{sep}{raw}"));
            }
        }
    }

    pub fn set(&mut self, key: &str, val: &str) {
        let val = &crate::text::one_line(val);
        self.set_raw(key, &quote_if_needed(val));
    }

    /// Drops a one-line key; nothing happens when it is absent.
    pub fn remove(&mut self, key: &str) {
        if let Some(i) = self.find(key) {
            self.lines.remove(i);
        }
    }

    /// The line of `key` inside `block`, and the line after the block's last one.
    fn find_nested(&self, block: &str, key: &str) -> Option<(Option<usize>, usize)> {
        let start = self.find(block)?;
        let pfx = format!("{key}:");
        let end = self.lines[start + 1..]
            .iter()
            .position(|l| !l.starts_with(' ') && !l.starts_with('\t'))
            .map_or(self.lines.len(), |n| start + 1 + n);
        let at = (start + 1..end).find(|i| self.lines[*i].trim_start().starts_with(&pfx));
        Some((at, end))
    }

    /// Writes `key` of a nested block verbatim, adding the line or the block when missing.
    pub fn set_nested(&mut self, block: &str, key: &str, raw: &str) {
        match self.find_nested(block, key) {
            Some((Some(i), _)) => {
                let line = self.lines[i].clone();
                let indent = &line[..line.len() - line.trim_start().len()];
                let (_, comment) = split_comment(&line.trim_start()[key.len() + 1..]);
                self.lines[i] = format!("{indent}{key}: {raw}{comment}");
            }
            Some((None, end)) => self.lines.insert(end, format!("  {key}: {raw}")),
            None => {
                self.lines.push(format!("{block}:"));
                self.lines.push(format!("  {key}: {raw}"));
            }
        }
    }

    pub fn remove_nested(&mut self, block: &str, key: &str) {
        while let Some((Some(i), _)) = self.find_nested(block, key) {
            self.lines.remove(i);
        }
    }

    pub fn set_list(&mut self, key: &str, vals: &[String]) {
        self.set_raw(key, &format!("[{}]", vals.join(", ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn f(s: &str) -> Front {
        Front::from_lines(s.lines().map(String::from).collect())
    }

    #[test]
    fn get_set_keeps_comment() {
        let mut fr = f("id: T-1\nstatus: todo   # backlog | todo\nblocked_by: [T-2, T-3]\nrisk:\n");
        assert_eq!(fr.get("status").as_deref(), Some("todo"));
        assert_eq!(fr.get_list("blocked_by"), vec!["T-2", "T-3"]);
        assert_eq!(fr.get("risk"), None);
        fr.set("status", "review");
        assert_eq!(fr.lines()[1], "status: review   # backlog | todo");
        fr.set("risk", "low");
        assert_eq!(fr.get("risk").as_deref(), Some("low"));
    }

    #[test]
    fn nested_block() {
        let fr = f("name: x\ndelivery:\n  before_review: [open-pr]\n  after_accept:  [deploy, notify]  # c\nmax_leads: 2\n");
        assert_eq!(fr.get_nested_list("delivery", "before_review"), vec!["open-pr"]);
        assert_eq!(fr.get_nested_list("delivery", "after_accept"), vec!["deploy", "notify"]);
        assert_eq!(fr.get_nested("delivery", "max_leads"), None);
        assert_eq!(fr.get("max_leads").as_deref(), Some("2"));
    }

    #[test]
    fn quoted_title_with_hash() {
        let mut fr = f("title: x\n");
        fr.set("title", "Fix #12: \"bug\"");
        assert_eq!(fr.get("title").as_deref(), Some("Fix #12: \"bug\""));
        fr.set("title", "plain");
        assert_eq!(fr.lines()[0], "title: plain");
    }
}
