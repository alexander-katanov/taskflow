use super::*;

fn front(s: &str) -> Front {
    Front::from_lines(s.lines().map(String::from).collect())
}

#[test]
fn table_is_consistent() {
    for (i, s) in SETTINGS.iter().enumerate() {
        assert!(!SETTINGS[..i].iter().any(|o| o.key == s.key), "{} twice", s.key);
        if let (Some(d), ReadOnly::No) = (s.default, s.read_only) {
            validate(s.key, d).unwrap_or_else(|e| panic!("default of {}: {e}", s.key));
        }
        if let Some(d) = cell_default(s.key) {
            assert_eq!(s.default, Some(d));
        }
    }
    let d = |k: &str| find(k).unwrap().default.unwrap();
    assert_eq!(d("escalate_max_rounds"), DEFAULT_MAX_ROUNDS.to_string());
    assert_eq!(d("archive_after"), archive::DEFAULT_AFTER.to_string());
    assert_eq!(d("max_leads"), DEFAULT_MAX_LEADS.to_string());
}

#[test]
fn validation() {
    assert_eq!(validate("lead_model", "claude-opus-4-1").unwrap(), "claude-opus-4-1");
    assert_eq!(validate("worker_tools_off", "WebFetch, Skill").unwrap(), "[WebFetch, Skill]");
    assert_eq!(validate("repos", "").unwrap(), "[]");
    for (k, v) in [
        ("max_leads", "10"),
        ("lead_model", "gpt"),
        ("lead_tools_off", "Bash"),
        ("escalate", "opus:huge"),
        ("pr_watch", ""),
        ("main_cmd", "a\nb"),
        ("repos", "a#b"),
        ("machine", "a..b"),
        ("accounts", "x"),
    ] {
        assert!(validate(k, v).is_err(), "{k}={v:?}");
    }
    let e = validate("pr", "sk-secret").unwrap_err().to_string();
    assert!(e.contains("on | off") && !e.contains("sk-secret"), "{e}");
    let e = lookup_spec("sk-ant-123ABC", true).unwrap_err().to_string();
    assert!(e.contains("allowed") && !e.contains("sk-ant"), "{e}");
}

#[test]
fn effective_keeps_resolution_rules() {
    let cfg = "pr_watch: off\nworker_tools_off: WebFetch\nescalate: off\n";
    let f = front("pr_watch:\nescalate:\nworker_tools_off:\n");
    let e = effective("pr_watch", Some(&f), cfg);
    assert_eq!((e.value.as_deref(), e.source), (Some("off"), Source::General));
    let e = effective("escalate", Some(&f), cfg);
    assert_eq!((e.value.as_deref(), e.source), (Some(""), Source::Project));
    let e = effective("reviewer_tools_off", Some(&front("")), cfg);
    assert_eq!((e.source, e.via.as_deref()), (Source::General, Some("worker_tools_off")));
    let e = effective("reviewer_tools_off", Some(&f), "reviewer_tools_off: Skill\n");
    assert_eq!(e.value.as_deref(), Some("Skill"));
    // project-only keys never read config.yml
    let e = effective("lead_model", Some(&front("")), "lead_model: haiku\n");
    assert_eq!((e.value.as_deref(), e.source), (Some("opus"), Source::Default));
}

#[test]
fn project_set_unset_keeps_the_rest() {
    let mut f = front("# mine\nname: x   # c\nother: 1\nmax_leads: 1 # two?\ndelivery:\n  before_review: [a]  # b\nz: 1\n");
    project_set(&mut f, "max_leads", "3").unwrap();
    project_set(&mut f, "delivery.after_accept", "[deploy, notify]").unwrap();
    project_set(&mut f, "delivery.before_review", "[]").unwrap();
    assert_eq!(
        f.lines(),
        [
            "# mine",
            "name: x   # c",
            "other: 1",
            "max_leads: 3 # two?",
            "delivery:",
            "  before_review: []  # b",
            "  after_accept: [deploy, notify]",
            "z: 1"
        ]
    );
    project_unset(&mut f, "delivery.before_review");
    project_unset(&mut f, "max_leads");
    assert_eq!(f.lines(), ["# mine", "name: x   # c", "other: 1", "delivery:", "  after_accept: [deploy, notify]", "z: 1"]);
    let mut f = front("a: 1\n");
    project_set(&mut f, "delivery.after_accept", "[x]").unwrap();
    assert_eq!(f.get_nested_list("delivery", "after_accept"), ["x"]);
    for v in ["claude --x \"a b\" #1", "C:\\tmp\\x: y", "'q'", "[x]"] {
        project_set(&mut f, "main_cmd", v).unwrap();
        assert_eq!(f.get("main_cmd").as_deref(), Some(v));
    }
}

#[test]
fn config_set_unset_keeps_the_rest() {
    let old = "# head\nfoo: 1\nstats_repo: a  # where\naccounts:\n  - name: a\n    token: keychain:x\n";
    let new = general_set(old, "stats_repo", "git@h:o/r.git").unwrap();
    assert_eq!(new, old.replace("stats_repo: a  #", "stats_repo: git@h:o/r.git  #"));
    assert_eq!(config_set(&new, "stats_repo", None), "# head\nfoo: 1\naccounts:\n  - name: a\n    token: keychain:x\n");
    assert!(general_set(old, "stats_repo", "a#b").is_err());
    assert!(general_set(old, "stats_repo", "\"a\"").is_err());
}

#[test]
fn masking() {
    let m = mask("GH_TOKEN=abc API_KEY='x y' claude --client-secret=zz https://u:pw@h/r https://ghp_1@h git@h:o/r");
    assert_eq!(m, "GH_TOKEN=*** API_KEY=*** claude --client-secret=*** https://***@h/r https://***@h git@h:o/r");
    let m = mask("x --api-key a1 --token 'b 2' --client-secret c3 --db-password  d4 -H \"Authorization: Bearer e5\" --key f6");
    assert_eq!(m, "x --api-key *** --token *** --client-secret *** --db-password  *** -H \"Authorization: Bearer ***\" --key ***");
    // a flag without a value, and flags that only look alike
    assert_eq!(mask("--token --verbose --monkey banana --keys k"), "--token --verbose --monkey banana --keys k");
}
