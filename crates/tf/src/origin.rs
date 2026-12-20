//! Who is filing a card: the session it was created in, recorded on every new card (`created_by`)
//! and named in History. Paths: tf main session (TF_AS=main, TF_SESSION), plain claude not started
//! by tf (claude gives its Bash children CLAUDE_CODE_SESSION_ID and CLAUDECODE=1), TUI, plain shell.
//! Lead runs are handled in main.rs (`lead_filing`).

pub struct Origin {
    /// `<project>/<name> · claude <id>`, `<project>/shell (ttys003)`, …: never empty
    pub created_by: String,
    /// History author when the caller gave no `--as`; None = keep the default (`you`)
    pub author: Option<String>,
}

fn nonempty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn with_id(project: &str, name: &str, id: Option<String>) -> String {
    match id {
        Some(id) => format!("{project}/{name} · claude {id}"),
        None => format!("{project}/{name}"),
    }
}

/// `env` reads environment variables, `cwd` is the working folder, `tty` the terminal name if any.
pub fn detect(project: &str, env: &dyn Fn(&str) -> Option<String>, cwd: Option<&std::path::Path>, tty: Option<&str>) -> Origin {
    let get = |k: &str| nonempty(env(k));
    let claude_id = get("CLAUDE_SESSION_ID").or_else(|| get("CLAUDE_CODE_SESSION_ID"));
    if get("TF_AS").as_deref() == Some("main") {
        if let Some(s) = get("TF_SESSION") {
            return Origin { created_by: with_id(project, &s, claude_id), author: Some(format!("main({s})")) };
        }
    }
    if let Some(id) = claude_id {
        let name = cwd
            .and_then(|c| c.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "claude".into());
        return Origin { created_by: with_id(project, &name, Some(id)), author: Some(format!("claude({name})")) };
    }
    match tty {
        Some(t) => Origin { created_by: format!("{project}/shell ({t})"), author: None },
        None => Origin { created_by: format!("{project}/shell"), author: None },
    }
}

/// The real thing: process environment, current folder, controlling terminal of stdin.
pub fn detect_here(project: &str) -> Origin {
    let tty = tty_name();
    detect(project, &|k| std::env::var(k).ok(), std::env::current_dir().ok().as_deref(), tty.as_deref())
}

fn tty_name() -> Option<String> {
    let p = unsafe { libc::ttyname(0) };
    if p.is_null() {
        return None;
    }
    let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().to_string();
    Some(s.trim_start_matches("/dev/").to_string())
}

/// A card made in the TUI (`N`): the session open/selected there, else `tui`.
pub fn tui(project: &str, session: Option<(&str, Option<String>)>) -> String {
    match session {
        Some((name, id)) => with_id(project, name, id),
        None => format!("{project}/tui"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn env<'a>(v: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| v.iter().find(|x| x.0 == k).map(|x| x.1.to_string())
    }

    #[test]
    fn tf_main_session() {
        let o = detect("p", &env(&[("TF_AS", "main"), ("TF_SESSION", "s"), ("CLAUDE_SESSION_ID", "x")]), None, None);
        assert_eq!(o.created_by, "p/s · claude x");
        assert_eq!(o.author.as_deref(), Some("main(s)"));
    }

    #[test]
    fn plain_claude_not_started_by_tf() {
        let o = detect("p", &env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "abc")]), Some(Path::new("/w/proj")), Some("ttys001"));
        assert_eq!(o.created_by, "p/proj · claude abc");
        assert_eq!(o.author.as_deref(), Some("claude(proj)"));
        let o = detect("p", &env(&[("CLAUDE_CODE_SESSION_ID", "abc")]), Some(Path::new("/")), None);
        assert_eq!(o.created_by, "p/claude · claude abc");
    }

    #[test]
    fn plain_shell() {
        let o = detect("p", &env(&[]), Some(Path::new("/w")), Some("ttys003"));
        assert_eq!(o.created_by, "p/shell (ttys003)");
        assert_eq!(o.author, None);
        assert_eq!(detect("p", &env(&[]), None, None).created_by, "p/shell");
    }

    #[test]
    fn tui_paths() {
        assert_eq!(tui("p", None), "p/tui");
        assert_eq!(tui("p", Some(("main", Some("id1".into())))), "p/main · claude id1");
        assert_eq!(tui("p", Some(("ideas", None))), "p/ideas");
    }
}
