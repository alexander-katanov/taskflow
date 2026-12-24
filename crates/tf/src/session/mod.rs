//! Sessions: interactive `claude` processes per project (the `main` one plus any number of named
//! extra ones, listed in `projects/<p>/sessions.json`), kept alive in a PTY by a small background
//! server (`tf server`, started on demand by the TUI, like a tmux server). The TUI attaches over a
//! unix socket, gets a snapshot of the screen, then the live output; closing the TUI or the terminal
//! tab leaves the session running. If the session's process is gone, the next attach starts
//! `claude --resume <id>` so the conversation continues.
//!
//! Wire format, both ways: `[type: u8][len: u32 BE][payload]`.
//!   client → server: A attach {project, name?, cols, rows} · I input bytes · R resize {cols, rows}
//!                    L list · T restart {project, name?} · K kill {project, name?} · M rename {project, from, to} · Q shut down
//!   server → client: S screen snapshot · O output bytes · X session exited · E error · K ok
//!                    L list (json: project, name, pid, clients, last_output epoch ms)
//! `name` defaults to `main`, so clients that don't know about extra sessions keep working.
//! Extra sessions are created by the client (`create_extra`) and started lazily on first attach;
//! their ids live in sessions.json, the main one's in the `main-session` file.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tf_core::store;

/// Lines of history the server (and the TUI's copy of the screen) keep per main session.
pub const SCROLLBACK: usize = 5000;
/// Name of the main session.
pub const MAIN: &str = "main";
/// Version of the client/server protocol. Bump it when the messages change; a client refuses to
/// talk to a server with another version (an old server keys sessions by project only, so every
/// session would open as main).
pub const PROTO: u32 = 2;
/// The server exits after this long with no sessions and no clients.
/// claude printed something within this long ago: it is probably mid-turn
pub const BUSY_MS: u64 = 3000;
const IDLE_EXIT: Duration = Duration::from_secs(120);

mod client;
mod known;
mod restart_cli;
mod server;
mod spawn;
mod state;
pub use client::*;
pub use known::*;
pub use restart_cli::{restart, restart_all};
pub use server::*;
pub use spawn::*;
pub use state::*;

// ---------- framing ----------

pub fn send(w: &mut impl Write, ty: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(ty);
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

pub fn recv(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    let mut p = vec![0u8; n];
    r.read_exact(&mut p)?;
    Ok((h[0], p))
}

#[cfg(test)]
mod folder_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_info_parses_new_and_old_replies() {
        let new = ServerInfo::parse(br#"{"proto":2,"build":"9.9.9 (x)","started":1000}"#).unwrap();
        assert_eq!((new.proto, new.build.as_deref(), new.started), (2, Some("9.9.9 (x)"), 1000));
        assert!(new.outdated());
        let me = format!(r#"{{"proto":2,"build":"{}","started":0}}"#, env!("TF_VERSION"));
        assert!(!ServerInfo::parse(me.as_bytes()).unwrap().outdated());
        let old = ServerInfo::parse(b"2").unwrap();
        assert_eq!((old.proto, old.build.clone()), (2, None));
        assert!(old.outdated());
        assert!(old.older_message().starts_with("tf server is older than tf"));
    }

    #[test]
    fn snapshot_carries_history() {
        let mut server = vt100::Parser::new(5, 20, SCROLLBACK);
        for i in 0..30 {
            server.process(format!("line {i}\r\n").as_bytes());
        }
        let snap = snapshot(&mut server);
        assert_eq!(server.screen().scrollback(), 0);
        let mut client = vt100::Parser::new(5, 20, SCROLLBACK);
        client.process(&snap);
        assert_eq!(client.screen().contents(), server.screen().contents());
        client.set_scrollback(usize::MAX);
        let max = client.screen().scrollback();
        assert!(max >= 25, "history kept: {max}");
        assert!(client.screen().contents().starts_with("line 0\n"), "{:?}", client.screen().contents());
    }

    #[test]
    fn scrollback_is_capped() {
        let mut p = vt100::Parser::new(5, 20, SCROLLBACK);
        for i in 0..SCROLLBACK + 500 {
            p.process(format!("l{i}\r\n").as_bytes());
        }
        p.set_scrollback(usize::MAX);
        assert_eq!(p.screen().scrollback(), SCROLLBACK);
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-sess-{}", new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d.join("sessions.json")
    }

    fn names(p: &Path) -> Vec<String> {
        read_extras(p).unwrap().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn create_named_and_auto() {
        let p = tmp();
        assert!(read_extras(&p).unwrap().is_empty());
        assert_eq!(create_in(&p, Some("  research "), None, "", &[]).unwrap(), "research");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 2");
        assert_eq!(create_in(&p, Some(""), None, "", &[]).unwrap(), "session 3");
        assert_eq!(names(&p), ["research", "session 2", "session 3"]);
        let l = read_extras(&p).unwrap();
        assert!(l.iter().all(|e| e.id.len() == 36));
        assert_ne!(l[0].id, l[1].id);
    }

    #[test]
    fn auto_name_takes_smallest_free() {
        let p = tmp();
        for _ in 0..3 {
            create_in(&p, None, None, "", &[]).unwrap();
        }
        close_in(&p, "session 3").unwrap();
        close_in(&p, "session 2").unwrap();
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 2");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 3");
        assert_eq!(create_in(&p, None, None, "", &[]).unwrap(), "session 5");
    }

    #[test]
    fn invalid_and_duplicate_names() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        assert!(create_in(&p, Some("a"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("A"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("main"), None, "", &[]).is_err());
        assert!(create_in(&p, Some(" Main "), None, "", &[]).is_err());
        assert!(create_in(&p, Some("term:foo"), None, "", &[]).is_err());
        assert!(create_in(&p, Some(&"x".repeat(41)), None, "", &[]).is_err());
        assert!(create_in(&p, Some(&"x".repeat(40)), None, "", &[]).is_ok());
        assert!(create_in(&p, Some("a\u{7}b"), None, "", &[]).is_err());
        assert!(create_in(&p, Some("a\nb"), None, "", &[]).is_err());
        assert_eq!(names(&p).len(), 2);
    }

    #[test]
    fn rename_rules() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        let id = read_extras(&p).unwrap()[0].id.clone();
        rename_in(&p, "a", "c").unwrap();
        assert_eq!(names(&p), ["c", "b"]);
        assert_eq!(read_extras(&p).unwrap()[0].id, id, "id stays");
        assert!(rename_in(&p, "c", "b").is_err());
        assert!(rename_in(&p, "c", "main").is_err());
        assert!(rename_in(&p, "c", " ").is_err());
        assert!(rename_in(&p, "nope", "x").is_err());
        assert!(rename_in(&p, "main", "x").unwrap_err().to_string().contains("can't be renamed"));
        rename_in(&p, "c", "C").unwrap();
        assert_eq!(names(&p), ["C", "b"]);
    }

    #[test]
    fn close_rules() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        close_in(&p, "a").unwrap();
        assert_eq!(names(&p), ["b"]);
        assert!(close_in(&p, "a").is_err());
        assert!(close_in(&p, "main").unwrap_err().to_string().contains("can't be closed"));
        assert_eq!(names(&p), ["b"]);
    }

    #[test]
    fn persistence_round_trip() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, None, None, "", &[]).unwrap();
        let before = read_extras(&p).unwrap();
        assert_eq!(read_extras(&p).unwrap(), before);
        let text = fs::read_to_string(&p).unwrap();
        assert!(text.trim_start().starts_with('['));
        let v = parse_extras(&text).unwrap();
        assert_eq!(v, before);
    }

    const ID1: &str = "11111111-1111-4111-8111-111111111111";
    const ID2: &str = "22222222-2222-4222-8222-222222222222";
    const ID3: &str = "33333333-3333-4333-8333-333333333333";

    /// A fake config dir with transcripts; returns its base.
    fn fake_base() -> PathBuf {
        let b = std::env::temp_dir().join(format!("tf-cfg-{}", new_uuid()));
        let w = |dir: &str, id: &str, body: &str| {
            let d = b.join("projects").join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(format!("{id}.jsonl")), body).unwrap();
        };
        w("-tmp-proj", ID1, "{\"type\":\"summary\"}\n{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"message\":{\"role\":\"user\",\"content\":\"  hello\\n  world \"}}\n");
        w("-tmp-proj", ID2, "{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"isMeta\":true,\"message\":{\"content\":\"meta\"}}\n{\"type\":\"user\",\"cwd\":\"/tmp/proj\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"second\"}]}}\n");
        w("-other-dir", ID3, "{\"type\":\"user\",\"cwd\":\"/other/dir\",\"message\":{\"content\":\"elsewhere\"}}\n");
        b
    }

    #[test]
    fn uuid_check() {
        assert!(is_uuid(ID1));
        assert!(is_uuid("0123abcd-0123-4abc-8abc-0123456789ab"));
        assert!(!is_uuid("nope"));
        assert!(!is_uuid(&ID1.replace('-', "")));
        assert!(!is_uuid("1111111g-1111-4111-8111-111111111111"));
        assert!(!is_uuid(""));
    }

    #[test]
    fn find_transcript_and_cwd_on_fake_dir() {
        let b = vec![fake_base()];
        let t = find_transcript_in(&b, ID3).unwrap();
        assert!(t.ends_with("-other-dir/33333333-3333-4333-8333-333333333333.jsonl"));
        assert_eq!(transcript_cwd(&t), Some(PathBuf::from("/other/dir")));
        assert_eq!(transcript_cwd(&find_transcript_in(&b, ID1).unwrap()), Some(PathBuf::from("/tmp/proj")));
        assert!(find_transcript_in(&b, "44444444-4444-4444-8444-444444444444").is_none());
        assert!(find_transcript_in(&b, "../../etc/passwd").is_none());
        assert!(find_transcript_in(&[], ID1).is_none());
        assert_eq!(transcript_cwd(Path::new("/no/such/file")), None);
    }

    #[test]
    fn recent_conversations_of_a_folder() {
        let b = vec![fake_base()];
        let recent_in = |b: &[PathBuf], f: &Path| recent_in(b, &[f.to_path_buf()]);
        let r = recent_in(&b, Path::new("/tmp/proj"));
        let mut ids: Vec<&str> = r.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, [ID1, ID2]);
        assert_eq!(r.iter().find(|c| c.id == ID1).unwrap().title, "hello world");
        assert_eq!(r.iter().find(|c| c.id == ID2).unwrap().title, "second");
        assert!(r.iter().all(|c| c.mtime > 0));
        assert!(recent_in(&b, Path::new("/nothing/here")).is_empty());
        let o = recent_in(&b, Path::new("/other/dir"));
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].id, ID3);
    }

    #[test]
    fn adopt_existing_id_as_extra() {
        let b = vec![fake_base()];
        let p = tmp();
        assert_eq!(create_in(&p, Some("old"), Some(ID1), "", &b).unwrap(), "old");
        let l = read_extras(&p).unwrap();
        assert_eq!(l, [Extra { name: "old".into(), id: ID1.into(), ids: vec![] }]);
        // an id from another folder is fine, case does not matter
        create_in(&p, None, Some(&ID3.to_uppercase()), "", &b).unwrap();
        assert_eq!(read_extras(&p).unwrap()[1].id, ID3);
    }

    #[test]
    fn adopt_rejects_duplicates_unknown_and_bad_ids() {
        let b = vec![fake_base()];
        let p = tmp();
        create_in(&p, Some("a"), Some(ID1), "", &b).unwrap();
        let e = create_in(&p, Some("b"), Some(ID1), "", &b).unwrap_err().to_string();
        assert!(e.contains("already open as session 'a'"), "{e}");
        let e = create_in(&p, Some("b"), Some(ID2), ID2, &b).unwrap_err().to_string();
        assert!(e.contains("already the main"), "{e}");
        let e = create_in(&p, Some("b"), Some("44444444-4444-4444-8444-444444444444"), "", &b).unwrap_err().to_string();
        assert!(e.contains("no such conversation"), "{e}");
        assert!(create_in(&p, Some("b"), Some("not-a-uuid"), "", &b).is_err());
        assert!(create_in(&p, Some("b"), Some("../x"), "", &b).is_err());
        // name rules still apply, and a failed add changes nothing
        assert!(create_in(&p, Some("a"), Some(ID2), "", &b).is_err());
        assert!(create_in(&p, Some("main"), Some(ID2), "", &b).is_err());
        assert!(create_in(&p, Some(&"x".repeat(41)), Some(ID2), "", &b).is_err());
        assert_eq!(names(&p), ["a"]);
        // empty resume means a new session
        create_in(&p, Some("n"), Some("  "), "", &b).unwrap();
        assert!(read_extras(&p).unwrap()[1].id.len() == 36);
    }

    #[test]
    fn adopt_main_keeps_old_id() {
        let b = vec![fake_base()];
        let p = tmp();
        let idf = p.with_file_name("main-session");
        fs::write(&idf, format!("{ID1}\n")).unwrap();
        assert_eq!(adopt_main_in(&idf, &p, ID3, &b).unwrap(), Some("main (old)".to_string()));
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID3);
        assert_eq!(read_extras(&p).unwrap(), [Extra { name: "main (old)".into(), id: ID1.into(), ids: vec![] }]);
        // same id again: it is main now; an extra's id: refused; nothing changes
        assert!(adopt_main_in(&idf, &p, ID3, &b).is_err());
        assert!(adopt_main_in(&idf, &p, ID1, &b).is_err());
        assert!(adopt_main_in(&idf, &p, "44444444-4444-4444-8444-444444444444", &b).is_err());
        assert!(adopt_main_in(&idf, &p, "junk", &b).is_err());
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID3);
        assert_eq!(names(&p), ["main (old)"]);
        // a second swap needs a free name
        assert_eq!(adopt_main_in(&idf, &p, ID2, &b).unwrap(), Some("main (old 2)".to_string()));
    }

    #[test]
    fn adopt_main_without_old_transcript() {
        let b = vec![fake_base()];
        let p = tmp();
        let idf = p.with_file_name("main-session");
        // no old id, or an old id with no transcript: nothing to keep
        assert_eq!(adopt_main_in(&idf, &p, ID1, &b).unwrap(), None);
        fs::write(&idf, "99999999-9999-4999-8999-999999999999\n").unwrap();
        assert_eq!(adopt_main_in(&idf, &p, ID2, &b).unwrap(), None);
        assert_eq!(fs::read_to_string(&idf).unwrap().trim(), ID2);
        assert!(read_extras(&p).unwrap().is_empty());
    }

    #[test]
    fn extras_get_their_own_ids() {
        let p = tmp();
        create_in(&p, Some("a"), None, "", &[]).unwrap();
        create_in(&p, Some("b"), None, "", &[]).unwrap();
        let l = read_extras(&p).unwrap();
        assert_ne!(l[0].id, l[1].id);
        assert!(l.iter().all(|e| e.id.len() == 36));
    }

    #[test]
    fn attach_name_is_kept() {
        assert_eq!(name_of(&json!({"name": "session 2"})), "session 2");
        assert_eq!(name_of(&json!({"project": "x"})), MAIN);
    }

    fn tdir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tf-term-{}", new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn terminal_create_rename_close() {
        let d = tdir();
        let reg = d.join("terminals.json");
        let sub = d.join("scripts");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(create_term_in(&reg, Some(" zsh "), None, &d).unwrap(), "zsh");
        assert_eq!(create_term_in(&reg, None, Some(sub.to_str().unwrap()), &d).unwrap(), "term 1");
        assert_eq!(create_term_in(&reg, Some("  "), None, &d).unwrap(), "term 2", "blank name = auto");
        let l = read_terminals(&reg).unwrap();
        assert_eq!((l[0].dir.clone(), l[1].dir.clone()), (d.clone(), sub.clone()));
        assert!(create_term_in(&reg, Some("ZSH"), None, &d).is_err(), "duplicate");
        assert!(create_term_in(&reg, Some(""), Some("/no/such/dir"), &d).is_err(), "not a dir");
        assert!(create_term_in(&reg, Some("x\ny"), None, &d).is_err());
        assert!(create_term_in(&reg, Some(&"a".repeat(41)), None, &d).is_err());
        rename_term_in(&reg, "zsh", "ssh box").unwrap();
        assert!(rename_term_in(&reg, "ssh box", "term 1").is_err());
        assert!(rename_term_in(&reg, "nope", "z").is_err());
        forget_terminal(&reg, "ssh box").unwrap();
        forget_terminal(&reg, "ssh box").unwrap();
        let l = read_terminals(&reg).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].name, "term 1");
        assert_eq!(term_key("a"), "term:a");
    }

    /// reads the session's screen until `pred` or ~5 s
    fn wait_screen(s: &Arc<Mutex<Session>>, pred: impl Fn(&str) -> bool) -> bool {
        for _ in 0..100 {
            if pred(&s.lock().unwrap().parser.screen().contents()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn terminal_runs_shell_in_folder_and_self_exit_deletes_record() {
        let _env = crate::test_env::home_lock();
        let d = tdir();
        let reg = d.join("terminals.json");
        create_term_in(&reg, Some("t"), None, &d).unwrap();
        create_term_in(&reg, Some("keep"), None, &d).unwrap();
        std::env::set_var("SHELL", "/bin/sh");
        assert_eq!(shell(), "/bin/sh");
        let sessions: Sessions = Arc::default();
        let mk = |name: &str| {
            let s = Arc::new(Mutex::new(spawn("p", &term_key(name), &shell(), vec!["-l".into()], &d, Some(reg.clone()), 80, 24).unwrap()));
            sessions.lock().unwrap().insert(("p".into(), term_key(name)), s.clone());
            let (se, s2) = (sessions.clone(), s.clone());
            std::thread::spawn(move || pump(se, s2));
            s
        };
        let s = mk("t");
        s.lock().unwrap().master.write_all(b"echo cwd=$(pwd) as=${TF_AS-unset} proj=$TF_PROJECT\n").unwrap();
        let want = format!("cwd={} as=unset proj=p", d.display());
        assert!(wait_screen(&s, |c| c.contains(&want)), "{}", s.lock().unwrap().parser.screen().contents());
        // terminals are flagged for the list, sessions are not
        assert!(s.lock().unwrap().terminals.is_some());
        // exit by itself: record goes, entry goes
        s.lock().unwrap().master.write_all(b"exit\n").unwrap();
        for _ in 0..100 {
            if sessions.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sessions.lock().unwrap().is_empty());
        assert_eq!(read_terminals(&reg).unwrap().iter().map(|t| t.name.clone()).collect::<Vec<_>>(), vec!["keep"]);
        // stopped by the server (as shutdown/kill/restart do): record stays
        let k = mk("keep");
        let pid = {
            let mut g = k.lock().unwrap();
            g.stop_requested = true;
            g.child.id()
        };
        unsafe { libc::kill(pid as i32, libc::SIGHUP) };
        for _ in 0..100 {
            if sessions.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(sessions.lock().unwrap().is_empty());
        assert_eq!(read_terminals(&reg).unwrap().len(), 1, "stopped by server keeps the record");
    }

    #[test]
    fn old_server_is_detected() {
        // a server that closes the connection on the unknown 'V' message, like a pre-T-24 one
        let dir = std::env::temp_dir().join(format!("tf-old-{}", new_uuid()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s.sock");
        let l = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                // read the message first: closing before it arrives breaks the client's send
                let _ = recv(&mut c);
            }
        });
        let mut c = UnixStream::connect(&sock).unwrap();
        send(&mut c, b'V', b"").unwrap();
        assert!(recv(&mut c).is_err());
    }
}
