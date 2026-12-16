//! Card: frontmatter + markdown body with `## Name` sections.

use crate::front::Front;
use anyhow::{bail, Result};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Card {
    pub path: PathBuf,
    pub front: Front,
    pub body: String,
}

impl Card {
    pub fn parse(path: PathBuf, text: &str) -> Result<Card> {
        let text = &crate::text::sanitize(text);
        let mut lines = text.lines();
        if lines.next().map(str::trim_end) != Some("---") {
            bail!("{}: no frontmatter (first line must be ---)", path.display());
        }
        let mut fm = vec![];
        let mut closed = false;
        let mut consumed = 4; // "---\n"
        for l in lines.by_ref() {
            consumed += l.len() + 1;
            if l.trim_end() == "---" {
                closed = true;
                break;
            }
            fm.push(l.to_string());
        }
        if !closed {
            bail!("{}: frontmatter is not closed with ---", path.display());
        }
        let body = text.get(consumed.min(text.len())..).unwrap_or("").to_string();
        Ok(Card { path, front: Front::from_lines(fm), body })
    }

    pub fn render(&self) -> String {
        let mut s = String::from("---\n");
        for l in self.front.lines() {
            s.push_str(l);
            s.push('\n');
        }
        s.push_str("---\n");
        s.push_str(&self.body);
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s
    }

    pub fn id(&self) -> String {
        self.front.get("id").unwrap_or_default()
    }
    pub fn title(&self) -> String {
        self.front.get("title").unwrap_or_default()
    }
    pub fn status(&self) -> String {
        self.front.get("status").unwrap_or_default()
    }
    pub fn parent(&self) -> Option<String> {
        self.front.get("parent")
    }
    pub fn blocked_by(&self) -> Vec<String> {
        self.front.get_list("blocked_by")
    }

    /// Section line range: (heading line index, end index = first line of the next section).
    fn section_range(lines: &[&str], name: &str) -> Option<(usize, usize)> {
        let start = lines.iter().position(|l| is_heading(l, name))?;
        let end = lines[start + 1..]
            .iter()
            .position(|l| is_known_heading(l))
            .map(|p| start + 1 + p)
            .unwrap_or(lines.len());
        Some((start, end))
    }

    pub fn section(&self, name: &str) -> Option<String> {
        let lines: Vec<&str> = self.body.lines().collect();
        let (s, e) = Self::section_range(&lines, name)?;
        Some(lines[s + 1..e].join("\n").trim().to_string())
    }

    /// Appends a line to the end of a section (creates the section if missing).
    pub fn append(&mut self, name: &str, line: &str) {
        let line = &crate::text::demote_headings(&crate::text::sanitize(line));
        let lines: Vec<&str> = self.body.lines().collect();
        let mut out: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        match Self::section_range(&lines, name) {
            Some((s, e)) => {
                // after the last non-empty line of the section
                let mut at = e;
                while at > s + 1 && lines[at - 1].trim().is_empty() {
                    at -= 1;
                }
                out.insert(at, line.to_string());
                // keep a blank line before the next section
                if at + 1 < out.len() && is_known_heading(&out[at + 1]) {
                    out.insert(at + 1, String::new());
                }
            }
            None => {
                while out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
                if !out.is_empty() {
                    out.push(String::new());
                }
                out.push(format!("## {name}"));
                out.push(line.to_string());
            }
        }
        self.body = out.join("\n") + "\n";
    }

    /// Replaces the section content.
    pub fn set_section(&mut self, name: &str, content: &str) {
        let content = &crate::text::demote_headings(&crate::text::sanitize(content));
        let lines: Vec<&str> = self.body.lines().collect();
        let mut out: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        let content = content.trim_end();
        match Self::section_range(&lines, name) {
            Some((s, e)) => {
                let mut repl: Vec<String> = content.lines().map(String::from).collect();
                if e < lines.len() {
                    repl.push(String::new());
                }
                out.splice(s + 1..e, repl);
            }
            None => {
                while out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
                if !out.is_empty() {
                    out.push(String::new());
                }
                out.push(format!("## {name}"));
                out.extend(content.lines().map(String::from));
            }
        }
        self.body = out.join("\n") + "\n";
    }
}

/// The card's own sections. Any other `## X` line is text of the section before it.
pub const KNOWN_SECTIONS: &[&str] =
    &["Description", "Task", "Acceptance", "Plan", "Questions", "Decisions", "History", "Summary", "Result", "Review", "PR status", "Review feedback"];

fn is_known_heading(line: &str) -> bool {
    KNOWN_SECTIONS.iter().any(|n| is_heading(line, n))
}

/// `## Result   (worker)` counts as the heading "Result".
fn is_heading(line: &str, name: &str) -> bool {
    match line.strip_prefix("## ") {
        Some(rest) => {
            let rest = rest.trim_end();
            rest == name || rest.strip_prefix(name).is_some_and(|t| t.starts_with(' ') || t.starts_with('('))
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "---\nid: T-1\ntitle: X\nstatus: todo\n---\n\n## Description\ntext\n\n## History\n- a\n\n## Summary\n";

    #[test]
    fn roundtrip_and_sections() {
        let mut c = Card::parse("x".into(), T).unwrap();
        assert_eq!(c.render(), T);
        assert_eq!(c.section("Description").unwrap(), "text");
        c.append("History", "- b");
        assert_eq!(c.section("History").unwrap(), "- a\n- b");
        c.append("Summary", "finished");
        assert_eq!(c.section("Summary").unwrap(), "finished");
        c.append("Decisions", "- d");
        assert!(c.body.ends_with("## Summary\nfinished\n\n## Decisions\n- d\n"));
        c.set_section("Description", "new\ndescription");
        assert_eq!(c.section("Description").unwrap(), "new\ndescription");
        assert!(c.body.contains("description\n\n## History"));
    }

    #[test]
    fn unknown_headings_stay_in_their_section() {
        let t = "---\nid: T-1\n---\n\n## Description\n## Why\nbecause\n## What\nthis\n\n## History\n- a\n";
        let mut c = Card::parse("x".into(), t).unwrap();
        assert_eq!(c.section("Description").unwrap(), "## Why\nbecause\n## What\nthis");
        assert_eq!(c.section("History").unwrap(), "- a");
        c.append("Description", "more");
        assert_eq!(c.section("Description").unwrap(), "## Why\nbecause\n## What\nthis\nmore");
        assert_eq!(c.render().matches("## History").count(), 1);
    }

    #[test]
    fn user_headings_are_demoted_on_save() {
        let mut c = Card::parse("x".into(), T).unwrap();
        c.set_section("Description", "# Top\n## Why\nx\n## Plan\ny\n### keep");
        assert_eq!(c.section("Description").unwrap(), "### Top\n### Why\nx\n### Plan\ny\n### keep");
        assert!(c.section("Plan").is_none());
        assert_eq!(c.section("History").unwrap(), "- a");
        c.append("History", "## Plan");
        assert_eq!(c.section("History").unwrap(), "- a\n### Plan");
    }

    #[test]
    fn heading_with_note() {
        let c = Card::parse("x".into(), "---\nid: a\n---\n## Result   (worker)\nok\n").unwrap();
        assert_eq!(c.section("Result").unwrap(), "ok");
    }
}
