//! Text hygiene: line endings and control characters.

/// Normalizes text before it is stored in a card: `\r\n` and lone `\r` become `\n`,
/// `\t` and `\n` stay, every other C0/C1 control char (ESC, backspace, DEL …) is dropped,
/// together with the rest of an ANSI escape sequence (`ESC [ … final`).
pub fn sanitize(s: &str) -> String {
    if !s.chars().any(|c| c.is_control()) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(c),
            '\x1b' => {
                if it.peek() == Some(&'[') {
                    it.next();
                    // parameters/intermediates 0x20..=0x3F, then one final byte 0x40..=0x7E
                    while let Some(&n) = it.peek() {
                        it.next();
                        if ('\x40'..='\x7e').contains(&n) {
                            break;
                        }
                    }
                }
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Same, for text that must stay on one line: line breaks and tabs become one space.
pub fn one_line(s: &str) -> String {
    sanitize(s).replace("\r\n", " ").replace(['\n', '\t'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings() {
        assert_eq!(sanitize("a\r\nb\rc\nd"), "a\nb\nc\nd");
    }

    #[test]
    fn controls_dropped() {
        assert_eq!(sanitize("x\x1b[31mred\x1b[0m\x08y\x7f\u{85}z"), "xredyz");
        assert_eq!(sanitize("a\tb"), "a\tb");
    }

    #[test]
    fn plain_and_unicode_untouched() {
        assert_eq!(sanitize("αβγδεζ → ok"), "αβγδεζ → ok");
    }

    #[test]
    fn one_line_flattens() {
        assert_eq!(one_line("a\r\nb\tc"), "a b c");
    }
}

/// Lines starting with `# ` or `## ` in user text become `### `, so they cannot collide
/// with the card's own `## Section` headings.
pub fn demote_headings(s: &str) -> String {
    if !s.lines().any(|l| l.starts_with("# ") || l.starts_with("## ")) {
        return s.to_string();
    }
    let mut out: Vec<String> = s
        .lines()
        .map(|l| match l.strip_prefix("## ").or_else(|| l.strip_prefix("# ")) {
            Some(rest) => format!("### {rest}"),
            None => l.to_string(),
        })
        .collect();
    if s.ends_with('\n') {
        out.push(String::new());
    }
    out.join("\n")
}
