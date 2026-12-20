//! PR watcher: tasks in Review whose PR is on GitHub react to that PR by themselves.
//!
//! Cheap polling, driven by the dispatcher tick: `/notifications` with If-Modified-Since (a 304 is
//! free) honouring X-Poll-Interval; on a hit, one GraphQL query for all watched PRs. Review feedback
//! (a changes_requested review, a new thread or reviewer message, a new foreign comment) sends the
//! task back to the lead through `ops::reject` (so model escalation applies). Red checks never do:
//! they are only shown. Merged → Done, closed unmerged → Needs input, approved → an event the TUI
//! flashes. Everything GitHub goes through the `gh` CLI and `dispatch_events::gh_call`.
//!
//! The decision logic is pure (`parse_pr`, `evaluate`, `rerequest`, `status_text`) and tested with
//! recorded responses; `Api` is the only part that touches the network.

use crate::dispatch_events::{self as events, Event};
use crate::ops;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use tf_core::store::{self, now_short};
use tf_core::{list_projects, Tracker};

const WHO: &str = "prwatch";
/// Without a notification, still look every this many seconds (checks can change silently).
const FULL_REFRESH: u64 = 900;
/// Same, when notifications are not available to this gh login.
const FULL_REFRESH_NO_NOTIF: u64 = 300;
const DEFAULT_POLL: u64 = 60;
const DEFAULT_BACKOFF: u64 = 120;

// ---------- on/off ----------

/// `pr_watch` of the project (PROJECT.md) wins over the machine default (config.yml); default on.
pub fn enabled(project_value: Option<&str>, global_value: Option<&str>) -> bool {
    let v = project_value.filter(|v| !v.is_empty()).or(global_value).unwrap_or("on");
    !matches!(v.trim().to_lowercase().as_str(), "off" | "no" | "false" | "0")
}

// ---------- PR link ----------

#[derive(Debug, Clone, PartialEq)]
pub struct PrRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    pub fn full(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
    pub fn url(&self) -> String {
        format!("https://github.com/{}/{}/pull/{}", self.owner, self.repo, self.number)
    }
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The first `https://github.com/<owner>/<repo>/pull/<n>` in `text`.
pub fn parse_pr_ref(text: &str) -> Option<PrRef> {
    let mut rest = text;
    while let Some(i) = rest.find("https://github.com/") {
        let tail = &rest[i + "https://github.com/".len()..];
        let mut it = tail.split('/');
        let (owner, repo, kw, num) = (it.next()?, it.next()?, it.next(), it.next());
        if kw == Some("pull") {
            let digits: String = num.unwrap_or("").chars().take_while(char::is_ascii_digit).collect();
            if let (true, true, Ok(number)) = (name_ok(owner), name_ok(repo), digits.parse::<u64>()) {
                return Some(PrRef { owner: owner.into(), repo: repo.into(), number });
            }
        }
        rest = tail;
    }
    None
}

/// The PR of a card: the `pr` field, else the first PR link in Summary.
pub fn card_pr(c: &tf_core::Card) -> Option<PrRef> {
    c.front.get("pr").and_then(|p| parse_pr_ref(&p)).or_else(|| c.section("Summary").and_then(|s| parse_pr_ref(&s)))
}

// ---------- GitHub data ----------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Comment {
    /// written by a Bot account (login ends in [bot], or GraphQL type Bot)
    pub bot: bool,
    pub id: String,
    pub author: String,
    pub body: String,
    pub url: String,
    pub path: String,
    pub line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Thread {
    pub resolved: bool,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Review {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub url: String,
    /// the commit the review was made on
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    /// failure | pending | success
    pub state: &'static str,
    /// the check's own description text, as GitHub gives it
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    /// login of the PR's author (empty when unknown)
    pub author: String,
    /// OPEN | MERGED | CLOSED
    pub state: String,
    pub decision: String,
    pub head: String,
    pub required: Option<u64>,
    pub requested: Vec<String>,
    pub reviews: Vec<Review>,
    pub threads: Vec<Thread>,
    pub comments: Vec<Comment>,
    pub checks: Vec<Check>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}
fn is_bot(v: &Value) -> bool {
    v.pointer("/author/__typename").and_then(Value::as_str) == Some("Bot") || login(v).ends_with("[bot]")
}
fn login(v: &Value) -> String {
    v.pointer("/author/login").and_then(Value::as_str).unwrap_or("ghost").to_string()
}
fn nodes<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v.pointer(&format!("/{k}/nodes")).and_then(Value::as_array).into_iter().flatten()
}
fn comment(v: &Value) -> Comment {
    Comment {
        bot: is_bot(v),
        id: s(v, "id"),
        author: login(v),
        body: s(v, "body"),
        url: s(v, "url"),
        path: s(v, "path"),
        line: v.get("line").and_then(Value::as_u64),
    }
}

/// A `pullRequest` object of the GraphQL answer.
pub fn parse_pr(v: &Value) -> Option<Snapshot> {
    let state = v.get("state")?.as_str()?.to_string();
    let checks = v
        .pointer("/commits/nodes/0/commit/statusCheckRollup")
        .into_iter()
        .flat_map(|r| nodes(r, "contexts"))
        .filter_map(|n| match n.get("__typename").and_then(Value::as_str)? {
            "CheckRun" => {
                let st = match (s(n, "status").as_str(), s(n, "conclusion").as_str()) {
                    ("COMPLETED", "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE") => "failure",
                    ("COMPLETED", _) => "success",
                    _ => "pending",
                };
                Some(Check { name: s(n, "name"), state: st, text: s(n, "title") })
            }
            "StatusContext" => {
                let st = match s(n, "state").as_str() {
                    "FAILURE" | "ERROR" => "failure",
                    "SUCCESS" => "success",
                    _ => "pending",
                };
                Some(Check { name: s(n, "context"), state: st, text: s(n, "description") })
            }
            _ => None,
        })
        .collect();
    Some(Snapshot {
        author: v.pointer("/author/login").and_then(Value::as_str).unwrap_or("").to_string(),
        state,
        decision: s(v, "reviewDecision"),
        head: s(v, "headRefOid"),
        required: v.pointer("/baseRef/branchProtectionRule/requiredApprovingReviewCount").and_then(Value::as_u64),
        requested: nodes(v, "reviewRequests")
            .filter_map(|n| n.pointer("/requestedReviewer/login").and_then(Value::as_str).map(String::from))
            .collect(),
        reviews: nodes(v, "reviews")
            .map(|n| Review {
                id: s(n, "id"),
                author: login(n),
                state: s(n, "state"),
                body: s(n, "body"),
                url: s(n, "url"),
                commit: n.pointer("/commit/oid").and_then(Value::as_str).unwrap_or("").to_string(),
            })
            .collect(),
        threads: nodes(v, "reviewThreads")
            .map(|t| Thread {
                resolved: t.get("isResolved").and_then(Value::as_bool).unwrap_or(false),
                comments: nodes(t, "comments").map(comment).collect(),
            })
            .collect(),
        comments: nodes(v, "comments").map(comment).collect(),
        checks,
    })
}

// ---------- decisions (pure) ----------

/// One piece of feedback for the lead.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    pub author: String,
    pub url: String,
    /// `path:line` for a code comment, else ""
    pub loc: String,
    pub text: String,
}

/// What was already reacted to, per task (`runs/T-N/pr_watch.json`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WatchState {
    pub seen: HashSet<String>,
    /// reviewer → key of what they had written when we re-requested them
    pub rerequested: BTreeMap<String, String>,
    pub approved: bool,
    /// the first poll of the task's Review period has marked what already existed as seen
    pub baselined: bool,
    /// reviewers whose last re-request failed (shown, retried on the next poll)
    pub failed: std::collections::BTreeSet<String>,
}

impl WatchState {
    fn to_json(&self) -> Value {
        let mut seen: Vec<_> = self.seen.iter().collect();
        seen.sort();
        json!({"seen": seen, "rerequested": self.rerequested, "approved": self.approved, "baselined": self.baselined, "failed": self.failed})
    }
    fn from_json(v: &Value) -> WatchState {
        WatchState {
            seen: v
                .get("seen")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            rerequested: v
                .get("rerequested")
                .and_then(Value::as_object)
                .map(|o| o.iter().filter_map(|(k, x)| x.as_str().map(|x| (k.clone(), x.to_string()))).collect())
                .unwrap_or_default(),
            approved: v.get("approved").and_then(Value::as_bool).unwrap_or(false),
            baselined: v.get("baselined").and_then(Value::as_bool).unwrap_or(false),
            failed: v
                .get("failed")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
        }
    }
}

fn clip(text: &str) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 600 {
        format!("{}…", t.chars().take(600).collect::<String>())
    } else {
        t
    }
}

fn item(c: &Comment) -> Item {
    let loc = if c.path.is_empty() { String::new() } else { c.line.map_or(c.path.clone(), |l| format!("{}:{l}", c.path)) };
    Item { id: c.id.clone(), author: c.author.clone(), url: c.url.clone(), loc, text: clip(&c.body) }
}

/// Feedback that is new: a changes_requested review, unseen foreign messages after our last reply in
/// an open thread, unseen foreign PR comments. Anything by `me` (the gh login: you or the lead) is
/// ours. Red checks are never feedback.
pub fn feedback(sn: &Snapshot, me: &str, seen: &HashSet<String>) -> Vec<Item> {
    let mut out = vec![];
    for r in &sn.reviews {
        if r.state == "CHANGES_REQUESTED" && r.author != me && !seen.contains(&r.id) {
            let text =
                if r.body.trim().is_empty() { "changes requested".to_string() } else { format!("changes requested: {}", clip(&r.body)) };
            out.push(Item { id: r.id.clone(), author: r.author.clone(), url: r.url.clone(), loc: String::new(), text });
        }
    }
    for t in sn.threads.iter().filter(|t| !t.resolved) {
        let from = t.comments.iter().rposition(|c| c.author == me).map_or(0, |i| i + 1);
        out.extend(t.comments[from..].iter().filter(|c| c.author != me && !seen.contains(&c.id)).map(item));
    }
    // a bot's PR comment (deploy preview, coverage) is noise; its threads and reviews are not
    out.extend(sn.comments.iter().filter(|c| c.author != me && !c.bot && !seen.contains(&c.id)).map(item));
    out
}

// ---------- the PR is someone else's: I am the reviewer ----------

/// The PR has a known author who is not the gh login: the task is a review of someone's work.
pub fn reviewing(sn: &Snapshot, me: &str) -> bool {
    !sn.author.is_empty() && sn.author != me
}

/// My latest submitted review (a pending one is not posted yet).
fn my_last_review<'a>(sn: &'a Snapshot, me: &str) -> Option<&'a Review> {
    sn.reviews.iter().rev().find(|r| r.author == me && r.state != "PENDING")
}

/// My open threads with the author's (anyone else's) messages after my last one in each.
fn my_threads<'a>(sn: &'a Snapshot, me: &str) -> Vec<(&'a Thread, Vec<&'a Comment>)> {
    sn.threads
        .iter()
        .filter(|t| !t.resolved)
        .filter_map(|t| {
            let last = t.comments.iter().rposition(|c| c.author == me)?;
            Some((t, t.comments[last + 1..].iter().filter(|c| c.author != me).collect()))
        })
        .collect()
}

/// What calls for a re-review, as keys: a new head after my last review, me asked again, a reply in
/// one of my open threads. Nothing before I have reviewed; nothing of mine.
pub fn rereview_keys(sn: &Snapshot, me: &str) -> Vec<String> {
    let Some(mine) = my_last_review(sn, me) else { return vec![] };
    let mut out = vec![];
    if !sn.head.is_empty() && !mine.commit.is_empty() && sn.head != mine.commit {
        out.push(format!("head:{}", sn.head));
    }
    if sn.requested.iter().any(|r| r == me) {
        out.push(format!("rereq:{}", mine.id));
    }
    for (_, replies) in my_threads(sn, me) {
        out.extend(replies.iter().map(|c| c.id.clone()));
    }
    out
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// The card's "Re-review" section: what changed since my last review.
pub fn rereview_text(sn: &Snapshot, me: &str, pr: &PrRef, seen: &HashSet<String>) -> String {
    let Some(mine) = my_last_review(sn, me) else { return String::new() };
    let mut l = vec![format!(
        "My last review: {} (on {})",
        if mine.url.is_empty() { mine.id.clone() } else { mine.url.clone() },
        short(&mine.commit)
    )];
    if !sn.head.is_empty() && !mine.commit.is_empty() && sn.head != mine.commit {
        l.push(format!("New commits since then: https://github.com/{}/{}/compare/{}...{}", pr.owner, pr.repo, mine.commit, sn.head));
    } else {
        l.push("No new commits since then.".into());
    }
    if sn.requested.iter().any(|r| r == me) {
        l.push("The author asked me to review again.".into());
    }
    l.push("My open threads (NEW = a reply you have not seen):".into());
    let threads = my_threads(sn, me);
    if threads.is_empty() {
        l.push("- none".into());
    }
    for (t, replies) in threads {
        let first = &t.comments[0];
        let loc = item(first).loc;
        l.push(format!("- {}{}", first.url, if loc.is_empty() { String::new() } else { format!(" {loc}") }));
        for c in t.comments.iter().filter(|c| c.author == me).take(1) {
            l.push(format!("  me: {}", clip(&c.body)));
        }
        if replies.is_empty() {
            l.push("  (no reply yet)".into());
        }
        for c in replies {
            l.push(format!("  {}{}: {}", c.author, if seen.contains(&c.id) { "" } else { " NEW" }, clip(&c.body)));
        }
    }
    l.join("\n")
}

/// Reviewers to ask again: someone who wrote in an open thread or on the PR, whose every such
/// conversation now has our reply after their last message, who is not already requested, and whose
/// latest messages were not already answered by a re-request.
pub fn rerequest(sn: &Snapshot, me: &str, st: &WatchState) -> Vec<String> {
    let mut who: Vec<String> = vec![];
    let mut add = |a: &str| {
        if a != me && a != "ghost" && !who.iter().any(|w| w == a) {
            who.push(a.to_string());
        }
    };
    for t in sn.threads.iter().filter(|t| !t.resolved) {
        t.comments.iter().for_each(|c| add(&c.author));
    }
    sn.comments.iter().filter(|c| !c.bot).for_each(|c| add(&c.author));
    let mut out = vec![];
    'r: for r in who {
        if sn.requested.contains(&r) {
            continue;
        }
        let mut ids: Vec<String> = vec![];
        for t in sn.threads.iter().filter(|t| !t.resolved) {
            let Some(last) = t.comments.iter().rposition(|c| c.author == r) else { continue };
            if !t.comments[last + 1..].iter().any(|c| c.author == me) {
                continue 'r;
            }
            ids.extend(t.comments.iter().filter(|c| c.author == r).map(|c| c.id.clone()));
        }
        if let Some(last) = sn.comments.iter().rposition(|c| c.author == r) {
            if !sn.comments[last + 1..].iter().any(|c| c.author == me) {
                continue;
            }
            ids.extend(sn.comments.iter().filter(|c| c.author == r).map(|c| c.id.clone()));
        }
        if ids.is_empty() {
            continue;
        }
        if st.rerequested.get(&r) != Some(&ids.join(",")) {
            out.push(r);
        }
    }
    out
}

/// The key stored once `reviewer` is re-requested (what they had written).
fn rerequest_key(sn: &Snapshot, r: &str) -> String {
    let mut ids: Vec<String> = vec![];
    for t in sn.threads.iter().filter(|t| !t.resolved) {
        ids.extend(t.comments.iter().filter(|c| c.author == r).map(|c| c.id.clone()));
    }
    ids.extend(sn.comments.iter().filter(|c| c.author == r).map(|c| c.id.clone()));
    ids.join(",")
}

/// Approvals: reviewers whose latest approve / request-changes / dismissal is an approval.
pub fn approvals(sn: &Snapshot) -> usize {
    let mut last: HashMap<&str, &str> = HashMap::new();
    for r in &sn.reviews {
        if matches!(r.state.as_str(), "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            last.insert(&r.author, &r.state);
        }
    }
    last.values().filter(|v| **v == "APPROVED").count()
}

/// What the PR is waiting for, as the card's "PR status" section.
pub fn status_text(sn: &Snapshot, me: &str, st: &WatchState) -> String {
    let mut l = vec![];
    let ap = approvals(sn);
    let req = sn.required.map_or(String::new(), |y| format!("/{y}"));
    let dec = if sn.decision.is_empty() { String::new() } else { format!(" ({})", sn.decision) };
    l.push(format!("- approvals {ap}{req}{dec}"));
    if !st.rerequested.is_empty() {
        l.push(format!("- re-requested: {}", st.rerequested.keys().cloned().collect::<Vec<_>>().join(", ")));
    }
    for r in &st.failed {
        l.push(format!("- re-request of {r} failed (retrying)"));
    }
    if !sn.requested.is_empty() {
        l.push(format!("- review requested from: {}", sn.requested.join(", ")));
    }
    let open: Vec<&Thread> = sn.threads.iter().filter(|t| !t.resolved && !t.comments.is_empty()).collect();
    if !open.is_empty() {
        let mut on: BTreeMap<String, usize> = BTreeMap::new();
        for t in &open {
            let last = &t.comments[t.comments.len() - 1];
            // our reply is last: waiting on the thread's other participant
            let who = if last.author == me {
                t.comments.iter().find(|c| c.author != me).map_or("reviewer".to_string(), |c| c.author.clone())
            } else {
                "us".to_string()
            };
            *on.entry(who).or_default() += 1;
        }
        let w: Vec<String> = on.iter().map(|(k, n)| format!("{k} {n}")).collect();
        l.push(format!("- open conversations: {} (waiting on: {})", open.len(), w.join(", ")));
    }
    for c in sn.checks.iter().filter(|c| c.state == "failure") {
        l.push(format!("- red: {}{}", c.name, if c.text.is_empty() { String::new() } else { format!(": {}", c.text) }));
    }
    let pending = sn.checks.iter().filter(|c| c.state == "pending").count();
    if pending > 0 {
        l.push(format!("- checks pending: {pending}"));
    }
    l.push(format!("- as of {}", now_short()));
    l.join("\n")
}

/// Status text without its time stamp (to see whether anything changed).
fn same_status(a: &str, b: &str) -> bool {
    let strip = |t: &str| t.lines().filter(|l| !l.starts_with("- as of ")).collect::<Vec<_>>().join("\n");
    strip(a) == strip(b)
}

// ---------- GitHub transport ----------

#[derive(Debug, Clone, Default)]
pub struct Resp {
    /// 0 = gh could not run
    pub status: u16,
    /// lower-case names
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl Resp {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers.get(k).map(String::as_str)
    }
    fn num(&self, k: &str) -> Option<u64> {
        self.header(k).and_then(|v| v.trim().parse().ok())
    }
}

/// Seconds to wait before asking `user` again when it answered without a login.
const NO_LOGIN_BACKOFF: u64 = 600;

/// Parses `gh api -i` output: status line, headers, blank line, body.
pub fn parse_http(out: &str) -> Resp {
    // gh prints "\n\n" or (gh 2.105+) "\r\n\r\n" between headers and body
    let out = out.replace("\r\n", "\n");
    let mut it = out.splitn(2, "\n\n");
    let head = it.next().unwrap_or("").to_string();
    let body = it.next().unwrap_or("").to_string();
    let mut lines = head.lines();
    let status = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
    Resp { status, headers, body }
}

/// Every call to GitHub; tests give recorded answers.
pub trait Api {
    /// `what`: a short phrase for the dispatcher log; `ctx`: (project, task, PR number) if about one.
    fn call(&self, what: &str, ctx: Option<(&str, &str, u64)>, args: &[String]) -> Resp;
}

/// A hung gh must never hold the dispatcher.
const GH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct GhApi;

impl Api for GhApi {
    fn call(&self, what: &str, ctx: Option<(&str, &str, u64)>, args: &[String]) -> Resp {
        let resp = match crate::adapters::Gh::api_with_headers(&crate::adapters::RealGh, args, GH_TIMEOUT) {
            Some(o) => parse_http(&String::from_utf8_lossy(&o)),
            None => {
                say_global("error", &format!("gh timed out after {}s ({what})", GH_TIMEOUT.as_secs()));
                Resp::default()
            }
        };
        // an unchanged poll (304) is free and not worth a log line
        let text = if resp.status == 304 { String::new() } else { format!("{what} → {}", resp.status) };
        events::gh_call(
            &text,
            ctx.map(|(p, t, _)| (p, t)),
            ctx.map(|c| c.2),
            resp.num("x-ratelimit-remaining"),
            resp.num("x-ratelimit-reset"),
        );
        resp
    }
}

/// `gh pr edit --add-reviewer` has no REST-free form with `-i`; the REST call is the same thing.
fn add_reviewer_args(pr: &PrRef, login: &str) -> Vec<String> {
    vec![
        format!("repos/{}/{}/pulls/{}/requested_reviewers", pr.owner, pr.repo, pr.number),
        "-X".into(),
        "POST".into(),
        "-f".into(),
        format!("reviewers[]={login}"),
    ]
}

fn graphql_query(prs: &[PrRef]) -> String {
    const FIELDS: &str = "state author{login} reviewDecision headRefOid baseRef{branchProtectionRule{requiredApprovingReviewCount}} \
        reviewRequests(first:30){nodes{requestedReviewer{... on User{login}}}} \
        reviews(last:100){nodes{id state body url commit{oid} author{login __typename}}} \
        reviewThreads(first:100){nodes{isResolved comments(first:50){nodes{id body url path line author{login __typename}}}}} \
        comments(last:100){nodes{id body url author{login __typename}}} \
        commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100){nodes{__typename \
        ... on CheckRun{name conclusion status title} ... on StatusContext{context state description}}}}}}}";
    let mut q = String::from("query{");
    for (i, p) in prs.iter().enumerate() {
        q.push_str(&format!(
            "p{i}: repository(owner:\"{}\",name:\"{}\"){{pullRequest(number:{}){{{FIELDS}}}}} ",
            p.owner, p.repo, p.number
        ));
    }
    q.push('}');
    q
}

/// How long to stay away after a 403 / 429: Retry-After, else until the rate limit resets, else a default.
pub fn backoff_secs(r: &Resp, now: u64) -> u64 {
    if let Some(n) = r.num("retry-after") {
        return n.max(1);
    }
    if r.num("x-ratelimit-remaining") == Some(0) {
        if let Some(reset) = r.num("x-ratelimit-reset") {
            return reset.saturating_sub(now).max(1);
        }
    }
    DEFAULT_BACKOFF
}

fn rate_limited(r: &Resp) -> bool {
    r.status == 429 || (r.status == 403 && (r.header("retry-after").is_some() || r.num("x-ratelimit-remaining") == Some(0)))
}

// ---------- the watcher ----------

struct Watched {
    project: String,
    id: String,
    pr: PrRef,
}

#[derive(Default)]
pub struct Watcher {
    me: Option<String>,
    last_modified: Option<String>,
    next_poll: u64,
    backoff_until: u64,
    last_query: u64,
    /// `None` until tried; false when the login cannot read notifications
    notif_ok: Option<bool>,
    /// PRs queried at least once since they were watched
    known: HashSet<(String, String, u64)>,
    watching: bool,
}

fn state_path(t: &Tracker, id: &str) -> PathBuf {
    t.project.runs_dir().join(id).join("pr_watch.json")
}

fn load_state(t: &Tracker, id: &str) -> WatchState {
    fs::read_to_string(state_path(t, id))
        .ok()
        .and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .map(|v| WatchState::from_json(&v))
        .unwrap_or_default()
}

fn save_state(t: &Tracker, id: &str, st: &WatchState) {
    let p = state_path(t, id);
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let _ = store::write_atomic(&p, &st.to_json().to_string());
}

fn say_global(kind: &str, text: &str) {
    println!("{} prwatch: {text}", store::now_full());
    if !cfg!(test) {
        events::emit(Event::new(kind, text));
    }
}

fn say(project: &str, id: &str, kind: &str, text: &str) {
    println!("{} {project} {id}: {text}", store::now_full());
    if !cfg!(test) {
        events::emit(Event::new(kind, format!("{id}: {text}")).task(project, id));
    }
}

impl Watcher {
    /// Tasks to watch: in Review, with a PR link, in a project that has the watch on.
    fn watched(&self) -> Vec<Watched> {
        let global = crate::stats::config_get("pr_watch");
        let mut out = vec![];
        for p in list_projects().unwrap_or_default() {
            let Ok(t) = Tracker::load(p.clone()) else { continue };
            if !enabled(t.project.card.front.get("pr_watch").as_deref(), global.as_deref()) {
                continue;
            }
            for c in t.tasks().filter(|c| c.status() == "review" && c.parent().is_none()) {
                if let Some(pr) = card_pr(c) {
                    out.push(Watched { project: p.name.clone(), id: c.id(), pr });
                }
            }
        }
        out
    }

    /// One dispatcher tick: polls when due, reacts to what it finds. Errors are the caller's to log.
    pub fn tick(&mut self, api: &dyn Api, now: u64) -> Result<()> {
        let watched = self.watched();
        if watched.is_empty() {
            self.watching = false;
            self.known.clear();
            self.last_modified = None;
            return Ok(());
        }
        if !self.watching {
            self.watching = true;
            say_global("pr", &format!("watching {} PR(s) in Review", watched.len()));
        }
        if now < self.next_poll.max(self.backoff_until) {
            return Ok(());
        }
        self.next_poll = now + DEFAULT_POLL;
        let keys: HashSet<(String, String, u64)> = watched.iter().map(|w| (w.project.clone(), w.id.clone(), w.pr.number)).collect();
        self.known.retain(|k| keys.contains(k));
        let fresh = keys.iter().any(|k| !self.known.contains(k));
        let refresh = if self.notif_ok == Some(false) { FULL_REFRESH_NO_NOTIF } else { FULL_REFRESH };
        let mut due = fresh || now >= self.last_query + refresh;
        if !due {
            due = self.notified(api, &watched, now);
        }
        if !due {
            return Ok(());
        }
        let Some(me) = self.me(api, now) else { return Ok(()) };
        let prs: Vec<PrRef> = watched.iter().map(|w| w.pr.clone()).collect();
        let r = api.call("graphql: watched PRs", None, &["graphql".into(), "-f".into(), format!("query={}", graphql_query(&prs))]);
        self.last_query = now;
        if r.status == 403 || r.status == 429 || r.body.contains("RATE_LIMITED") {
            let secs = backoff_secs(&r, now);
            self.backoff_until = now + secs;
            say_global("pr", &format!("GitHub rate limit ({}): backing off {secs}s", r.status));
            return Ok(());
        }
        let Ok(v) = serde_json::from_str::<Value>(&r.body) else {
            say_global("error", &format!("GraphQL answer not understood (status {})", r.status));
            return Ok(());
        };
        for (i, w) in watched.iter().enumerate() {
            // known even when it does not parse (deleted / no access): not queried again as "new"
            self.known.insert((w.project.clone(), w.id.clone(), w.pr.number));
            let Some(sn) = v.pointer(&format!("/data/p{i}/pullRequest")).and_then(parse_pr) else { continue };
            let res = list_projects().ok().and_then(|ps| ps.into_iter().find(|p| p.name == w.project)).map(Tracker::load);
            let res = match res {
                Some(Ok(mut t)) => apply(api, w, &mut t, &sn, &me),
                _ => Ok(()),
            };
            if let Err(e) = res {
                say(&w.project, &w.id, "error", &format!("PR watch failed: {e:#}"));
            }
        }
        Ok(())
    }

    fn me(&mut self, api: &dyn Api, now: u64) -> Option<String> {
        if self.me.is_none() {
            let r = api.call("who am I", None, &["user".into()]);
            if r.status == 403 || r.status == 429 {
                self.backoff_until = now + backoff_secs(&r, now);
            }
            self.me = serde_json::from_str::<Value>(&r.body).ok().and_then(|v| v.get("login").and_then(Value::as_str).map(String::from));
            if self.me.is_none() && self.backoff_until <= now {
                self.backoff_until = now + NO_LOGIN_BACKOFF;
                say_global(
                    "error",
                    &format!("who am I answered {} without a login: not asking again for {} min", r.status, NO_LOGIN_BACKOFF / 60),
                );
            }
        }
        self.me.clone()
    }

    /// Asks `/notifications` (If-Modified-Since): true when something changed in a watched repo.
    fn notified(&mut self, api: &dyn Api, watched: &[Watched], now: u64) -> bool {
        if self.notif_ok == Some(false) {
            return false;
        }
        let mut args = vec!["notifications".to_string()];
        if let Some(lm) = &self.last_modified {
            args.push("-H".into());
            args.push(format!("If-Modified-Since: {lm}"));
        }
        let r = api.call("notifications", None, &args);
        if let Some(n) = r.num("x-poll-interval") {
            self.next_poll = now + n.max(1);
        }
        match r.status {
            304 => false,
            200 => {
                let first = self.last_modified.is_none();
                if let Some(lm) = r.header("last-modified") {
                    self.last_modified = Some(lm.to_string());
                }
                self.notif_ok = Some(true);
                // the first answer is the backlog: only changes after it count
                let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&r.body) else { return false };
                !first
                    && list.iter().any(|n| {
                        let repo = n.pointer("/repository/full_name").and_then(Value::as_str).unwrap_or("");
                        watched.iter().any(|w| w.pr.full().eq_ignore_ascii_case(repo))
                    })
            }
            _ if rate_limited(&r) => {
                let secs = backoff_secs(&r, now);
                self.backoff_until = now + secs;
                say_global("pr", &format!("GitHub rate limit ({}): backing off {secs}s", r.status));
                false
            }
            _ => {
                if self.notif_ok != Some(false) {
                    say_global(
                        "pr",
                        &format!("notifications not available (status {}): checking every {}s instead", r.status, FULL_REFRESH_NO_NOTIF),
                    );
                }
                self.notif_ok = Some(false);
                false
            }
        }
    }
}

/// Writes the card's PR status section when what it says changed.
fn write_status(t: &mut Tracker, id: &str, sn: &Snapshot, me: &str, st: &WatchState) -> Result<()> {
    let text = status_text(sn, me, st);
    let c = t.get_mut(id)?;
    if c.section("PR status").is_none_or(|old| !same_status(&old, &text)) {
        c.set_section("PR status", &text);
        t.save(id)?;
    }
    Ok(())
}

/// Reacts to one PR's state.
fn apply(api: &dyn Api, w: &Watched, t: &mut Tracker, sn: &Snapshot, me: &str) -> Result<()> {
    if t.get(&w.id)?.status() != "review" {
        return Ok(());
    }
    let id = w.id.clone();
    let mut st = load_state(t, &id);

    match sn.state.as_str() {
        "MERGED" | "CLOSED" if sn.state == "MERGED" || reviewing(sn, me) => {
            // a review task is done when the PR is gone, merged or closed: nothing is left for me to review
            let how = if sn.state == "MERGED" { "merged" } else { "closed" };
            let c = t.get_mut(&id)?;
            if c.front.get("outcome").is_none_or(|o| o.is_empty()) {
                c.front.set_raw("outcome", "success");
            }
            // merged by a human on GitHub: no after_accept steps, just status and cleanup
            c.front.set_raw("delivered", "yes");
            ops::change_status(t, &id, "done", WHO, Some(&format!("PR {how} on GitHub (after_accept steps skipped)")), false)?;
            crate::run::cleanup_closed(t, &id);
            say(&w.project, &id, "pr", &format!("PR #{} {how} → Done", w.pr.number));
            return Ok(());
        }
        "CLOSED" => {
            ops::change_status(t, &id, "needs_input", WHO, Some("PR closed without merge"), true)?;
            let c = t.get_mut(&id)?;
            c.append(
                "Questions",
                &format!(
                    "- [{} lead] PR #{} was closed without being merged ({}): reopen it, open a new one, or close the task?",
                    now_short(),
                    w.pr.number,
                    w.pr.url()
                ),
            );
            t.save(&id)?;
            say(&w.project, &id, "pr", &format!("PR #{} closed unmerged → Needs input", w.pr.number));
            return Ok(());
        }
        _ => {}
    }

    // first poll of the Review period: what was there before is not feedback
    if !st.baselined {
        st.baselined = true;
        if reviewing(sn, me) {
            st.seen.extend(rereview_keys(sn, me));
        } else {
            st.seen.extend(feedback(sn, me, &st.seen).into_iter().map(|i| i.id));
        }
        save_state(t, &id, &st);
    }
    write_status(t, &id, sn, me, &st)?;

    if reviewing(sn, me) {
        let keys: Vec<String> = rereview_keys(sn, me).into_iter().filter(|k| !st.seen.contains(k)).collect();
        if keys.is_empty() {
            return Ok(());
        }
        let text = rereview_text(sn, me, &w.pr, &st.seen);
        t.get_mut(&id)?.set_section("Re-review", &text);
        t.save(&id)?;
        st.seen.extend(keys.iter().cloned());
        let why: Vec<&str> = [("head:", "new commits"), ("rereq:", "re-requested"), ("", "replies in my threads")]
            .iter()
            .filter(|(p, _)| {
                keys.iter().any(|k| if p.is_empty() { !k.starts_with("head:") && !k.starts_with("rereq:") } else { k.starts_with(p) })
            })
            .map(|(_, n)| *n)
            .collect();
        let msg = ops::reject(t, &id, &format!("PR re-review needed ({}), see Re-review", why.join(", ")), WHO)?;
        save_state(t, &id, &st);
        say(&w.project, &id, "pr", &format!("PR #{}: the author answered ({}) → {msg}", w.pr.number, why.join(", ")));
        return Ok(());
    }

    if sn.decision == "APPROVED" && !st.approved {
        st.approved = true;
        say(&w.project, &id, "pr_approved", &format!("PR #{} approved", w.pr.number));
    } else if sn.decision != "APPROVED" {
        st.approved = false;
    }

    let items = feedback(sn, me, &st.seen);
    if !items.is_empty() {
        let c = t.get_mut(&id)?;
        let lines: Vec<String> = items
            .iter()
            .map(|i| {
                let loc = if i.loc.is_empty() { String::new() } else { format!(" {}", i.loc) };
                format!("- {} · {}{loc}: {}", i.author, i.url, i.text)
            })
            .collect();
        c.set_section("Review feedback", &lines.join("\n"));
        t.save(&id)?;
        st.seen.extend(items.iter().map(|i| i.id.clone()));
        let who: Vec<String> = items.iter().map(|i| i.author.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        let msg = ops::reject(
            t,
            &id,
            &format!("PR review feedback ({} item(s) from {}), see Review feedback", items.len(), who.join(", ")),
            WHO,
        )?;
        save_state(t, &id, &st);
        say(&w.project, &id, "pr", &format!("PR #{}: {} feedback item(s) → {msg}", w.pr.number, items.len()));
        return Ok(());
    }

    let before = st.clone();
    // a failed one is retried (once per poll); a good one is not repeated
    for r in rerequest(sn, me, &st) {
        let resp = api.call(&format!("re-request review from {r}"), Some((&w.project, &id, w.pr.number)), &add_reviewer_args(&w.pr, &r));
        if !(200..300).contains(&resp.status) {
            st.failed.insert(r.clone());
            say(&w.project, &id, "error", &format!("re-request of {r} failed (status {})", resp.status));
        } else {
            st.failed.remove(&r);
            st.rerequested.insert(r.clone(), rerequest_key(sn, &r));
            let c = t.get_mut(&id)?;
            ops::hist(c, WHO, &format!("re-requested review from {r} (all their conversations are answered)"));
            t.save(&id)?;
            say(&w.project, &id, "pr", &format!("re-requested review from {r}"));
        }
    }
    if st != before {
        write_status(t, &id, sn, me, &st)?;
    }
    save_state(t, &id, &st);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn c(id: &str, who: &str) -> Comment {
        Comment { id: id.into(), author: who.into(), body: format!("text {id}"), url: format!("u/{id}"), ..Default::default() }
    }
    fn thread(resolved: bool, cs: Vec<Comment>) -> Thread {
        Thread { resolved, comments: cs }
    }

    const RECORDED: &str = r#"{"state":"OPEN","reviewDecision":"REVIEW_REQUIRED","headRefOid":"abc",
      "baseRef":{"branchProtectionRule":{"requiredApprovingReviewCount":2}},
      "reviewRequests":{"nodes":[{"requestedReviewer":{"login":"carol"}}]},
      "reviews":{"nodes":[{"id":"R1","state":"CHANGES_REQUESTED","body":"fix it","url":"u/R1","author":{"login":"bob"}},
                          {"id":"R2","state":"APPROVED","body":"","url":"u/R2","author":{"login":"dan"}}]},
      "reviewThreads":{"nodes":[{"isResolved":false,"comments":{"nodes":[
          {"id":"C1","body":"rename this","url":"u/C1","path":"a.rs","line":7,"author":{"login":"bob"}}]}}]},
      "comments":{"nodes":[{"id":"IC1","body":"hello","url":"u/IC1","author":{"login":"eve"}}]},
      "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
          {"__typename":"StatusContext","context":"ai-review/pre-merge","state":"FAILURE","description":"high risk: 1/2 approvals; failing: Approvals"},
          {"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS","title":"ok"},
          {"__typename":"CheckRun","name":"slow","status":"IN_PROGRESS","conclusion":null,"title":""}]}}}}]}}"#;

    fn recorded() -> Snapshot {
        parse_pr(&serde_json::from_str(RECORDED).unwrap()).unwrap()
    }

    #[test]
    fn parses_a_recorded_answer() {
        let sn = recorded();
        assert_eq!((sn.state.as_str(), sn.decision.as_str(), sn.required), ("OPEN", "REVIEW_REQUIRED", Some(2)));
        assert_eq!(sn.requested, vec!["carol"]);
        assert_eq!(sn.threads[0].comments[0].line, Some(7));
        assert_eq!(sn.checks.len(), 3);
        assert_eq!(sn.checks[0].state, "failure");
        assert_eq!(sn.checks[0].text, "high risk: 1/2 approvals; failing: Approvals");
        assert_eq!(sn.checks[2].state, "pending");
        assert_eq!(approvals(&sn), 1);
    }

    #[test]
    fn feedback_is_detected_and_deduped() {
        let sn = recorded();
        let mut seen = HashSet::new();
        let items = feedback(&sn, "me", &seen);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["R1", "C1", "IC1"]);
        assert_eq!(items[1].loc, "a.rs:7");
        seen.extend(items.iter().map(|i| i.id.clone()));
        assert!(feedback(&sn, "me", &seen).is_empty());
    }

    #[test]
    fn our_own_messages_and_resolved_threads_are_not_feedback() {
        let mut sn = Snapshot {
            comments: vec![c("a", "me")],
            reviews: vec![Review { id: "r".into(), author: "me".into(), state: "CHANGES_REQUESTED".into(), ..Default::default() }],
            threads: vec![thread(true, vec![c("t1", "bob")]), thread(false, vec![c("t2", "bob"), c("t3", "me")])],
            ..Default::default()
        };
        assert!(feedback(&sn, "me", &HashSet::new()).is_empty());
        // a new reviewer message after our reply is feedback again
        sn.threads[1].comments.push(c("t4", "bob"));
        let f = feedback(&sn, "me", &HashSet::new());
        assert_eq!(f.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec!["t4"]);
    }

    #[test]
    fn red_checks_never_send_back() {
        let mut sn = recorded();
        sn.reviews.clear();
        sn.threads.clear();
        sn.comments.clear();
        assert!(sn.checks.iter().any(|c| c.state == "failure"));
        assert!(feedback(&sn, "me", &HashSet::new()).is_empty());
        let t = status_text(&sn, "me", &WatchState::default());
        assert!(t.contains("- red: ai-review/pre-merge: high risk: 1/2 approvals; failing: Approvals"), "{t}");
        assert!(t.contains("approvals 0/2 (REVIEW_REQUIRED)"));
    }

    #[test]
    fn rerequest_only_when_every_conversation_of_the_reviewer_is_answered() {
        let st = WatchState::default();
        let mut sn = Snapshot {
            threads: vec![
                thread(false, vec![c("1", "bob"), c("2", "me")]),
                thread(false, vec![c("3", "bob")]),
                thread(false, vec![c("4", "ann"), c("5", "me")]),
            ],
            ..Default::default()
        };
        // bob has an unanswered thread; ann is fully answered
        assert_eq!(rerequest(&sn, "me", &st), vec!["ann"]);
        sn.threads[1].comments.push(c("6", "me"));
        assert_eq!(rerequest(&sn, "me", &st), vec!["bob", "ann"]);
        // PR comments count too
        sn.comments = vec![c("7", "bob")];
        assert_eq!(rerequest(&sn, "me", &st), vec!["ann"]);
        sn.comments.push(c("8", "me"));
        assert_eq!(rerequest(&sn, "me", &st), vec!["bob", "ann"]);
        // already requested on GitHub: not again
        sn.requested = vec!["bob".into()];
        assert_eq!(rerequest(&sn, "me", &st), vec!["ann"]);
        // already re-requested for exactly what they had written: not again
        let mut st2 = WatchState::default();
        st2.rerequested.insert("ann".into(), rerequest_key(&sn, "ann"));
        assert!(rerequest(&sn, "me", &st2).is_empty());
    }

    #[test]
    fn status_says_who_a_conversation_waits_on() {
        let sn = Snapshot {
            threads: vec![thread(false, vec![c("1", "bob")]), thread(false, vec![c("2", "ann"), c("3", "me")])],
            ..Default::default()
        };
        let t = status_text(&sn, "me", &WatchState::default());
        assert!(t.contains("open conversations: 2 (waiting on: ann 1, us 1)"), "{t}");
    }

    #[test]
    fn backoff_follows_retry_after_then_reset() {
        let r = |h: &[(&str, &str)], status| Resp {
            status,
            headers: h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: String::new(),
        };
        assert_eq!(backoff_secs(&r(&[("retry-after", "30")], 429), 1000), 30);
        assert_eq!(backoff_secs(&r(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1500")], 403), 1000), 500);
        assert_eq!(backoff_secs(&r(&[], 403), 1000), DEFAULT_BACKOFF);
        assert!(rate_limited(&r(&[("retry-after", "3")], 403)));
        assert!(!rate_limited(&r(&[], 403)));
    }

    #[test]
    fn crlf_answer_with_body_is_parsed() {
        let r = parse_http("HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"login\":\"me\"}");
        assert_eq!((r.status, r.body.as_str()), (200, "{\"login\":\"me\"}"));
    }

    #[test]
    fn no_login_answer_backs_off_ten_minutes() {
        let ok = Resp { status: 200, body: "garbage".into(), ..Default::default() };
        let api = Fake(Default::default(), vec![ok]);
        let mut wt = Watcher::default();
        assert_eq!(wt.me(&api, 1000), None);
        assert_eq!(wt.backoff_until, 1600);
    }

    #[test]
    fn http_output_is_parsed() {
        let r = parse_http("HTTP/2.0 304 Not Modified\r\nX-Poll-Interval: 90\r\nLast-Modified: Tue, 1 Jan 2030 00:00:00 GMT\r\n\r\n");
        assert_eq!(r.status, 304);
        assert_eq!(r.num("x-poll-interval"), Some(90));
        let r = parse_http("HTTP/2.0 200 OK\nx-ratelimit-remaining: 4999\n\n[{\"a\":1}]");
        assert_eq!((r.status, r.num("x-ratelimit-remaining"), r.body.as_str()), (200, Some(4999), "[{\"a\":1}]"));
    }

    #[test]
    fn switch_and_links() {
        assert!(enabled(None, None));
        assert!(!enabled(None, Some("off")));
        assert!(!enabled(Some("off"), Some("on")));
        assert!(enabled(Some("on"), Some("off")));
        let p = parse_pr_ref("Changed: https://github.com/acme/app/pull/42 (squash)").unwrap();
        assert_eq!((p.full().as_str(), p.number), ("acme/app", 42));
        assert!(parse_pr_ref("https://github.com/acme/app/issues/4").is_none());
        assert!(parse_pr_ref("no link").is_none());
    }

    struct Fake(std::cell::RefCell<Vec<String>>, Vec<Resp>);
    impl Api for Fake {
        fn call(&self, what: &str, _: Option<(&str, &str, u64)>, _: &[String]) -> Resp {
            let n = self.0.borrow().len();
            self.0.borrow_mut().push(what.to_string());
            self.1.get(n).cloned().unwrap_or_default()
        }
    }

    #[test]
    fn notifications_304_is_quiet_and_200_in_a_watched_repo_is_a_hit() {
        let w = vec![Watched { project: "p".into(), id: "T-1".into(), pr: PrRef { owner: "acme".into(), repo: "app".into(), number: 1 } }];
        let hdr = |k: &str, v: &str| HashMap::from([(k.to_string(), v.to_string())]);
        let first = Resp { status: 200, headers: hdr("last-modified", "X"), body: "[]".into() };
        let hit = Resp { status: 200, headers: hdr("x-poll-interval", "120"), body: r#"[{"repository":{"full_name":"acme/app"}}]"#.into() };
        let none = Resp { status: 304, ..Default::default() };
        let api = Fake(Default::default(), vec![first, none, hit]);
        let mut wt = Watcher::default();
        assert!(!wt.notified(&api, &w, 100)); // backlog
        assert!(!wt.notified(&api, &w, 200)); // 304
        assert!(wt.notified(&api, &w, 300)); // change in a watched repo
        assert_eq!(wt.next_poll, 420);
        // a 403 that is not a rate limit: notifications are not for this login, fall back to refresh
        let api = Fake(Default::default(), vec![Resp { status: 403, ..Default::default() }]);
        let mut wt = Watcher::default();
        assert!(!wt.notified(&api, &w, 100));
        assert_eq!(wt.notif_ok, Some(false));
        assert_eq!(wt.backoff_until, 0);
        // a rate limit backs off
        let api = Fake(Default::default(), vec![Resp { status: 429, headers: hdr("retry-after", "45"), body: String::new() }]);
        let mut wt = Watcher::default();
        wt.notified(&api, &w, 100);
        assert_eq!(wt.backoff_until, 145);
    }

    #[test]
    fn query_has_one_alias_per_pr() {
        let q = graphql_query(&[
            PrRef { owner: "a".into(), repo: "b".into(), number: 1 },
            PrRef { owner: "c".into(), repo: "d".into(), number: 2 },
        ]);
        assert!(q.contains("p0: repository(owner:\"a\",name:\"b\")") && q.contains("p1: repository(owner:\"c\""));
    }

    use std::path::PathBuf;
    fn tracker(name: &str) -> Tracker {
        let dir = std::env::temp_dir().join(format!("tf-prw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        std::fs::write(dir.join("tasks/T-1.md"), "---\nid: T-1\ntitle: \"t\"\nstatus: review\noutcome: success\n---\n\n## Summary\nChanged: https://github.com/acme/app/pull/9\n\n## Questions\n\n## History\n").unwrap();
        let pc = tf_core::Card::parse(PathBuf::from("PROJECT.md"), "---\nname: x\n---\n").unwrap();
        Tracker::load(tf_core::store::Project { name: "x".into(), dir, path: None, card: pc }).unwrap()
    }
    fn watched() -> Watched {
        Watched { project: "x".into(), id: "T-1".into(), pr: PrRef { owner: "acme".into(), repo: "app".into(), number: 9 } }
    }

    #[test]
    fn feedback_sends_the_task_back_once() {
        let mut t = tracker("fb");
        save_state(&t, "T-1", &WatchState { baselined: true, ..Default::default() });
        let api = Fake(Default::default(), vec![]);
        let sn = recorded();
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "todo");
        let fb = c.section("Review feedback").unwrap();
        assert!(fb.contains("bob · u/C1 a.rs:7: rename this") && fb.contains("eve"), "{fb}");
        assert!(c.section("PR status").unwrap().contains("- red: ai-review/pre-merge"));
        // the same PR state again, task back in Review: nothing new, no second send-back
        t.get_mut("T-1").unwrap().front.set_raw("status", "review");
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "review");
        assert!(api.0.borrow().is_empty());
    }

    #[test]
    fn red_checks_alone_leave_the_task_in_review() {
        let mut t = tracker("red");
        let mut sn = recorded();
        sn.reviews.clear();
        sn.threads.clear();
        sn.comments.clear();
        apply(&Fake(Default::default(), vec![]), &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "review");
    }

    #[test]
    fn answered_reviewer_is_re_requested_once() {
        let mut t = tracker("rr");
        let mut sn = Snapshot { state: "OPEN".into(), ..Default::default() };
        sn.threads = vec![thread(false, vec![c("1", "bob"), c("2", "me")])];
        let ok = Resp { status: 201, ..Default::default() };
        let api = Fake(Default::default(), vec![ok]);
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(api.0.borrow().len(), 1);
        assert!(t.get("T-1").unwrap().section("History").unwrap().contains("re-requested review from bob"));
        assert!(t.get("T-1").unwrap().section("PR status").is_some());
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(api.0.borrow().len(), 1);
    }

    #[test]
    fn merged_is_done_and_closed_needs_input() {
        let mut t = tracker("merged");
        let sn = Snapshot { state: "MERGED".into(), ..Default::default() };
        apply(&Fake(Default::default(), vec![]), &watched(), &mut t, &sn, "me").unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!((c.status().as_str(), c.front.get("delivered").as_deref()), ("done", Some("yes")));
        let mut t = tracker("closed");
        let sn = Snapshot { state: "CLOSED".into(), ..Default::default() };
        apply(&Fake(Default::default(), vec![]), &watched(), &mut t, &sn, "me").unwrap();
        let c = t.get("T-1").unwrap();
        assert_eq!(c.status(), "needs_input");
        assert!(c.section("Questions").unwrap().contains("closed without being merged"));
    }

    #[test]
    fn first_poll_baselines_what_was_already_there() {
        let mut t = tracker("base");
        let api = Fake(Default::default(), vec![]);
        let mut sn = recorded();
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        // old comments, threads and reviews: nothing sent back
        assert_eq!(t.get("T-1").unwrap().status(), "review");
        assert!(t.get("T-1").unwrap().section("Review feedback").is_none());
        assert!(load_state(&t, "T-1").baselined);
        // something new after the baseline is feedback
        sn.comments.push(c("NEW", "eve"));
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "todo");
        let fb = t.get("T-1").unwrap().section("Review feedback").unwrap();
        assert!(fb.contains("u/NEW") && !fb.contains("u/C1"), "{fb}");
    }

    #[test]
    fn bot_comments_are_noise_but_bot_threads_and_reviews_are_feedback() {
        let bot = |id: &str| Comment { bot: true, ..c(id, "deploy[bot]") };
        let mut sn = Snapshot { comments: vec![bot("pc")], ..Default::default() };
        assert!(feedback(&sn, "me", &HashSet::new()).is_empty());
        assert!(
            rerequest(&Snapshot { comments: vec![bot("pc"), c("m", "me")], ..Default::default() }, "me", &WatchState::default()).is_empty()
        );
        sn.threads = vec![thread(false, vec![Comment { bot: true, ..c("bt", "ai-review[bot]") }])];
        sn.reviews =
            vec![Review { id: "br".into(), author: "ai-review[bot]".into(), state: "CHANGES_REQUESTED".into(), ..Default::default() }];
        let ids: Vec<String> = feedback(&sn, "me", &HashSet::new()).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, vec!["br", "bt"]);
        // parsing: type Bot or a [bot] login
        let v: Value = serde_json::json!({"id":"1","author":{"login":"coverage","__typename":"Bot"}});
        assert!(comment(&v).bot);
        let v: Value = serde_json::json!({"id":"1","author":{"login":"x[bot]"}});
        assert!(comment(&v).bot);
        let v: Value = serde_json::json!({"id":"1","author":{"login":"bob","__typename":"User"}});
        assert!(!comment(&v).bot);
    }

    #[test]
    fn a_hung_gh_is_killed() {
        let started = std::time::Instant::now();
        let mut slow = Command::new("sleep");
        slow.arg("30");
        assert!(crate::adapters::gh::run_timeout(slow, std::time::Duration::from_millis(300)).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let mut quick = Command::new("echo");
        quick.arg("hi");
        assert_eq!(crate::adapters::gh::run_timeout(quick, std::time::Duration::from_secs(5)).unwrap(), b"hi\n");
        assert!(crate::adapters::gh::run_timeout(Command::new("/nonexistent/gh"), std::time::Duration::from_secs(1)).is_none());
    }

    #[test]
    fn a_failed_re_request_is_shown_and_retried() {
        let mut t = tracker("fail");
        let mut sn = Snapshot { state: "OPEN".into(), ..Default::default() };
        sn.threads = vec![thread(false, vec![c("1", "bob"), c("2", "me")])];
        let api = Fake(Default::default(), vec![Resp { status: 422, ..Default::default() }, Resp { status: 201, ..Default::default() }]);
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        let card = t.get("T-1").unwrap();
        assert!(card.section("PR status").unwrap().contains("re-request of bob failed"));
        assert!(!card.section("History").unwrap().contains("re-requested review"));
        assert!(load_state(&t, "T-1").rerequested.is_empty());
        // next poll: tried again, once, and now it is done
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(api.0.borrow().len(), 2);
        let card = t.get("T-1").unwrap();
        assert!(!card.section("PR status").unwrap().contains("failed"));
        assert!(card.section("PR status").unwrap().contains("re-requested: bob"));
        assert!(card.section("History").unwrap().contains("re-requested review from bob"));
    }

    // a review task: PR by "ann", me = "me"; my review R1 was made on commit c1
    const REVIEWED: &str = r#"{"state":"OPEN","author":{"login":"ann"},"reviewDecision":"REVIEW_REQUIRED","headRefOid":"c1",
      "reviewRequests":{"nodes":[]},
      "reviews":{"nodes":[{"id":"R1","state":"COMMENTED","body":"see threads","url":"u/R1","commit":{"oid":"c1"},"author":{"login":"me"}}]},
      "reviewThreads":{"nodes":[{"isResolved":false,"comments":{"nodes":[
          {"id":"M1","body":"why not a map?","url":"u/M1","path":"a.rs","line":3,"author":{"login":"me"}}]}}]},
      "comments":{"nodes":[]},"commits":{"nodes":[]}}"#;

    fn reviewed() -> Snapshot {
        parse_pr(&serde_json::from_str(REVIEWED).unwrap()).unwrap()
    }

    #[test]
    fn review_task_is_recognised_and_quiet_until_the_author_answers() {
        let sn = reviewed();
        assert_eq!((sn.author.as_str(), sn.reviews[0].commit.as_str()), ("ann", "c1"));
        assert!(reviewing(&sn, "me") && !reviewing(&sn, "ann") && !reviewing(&Snapshot::default(), "me"));
        assert!(rereview_keys(&sn, "me").is_empty());
        // no review of mine yet: nothing to re-review
        let mut none = sn.clone();
        none.reviews.clear();
        none.requested = vec!["me".into()];
        assert!(rereview_keys(&none, "me").is_empty());
    }

    #[test]
    fn each_trigger_is_a_key() {
        let mut sn = reviewed();
        sn.head = "c2".into();
        assert_eq!(rereview_keys(&sn, "me"), vec!["head:c2"]);
        sn.requested = vec!["me".into()];
        sn.threads[0].comments.push(c("A1", "ann"));
        assert_eq!(rereview_keys(&sn, "me"), vec!["head:c2", "rereq:R1", "A1"]);
        let txt = rereview_text(&sn, "me", &PrRef { owner: "acme".into(), repo: "app".into(), number: 9 }, &HashSet::new());
        assert!(txt.contains("compare/c1...c2") && txt.contains("ann NEW: text A1") && txt.contains("me: why not a map?"), "{txt}");
        // my own reply and a resolved thread are not triggers
        sn.threads[0].comments.push(c("M2", "me"));
        sn.threads.push(thread(true, vec![c("M3", "me"), c("A2", "ann")]));
        sn.head = "c1".into();
        sn.requested.clear();
        assert!(rereview_keys(&sn, "me").is_empty());
    }

    #[test]
    fn re_review_goes_back_once_and_merged_or_closed_is_done() {
        let mut t = tracker("rv");
        let api = Fake(Default::default(), vec![]);
        let mut sn = reviewed();
        apply(&api, &watched(), &mut t, &sn, "me").unwrap(); // baseline
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "review");
        sn.head = "c2".into();
        sn.threads[0].comments.push(c("A1", "ann"));
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        let card = t.get("T-1").unwrap();
        assert_eq!(card.status(), "todo");
        let rr = card.section("Re-review").unwrap();
        assert!(rr.contains("compare/c1...c2") && rr.contains("ann NEW: text A1"), "{rr}");
        assert!(card.section("Review feedback").is_none());
        // same state, back in Review: no second send-back; nothing asked of GitHub (no re-request)
        t.get_mut("T-1").unwrap().front.set_raw("status", "review");
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "review");
        assert!(api.0.borrow().is_empty());
        // closed unmerged: Done for a review task
        sn.state = "CLOSED".into();
        apply(&api, &watched(), &mut t, &sn, "me").unwrap();
        assert_eq!(t.get("T-1").unwrap().status(), "done");
    }
}
