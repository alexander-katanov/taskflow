//! `tf session restart`: says what a restart costs before it happens (asks once in a terminal) and
//! what it cut or stopped afterwards. States and words are those of `tf restart` and the TUI.

use super::*;
use crate::restart::{active, cut_text, losses_text, running_text, stopped_text, Active, Consent};
use std::io::IsTerminal;

/// What a restart does to the outside world; faked in tests.
trait Host {
    /// someone is there to answer a question
    fn terminal(&self) -> bool;
    /// the line about a server from another build, None when it is up to date
    fn outdated(&self) -> Option<String>;
    fn live(&self) -> Vec<LiveSession>;
    fn live_terminals(&self) -> Vec<LiveSession>;
    fn activity(&self, s: &LiveSession) -> Activity;
    /// prints the question; true on yes
    fn ask(&mut self, question: &str) -> Result<bool>;
    /// restarts one session; returns the new pid
    fn restart(&mut self, project: &str, key: &str) -> Result<u32>;
    fn restart_server(&mut self) -> Result<()>;
    fn out(&mut self, line: String);
    fn err(&mut self, line: String);
}

struct Real;
impl Host for Real {
    fn terminal(&self) -> bool {
        std::io::stdin().is_terminal()
    }
    fn outdated(&self) -> Option<String> {
        outdated_server().map(|i| i.older_message())
    }
    fn live(&self) -> Vec<LiveSession> {
        live()
    }
    fn live_terminals(&self) -> Vec<LiveSession> {
        live_terminals()
    }
    fn activity(&self, s: &LiveSession) -> Activity {
        s.activity()
    }
    fn ask(&mut self, question: &str) -> Result<bool> {
        eprint!("{question}");
        let mut a = String::new();
        std::io::stdin().read_line(&mut a)?;
        Ok(matches!(a.trim(), "y" | "Y" | "yes"))
    }
    fn restart(&mut self, project: &str, key: &str) -> Result<u32> {
        restart_request(project, key)
    }
    fn restart_server(&mut self) -> Result<()> {
        restart_server()
    }
    fn out(&mut self, line: String) {
        println!("{line}");
    }
    fn err(&mut self, line: String) {
        eprintln!("{line}");
    }
}

/// Restarts a running session: the conversation continues (`--resume`), name and place stay.
pub fn restart(project: &str, name: &str) -> Result<()> {
    restart_one(&mut Real, project, name)
}

/// Restarts every running session (`tf session restart --all`).
pub fn restart_all() -> Result<()> {
    restart_every(&mut Real)
}

fn states(h: &dyn Host, sessions: &[LiveSession]) -> Active {
    active(sessions, &|s| h.activity(s))
}

/// The one session of that name (none when it isn't running).
fn only(h: &dyn Host, project: &str, name: &str) -> Vec<LiveSession> {
    h.live().into_iter().filter(|s| s.project == project && s.name == name).collect()
}

/// What was lost, after the restarts.
fn report(h: &mut dyn Host, lost: &Active) {
    if !lost.busy.is_empty() {
        h.out(cut_text(&lost.busy));
    }
    if !lost.background.is_empty() {
        h.out(stopped_text(&lost.background));
    }
}

/// Without a terminal nobody is asked: everything may be cut, as before. In one, asks once if
/// there is something to lose. None: the user said no.
fn consent(h: &mut dyn Host, what: &str, now: Active) -> Result<Option<Consent>> {
    if !h.terminal() {
        return Ok(Some(Consent { force: true, ..Default::default() }));
    }
    if !now.is_empty() && !h.ask(&format!("{what}{} [y/N] ", losses_text(&now)))? {
        h.out("nothing restarted".into());
        return Ok(None);
    }
    Ok(Some(Consent { accepted: now, ..Default::default() }))
}

/// A server from another build is restarted instead of the sessions (that stops all of them).
/// True: there was one, and nothing is left to do.
fn older_server(h: &mut dyn Host) -> Result<bool> {
    let Some(message) = h.outdated() else { return Ok(false) };
    let now = states(h, &h.live());
    let q = format!("{message}: restart it now? Running sessions stop and resume on the next open.{} [y/N] ", losses_text(&now));
    if !h.terminal() {
        h.err(format!("{q}\n(not a terminal: `tf session shutdown` restarts it)"));
        return Ok(true);
    }
    if !h.ask(&q)? {
        return Ok(true);
    }
    let after = states(h, &h.live());
    let refused = Consent { accepted: now, ..Default::default() }.refused(&after);
    if !refused.is_empty() {
        bail!("tf server not restarted, sessions changed since the question: {}", running_text(&refused));
    }
    let terminals = h.live_terminals().len();
    h.restart_server()?;
    h.out("tf server restarted; sessions resume on the next open".into());
    if terminals > 0 {
        h.out(format!("{terminals} terminal(s) stopped too (they stay listed; open one to start a fresh shell)"));
    }
    report(h, &after);
    Ok(true)
}

/// Restarts one session unless it got worse than `consent` covers; adds what that cost to `lost`.
/// Ok(None): left alone (and said so).
fn restart_checked(h: &mut dyn Host, consent: &Consent, project: &str, key: &str, lost: &mut Active) -> Result<Option<u32>> {
    // terminals run no claude: the list has no state for them
    let now = states(h, &only(h, project, key));
    let refused = consent.refused(&now);
    if !refused.is_empty() {
        h.err(format!("not restarted, changed since the question: {}", running_text(&refused)));
        return Ok(None);
    }
    let pid = h.restart(project, key)?;
    lost.busy.extend(now.busy);
    lost.background.extend(now.background);
    Ok(Some(pid))
}

fn restart_one(h: &mut dyn Host, project: &str, name: &str) -> Result<()> {
    if older_server(h)? {
        return Ok(());
    }
    let now = states(h, &only(h, project, name));
    let Some(consent) = consent(h, &format!("Restart {project}/{name}?"), now)? else { return Ok(()) };
    let mut lost = Active::default();
    let Some(pid) = restart_checked(h, &consent, project, name, &mut lost)? else { bail!("1 session(s) not restarted") };
    h.out(format!("{project}/{name}: restarted (pid {pid}), the conversation resumes"));
    report(h, &lost);
    Ok(())
}

fn restart_every(h: &mut dyn Host) -> Result<()> {
    if older_server(h)? {
        return Ok(());
    }
    let v = h.live();
    let terms = h.live_terminals();
    if v.is_empty() && terms.is_empty() {
        h.out("no sessions running".into());
        return Ok(());
    }
    let now = states(h, &v);
    let Some(consent) = consent(h, "Restart all running sessions?", now)? else { return Ok(()) };
    let mut failed = 0;
    let mut lost = Active::default();
    let all = v
        .into_iter()
        .map(|s| (s.project, s.name.clone(), s.name, ""))
        .chain(terms.into_iter().map(|s| (s.project, term_key(&s.name), s.name, "terminal ")));
    for (project, key, shown, kind) in all {
        match restart_checked(h, &consent, &project, &key, &mut lost) {
            Ok(Some(pid)) => h.out(format!("{project}/{kind}{shown}: restarted (pid {pid})")),
            Ok(None) => failed += 1,
            Err(e) => {
                failed += 1;
                h.err(format!("{project}/{kind}{shown}: {e:#}"));
            }
        }
    }
    report(h, &lost);
    if failed > 0 {
        bail!("{failed} session(s) not restarted");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use Activity::{Background, Busy, Free};

    #[derive(Default)]
    struct Fake {
        terminal: bool,
        outdated: bool,
        yes: bool,
        names: Vec<&'static str>,
        terms: Vec<&'static str>,
        /// states of a session, one per read; the last one stays
        states: RefCell<HashMap<&'static str, VecDeque<Activity>>>,
        asked: Vec<String>,
        restarted: Vec<String>,
        server_restarts: usize,
        said: Vec<String>,
    }

    fn session(name: &str) -> LiveSession {
        LiveSession { project: "p".into(), name: name.into(), pid: 1, clients: 0, last_output: 0 }
    }

    impl Host for Fake {
        fn terminal(&self) -> bool {
            self.terminal
        }
        fn outdated(&self) -> Option<String> {
            self.outdated.then(|| "tf server is older than tf".into())
        }
        fn live(&self) -> Vec<LiveSession> {
            self.names.iter().map(|n| session(n)).collect()
        }
        fn live_terminals(&self) -> Vec<LiveSession> {
            self.terms.iter().map(|n| session(n)).collect()
        }
        fn activity(&self, s: &LiveSession) -> Activity {
            let mut all = self.states.borrow_mut();
            let Some(q) = all.get_mut(s.name.as_str()) else { return Free };
            if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                q[0]
            }
        }
        fn ask(&mut self, question: &str) -> Result<bool> {
            self.asked.push(question.into());
            Ok(self.yes)
        }
        fn restart(&mut self, _: &str, key: &str) -> Result<u32> {
            self.restarted.push(key.into());
            Ok(7)
        }
        fn restart_server(&mut self) -> Result<()> {
            self.server_restarts += 1;
            Ok(())
        }
        fn out(&mut self, line: String) {
            self.said.push(line);
        }
        fn err(&mut self, line: String) {
            self.said.push(line);
        }
    }

    fn fake(terminal: bool, states: &[(&'static str, &[Activity])]) -> Fake {
        Fake {
            terminal,
            yes: true,
            names: states.iter().map(|(n, _)| *n).collect(),
            states: RefCell::new(states.iter().map(|(n, s)| (*n, s.iter().copied().collect())).collect()),
            ..Default::default()
        }
    }

    #[test]
    fn one_question_names_the_kinds_apart() {
        let mut h = fake(true, &[("a", &[Busy]), ("b", &[Background]), ("c", &[Free])]);
        restart_every(&mut h).unwrap();
        assert_eq!(h.asked.len(), 1);
        let q = &h.asked[0];
        assert!(q.contains("cut: p/a.") && q.contains("start it again): p/b.") && !q.contains("p/c"), "{q}");
        assert_eq!(h.restarted, ["a", "b", "c"]);
        assert!(h.said.contains(&cut_text(&["p/a".into()])) && h.said.contains(&stopped_text(&["p/b".into()])), "{:?}", h.said);
    }

    #[test]
    fn nothing_to_lose_asks_nothing() {
        let mut h = fake(true, &[("a", &[Free])]);
        h.terms = vec!["t"];
        restart_every(&mut h).unwrap();
        restart_one(&mut h, "p", "a").unwrap();
        assert!(h.asked.is_empty());
        assert_eq!(h.restarted, ["a", &term_key("t"), "a"]);
    }

    #[test]
    fn no_means_nothing_is_restarted() {
        let mut h = fake(true, &[("a", &[Background]), ("c", &[Free])]);
        h.yes = false;
        restart_every(&mut h).unwrap();
        restart_one(&mut h, "p", "a").unwrap();
        assert!(h.restarted.is_empty());
        assert!(h.asked[1].contains("Restart p/a?") && !h.asked[1].contains("Busy"), "{}", h.asked[1]);
    }

    #[test]
    fn without_a_terminal_it_restarts_and_names_the_losses() {
        let mut h = fake(false, &[("a", &[Busy]), ("b", &[Background])]);
        restart_every(&mut h).unwrap();
        assert!(h.asked.is_empty());
        assert_eq!(h.restarted, ["a", "b"]);
        assert!(h.said.contains(&cut_text(&["p/a".into()])) && h.said.contains(&stopped_text(&["p/b".into()])), "{:?}", h.said);
    }

    #[test]
    fn a_session_that_got_worse_is_left_alone_and_the_others_restart() {
        // a: background → busy; b: free → background; c: busy → background (that was agreed to)
        let mut h = fake(true, &[("a", &[Background, Busy]), ("b", &[Free, Background]), ("c", &[Busy, Background])]);
        let e = restart_every(&mut h).unwrap_err().to_string();
        assert!(e.contains("2 session(s)"), "{e}");
        assert_eq!(h.restarted, ["c"]);
        assert!(h.said.iter().any(|l| l.ends_with("busy mid-turn: p/a")), "{:?}", h.said);
        assert!(h.said.iter().any(|l| l.ends_with("background command running in: p/b")), "{:?}", h.said);
        assert!(h.said.contains(&stopped_text(&["p/c".into()])), "{:?}", h.said);

        let mut h = fake(true, &[("a", &[Background, Busy])]);
        assert!(restart_one(&mut h, "p", "a").is_err());
        assert!(h.restarted.is_empty());
    }

    #[test]
    fn older_server_asks_once_with_the_losses() {
        let mut h = fake(true, &[("a", &[Busy]), ("b", &[Background])]);
        h.outdated = true;
        restart_one(&mut h, "p", "c").unwrap();
        assert_eq!((h.asked.len(), h.server_restarts, h.restarted.len()), (1, 1, 0));
        let q = &h.asked[0];
        assert!(q.contains("older than tf") && q.contains("cut: p/a.") && q.contains("again): p/b."), "{q}");
        assert!(h.said.contains(&stopped_text(&["p/b".into()])), "{:?}", h.said);
    }

    #[test]
    fn older_server_is_kept_without_a_terminal_or_after_a_change() {
        let mut h = fake(false, &[("a", &[Background])]);
        h.outdated = true;
        restart_every(&mut h).unwrap();
        assert_eq!(h.server_restarts, 0);
        assert!(h.said[0].contains("p/a") && h.said[0].contains("not a terminal"), "{:?}", h.said);

        let mut h = fake(true, &[("a", &[Free, Background])]);
        h.outdated = true;
        let e = restart_every(&mut h).unwrap_err().to_string();
        assert!(e.contains("p/a"), "{e}");
        assert_eq!(h.server_restarts, 0);
    }
}
