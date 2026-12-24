//! `tf trace` (readable summary of the timing trace) and `tf debug bundle` (one file to send).
use crate::adapters::age::{Age, RealAge};
use crate::adapters::exec::PrivateDir;
use crate::adapters::hub::{Hub, RealHub};
use crate::adapters::secrets::{RealSecrets, Secrets};
use crate::adapters::sha256::sha256_file;
use crate::adapters::{Procs, RealProcs};
use crate::backup::hub_login;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tf_core::store::home;
use tf_core::trace::{read_since, trace_dir, Rec};

/// "500ms", "90s", "30m", "2h", "1d" → milliseconds.
pub fn parse_duration(s: &str) -> Result<i64> {
    let s = s.trim();
    let (num, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1000)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3_600_000)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 86_400_000)
    } else {
        bail!("bad duration {s:?}: use 500ms, 30s, 15m, 2h or 1d");
    };
    let n: f64 = num.trim().parse().with_context(|| format!("bad duration {s:?}"))?;
    Ok((n * mult as f64) as i64)
}

fn label(r: &Rec) -> String {
    let mut s = r.op.clone();
    if let Some(t) = &r.task {
        s.push_str(&format!(" {t}"));
    }
    if let Some(p) = &r.repo {
        s.push_str(&format!(" [{p}]"));
    }
    if r.res != "ok" {
        s.push_str(&format!(" !{}", r.res));
    }
    s
}

/// Whole-process spans that last as long as a lead session: not "slow operations".
fn long_running(op: &str) -> bool {
    matches!(op, "run.total" | "delivery.after_accept")
}

fn tree(out: &mut String, recs: &[Rec], kids: &HashMap<&str, Vec<usize>>, i: usize, depth: usize, total: u64) {
    let r = &recs[i];
    let pct = (r.ms * 100).checked_div(total).map_or_else(|| "    ".into(), |p| format!("{p:>3}%"));
    out.push_str(&format!(
        "  {}{:<w$} {:>7} ms {pct}  ({})\n",
        "  ".repeat(depth),
        label(r),
        r.ms,
        r.proc_,
        w = 40usize.saturating_sub(depth * 2)
    ));
    if let Some(ks) = kids.get(r.id.as_str()) {
        let mut ks = ks.clone();
        ks.sort_by_key(|k| recs[*k].ts);
        for k in ks {
            tree(out, recs, kids, k, depth + 1, total);
        }
    }
}

pub fn render(recs: &[Rec], slow_ms: u64, op: Option<&str>) -> String {
    let mut out = String::new();
    let recs: Vec<Rec> = recs.to_vec();
    let sel: Vec<&Rec> = recs.iter().filter(|r| op.is_none_or(|o| r.op == o || r.op.starts_with(&format!("{o}.")))).collect();
    out.push_str(&format!("{} spans{}\n", sel.len(), op.map(|o| format!(" for {o}")).unwrap_or_default()));
    if sel.is_empty() {
        out.push_str("nothing recorded in this window (the trace is in ~/.taskflow/trace)\n");
        return out;
    }
    let mut slow: Vec<&&Rec> = sel.iter().filter(|r| r.ms >= slow_ms && (op.is_some() || !long_running(&r.op))).collect();
    slow.sort_by_key(|a| std::cmp::Reverse(a.ms));
    out.push_str(&format!("\nSlowest operations (>= {slow_ms} ms):\n"));
    if slow.is_empty() {
        out.push_str("  none\n");
    }
    for r in slow.iter().take(15) {
        out.push_str(&format!("  {:>7} ms  {}  {}  ({})\n", r.ms, r.when(), label(r), r.proc_));
    }
    let mut tot: HashMap<&str, (u64, u64, u64, u64)> = HashMap::new(); // count, total, max, errors
    for r in &sel {
        let e = tot.entry(r.op.as_str()).or_default();
        e.0 += 1;
        e.1 += r.ms;
        e.2 = e.2.max(r.ms);
        e.3 += (r.res != "ok") as u64;
    }
    let mut tot: Vec<_> = tot.into_iter().collect();
    tot.sort_by_key(|a| std::cmp::Reverse(a.1 .1));
    out.push_str("\nTotals by operation:\n");
    out.push_str(&format!("  {:<26} {:>6} {:>10} {:>8} {:>7}\n", "operation", "count", "total ms", "max ms", "errors"));
    for (o, (n, t, m, e)) in tot.iter().take(20) {
        out.push_str(&format!("  {o:<26} {n:>6} {t:>10} {m:>8} {e:>7}\n"));
    }
    // the tree of the slowest top-level span of the chosen op (default: accept, else the slowest overall)
    let pick = op.or(if recs.iter().any(|r| r.op == "accept") { Some("accept") } else { None });
    let root = recs.iter().filter(|r| pick.map_or(!long_running(&r.op), |p| r.op == p)).max_by_key(|r| r.ms);
    if let Some(root) = root {
        let mut kids: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, r) in recs.iter().enumerate() {
            if let Some(p) = &r.parent {
                kids.entry(p.as_str()).or_default().push(i);
            }
        }
        let i = recs.iter().position(|r| r.id == root.id).unwrap();
        out.push_str(&format!("\nTree of the slowest {} ({}):\n", root.op, root.when()));
        tree(&mut out, &recs, &kids, i, 0, root.ms);
    }
    out
}

pub fn trace_cmd(since: &str, slow: &str, op: Option<&str>) -> Result<()> {
    let recs = read_since(&trace_dir(), parse_duration(since)?);
    print!("{}", render(&recs, parse_duration(slow)?.max(0) as u64, op));
    Ok(())
}

// ---- debug bundle ----

/// `PROJECT.md` frontmatter only, values of secret-looking keys hidden.
pub fn frontmatter(text: &str) -> String {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return String::new();
    }
    let mut out = String::new();
    for l in lines {
        if l.trim() == "---" {
            break;
        }
        let key = l.split(':').next().unwrap_or("").to_lowercase();
        if ["token", "secret", "key", "password", "pass"].iter().any(|w| key.contains(w)) && l.contains(':') {
            out.push_str(&format!("{}: <hidden>\n", l.split(':').next().unwrap()));
        } else {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn tail_lines(path: &Path, n: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let v: Vec<&str> = text.lines().collect();
    v[v.len().saturating_sub(n)..].join("\n")
}

fn cmd_out(prog: &str, args: &[&str]) -> String {
    RealProcs
        .output_with(prog.as_ref(), &mut |c| {
            c.args(args);
        })
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn mtime(p: &Path) -> String {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "n/a".into())
}

/// Builds the bundle's files in `dir`; returns what is inside, one line per file.
pub fn collect(dir: &Path, recs: &[Rec], since: &str) -> Result<Vec<String>> {
    fs::create_dir_all(dir)?;
    let mut list = vec![];
    let machine = crate::stats::machine();
    let trace: String = recs.iter().map(|r| trace_line(r) + "\n").collect();
    fs::write(dir.join("trace.jsonl"), &trace)?;
    list.push(format!("trace.jsonl: {} timing spans from the last {since}", recs.len()));

    let mut info = format!(
        "tf {}\nmachine {machine}\nmade {}\nos {}\narch {}\n",
        env!("TF_VERSION"),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        cmd_out("uname", &["-sr"]),
        cmd_out("uname", &["-m"])
    );
    info.push_str(&format!(
        "dispatcher: {}\n",
        match crate::daemon::daemon_pid() {
            Some(p) => format!("running (pid {p}, pid file written {})", mtime(&home().join("tfd.pid"))),
            None => "not running".into(),
        }
    ));
    let sock = crate::session::socket_path();
    info.push_str(&format!(
        "session server: {}\n",
        if sock.exists() { format!("socket present, created {}", mtime(&sock)) } else { "not running".to_string() }
    ));
    let mut pdir = dir.join("projects");
    fs::create_dir_all(&pdir)?;
    for p in tf_core::list_all_projects().unwrap_or_default() {
        let repos = p.path.as_ref().map(|x| crate::run::detect_repos(x).len()).unwrap_or(0);
        info.push_str(&format!("project {}: {repos} repos\n", p.name));
        let fm = frontmatter(&fs::read_to_string(p.dir.join("PROJECT.md")).unwrap_or_default());
        fs::write(pdir.join(format!("{}.settings.txt", p.name)), fm)?;
    }
    pdir.pop();
    fs::write(dir.join("info.txt"), info)?;
    list.push("info.txt: tf version, OS, machine, dispatcher and session server state, repos per project".into());
    list.push("projects/<name>.settings.txt: PROJECT.md frontmatter (settings) only, no card text".into());
    fs::write(dir.join("dispatcher.log.tail"), tail_lines(&home().join("tfd.log"), 200))?;
    list.push("dispatcher.log.tail: last 200 lines of the dispatcher log (task ids, statuses, errors)".into());
    Ok(list)
}

fn trace_line(r: &Rec) -> String {
    let mut v = serde_json::json!({"ts": r.ts, "proc": r.proc_, "op": r.op, "id": r.id, "ms": r.ms, "res": r.res});
    let o = v.as_object_mut().unwrap();
    for (k, x) in [("parent", &r.parent), ("task", &r.task), ("prog", &r.prog), ("repo", &r.repo)] {
        if let Some(x) = x {
            o.insert(k.into(), serde_json::Value::String(x.clone()));
        }
    }
    v.to_string()
}

pub fn bundle(since: &str, push: bool, out_dir: Option<PathBuf>) -> Result<()> {
    let recs = read_since(&trace_dir(), parse_duration(since)?);
    let machine = crate::stats::machine();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = format!("tf-debug-{machine}-{stamp}");
    let tmp = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let inner = tmp.join(&name);
    let list = collect(&inner, &recs, since)?;
    let dest_dir = out_dir.unwrap_or_else(|| {
        let d = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join("Desktop");
        if d.is_dir() {
            d
        } else {
            home()
        }
    });
    let archive = dest_dir.join(format!("{name}.tar.gz"));
    let st = RealProcs
        .status_with("tar".as_ref(), &mut |c| {
            c.arg("-czf").arg(&archive).arg("-C").arg(&tmp).arg(&name);
        })
        .context("failed to run tar")?;
    let _ = fs::remove_dir_all(&tmp);
    if !st.success() {
        bail!("tar failed");
    }
    println!("wrote {}", archive.display());
    println!("inside:");
    for l in &list {
        println!("  {l}");
    }
    println!("not inside: card text, prompts, command arguments, tokens, run logs");
    if push {
        push_bundle(&archive, &machine)?;
    }
    Ok(())
}

/// Encrypts the bundle with the machine's age key and uploads it to the hub (`POST /api/public/v1/trace/<name>`).
fn push_bundle(archive: &Path, machine: &str) -> Result<()> {
    let secrets = RealSecrets;
    let Some((url, token)) = hub_login(&secrets)? else {
        bail!("needs tf hub login: run tf hub login <url> first (the bundle is at {})", archive.display());
    };
    let _s = tf_core::trace::span("hub.trace");
    let name = push_with(&secrets, &RealAge, &RealHub, (&url, &token), archive, machine, chrono::Utc::now().timestamp())?;
    println!("uploaded to {url} as {name} (encrypted)");
    Ok(())
}

fn push_with(
    secrets: &dyn Secrets,
    age: &dyn Age,
    hub: &dyn Hub,
    (url, token): (&str, &str),
    archive: &Path,
    machine: &str,
    now: i64,
) -> Result<String> {
    let rec = crate::backup::machine_recipient(secrets, age, &mut std::io::stdout())?;
    let name = tf_core::backup::backup_name(machine, now);
    let tmp = PrivateDir::new("trace")?;
    let enc = tmp.path().join(&name);
    age.encrypt(&rec, archive, &enc)?;
    let sum = sha256_file(&enc)?;
    hub.upload_trace(url, token, &name, &enc, &sum)?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, parent: Option<&str>, op: &str, ms: u64) -> Rec {
        Rec {
            ts: 1_000,
            proc_: "cli".into(),
            op: op.into(),
            id: id.into(),
            parent: parent.map(Into::into),
            task: Some("T-1".into()),
            prog: None,
            repo: None,
            src: None,
            ms,
            res: "ok".into(),
        }
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("500ms").unwrap(), 500);
        assert_eq!(parse_duration("2h").unwrap(), 7_200_000);
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn accept_tree_shows_the_slow_child() {
        let recs = vec![
            rec("a", None, "accept", 3000),
            rec("b", Some("a"), "status.change", 20),
            rec("c", Some("a"), "cleanup", 2900),
            rec("d", Some("c"), "git.worktree", 2800),
        ];
        let out = render(&recs, 0, Some("accept"));
        assert!(out.contains("Tree of the slowest accept"), "{out}");
        assert!(out.contains("git.worktree") && out.contains("93%"), "{out}");
    }

    #[test]
    fn frontmatter_only_and_secrets_hidden() {
        let fm = frontmatter("---\nname: x\napi_token: abc\n---\n\n## Conventions\nsecret card text\n");
        assert!(fm.contains("name: x") && fm.contains("<hidden>") && !fm.contains("abc") && !fm.contains("card text"));
    }

    #[test]
    fn bundle_has_no_card_text_or_args() {
        let d = std::env::temp_dir().join(format!("tf-bundle-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let mut r = rec("a", None, "git.fetch", 5);
        r.prog = Some("git fetch".into());
        r.repo = Some("repo-a".into());
        let list = collect(&d, &[r], "2h").unwrap();
        assert!(list.iter().any(|l| l.starts_with("trace.jsonl")));
        let t = fs::read_to_string(d.join("trace.jsonl")).unwrap();
        assert!(t.contains("git fetch") && !t.contains("--"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn push_uploads_encrypted_trace_not_backup() {
        use crate::adapters::fakes::{FakeAge, FakeHub, FakeSecrets};
        let d = std::env::temp_dir().join(format!("tf-push-test-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let a = d.join("b.tar.gz");
        fs::write(&a, b"bundle").unwrap();
        let (sec, age, hub) = (FakeSecrets::default(), FakeAge::default(), FakeHub::default());
        let name = push_with(&sec, &age, &hub, ("https://h", "tok"), &a, "mac", 1_700_000_000).unwrap();
        assert_eq!(name, "mac-20231114T221320Z.tar.gz.age");
        let t = hub.traces.borrow();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0.name, name);
        assert_eq!(t[0].0.sha256.len(), 64);
        assert!(age.calls.borrow().iter().any(|c| c.starts_with("encrypt age1fake")));
        assert!(hub.stored.borrow().is_empty());
        let _ = fs::remove_dir_all(&d);
    }
}
