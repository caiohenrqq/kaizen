use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SECONDS_PER_WEEK: u64 = 7 * 86_400;
const EVENTS_MONDAY: u64 = 1_609_113_600_000;

struct Fixture {
    root: PathBuf,
    monday: u64,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let root = std::env::temp_dir().join(format!(
                "kaizen-stats-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("create test directory: {error}"),
            }
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let monday = now - (now + 3 * 86_400) % SECONDS_PER_WEEK;
        fs::create_dir_all(root.join("state/kaizen")).unwrap();
        fs::create_dir_all(root.join("config/kaizen")).unwrap();
        fs::create_dir(root.join("retro")).unwrap();
        fs::write(root.join("gh"), include_bytes!("fixtures/stats/gh")).unwrap();
        fs::set_permissions(root.join("gh"), fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, monday }
    }

    fn with_events(&self) {
        let mut events = fs::File::create(self.root.join("state/kaizen/events.jsonl")).unwrap();
        for line in include_str!("fixtures/stats/events.jsonl").lines() {
            let mut event: Value = serde_json::from_str(line).unwrap();
            let offset = event["timestamp"].as_u64().unwrap() - EVENTS_MONDAY;
            event["timestamp"] = json!((self.monday - 2 * SECONDS_PER_WEEK) * 1000 + offset);
            writeln!(events, "{event}").unwrap();
        }
    }

    fn date(&self, weeks_ago: u64, format: &str) -> String {
        let date = Command::new("date")
            .args(["-u", "-d"])
            .arg(format!("@{}", self.monday - weeks_ago * SECONDS_PER_WEEK))
            .arg(format)
            .output()
            .unwrap();
        assert!(date.status.success());
        String::from_utf8(date.stdout).unwrap().trim_end().into()
    }

    fn with_ledger(&self) {
        let current = self.date(0, "+%F");
        let previous = self.date(2, "+%F");
        fs::write(
            self.root.join("retro/ledger.tsv"),
            format!(
                "date\thash\tverdict\trule_id\tsummary\n\
             {previous}\t001\tcovered\tCODE-001\tSample summary\n\
             {previous}\t002\tnoise\t\tSample summary\n\
             {current}\t003\tcovered\tCODE-001\tSample summary\n\
             {current}\t004\tcovered\tCODE-001\tSample summary\n"
            ),
        )
        .unwrap();
    }

    fn with_github(&self) {
        fs::write(
            self.root.join("config/kaizen/config.toml"),
            "repos = [\"sample-owner/sample-repo\", \"SAMPLE-OWNER/sample-repo\"]\n",
        )
        .unwrap();
        for (name, source) in [
            ("github.json", include_str!("fixtures/stats/github.json")),
            (
                "github-next.json",
                include_str!("fixtures/stats/github-next.json"),
            ),
        ] {
            let fixture = source
                .replace("@CURRENT@", &self.date(0, "+%FT%TZ"))
                .replace("@TWO_WEEKS_AGO@", &self.date(2, "+%FT%TZ"))
                .replace("@OLD@", &self.date(4, "+%FT%TZ"));
            fs::write(self.root.join(name), fixture).unwrap();
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = std::env::join_paths([self.root.clone(), PathBuf::from("/usr/bin")]).unwrap();
        Command::new(env!("CARGO_BIN_EXE_kaizen"))
            .arg("stats")
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("PATH", path)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn reports_weekly_schema_with_missing_sources_and_zero_sessions() {
    let fixture = Fixture::new();
    fixture.with_events();
    let output = fixture.run(&["--json"]);
    assert!(output.status.success());
    let hint = String::from_utf8(output.stderr).unwrap();
    assert_eq!(hint.lines().count(), 1);
    assert!(hint.contains("config.toml"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 3);
    let weeks = report["weeks"].as_array().unwrap();
    assert_eq!(weeks.len(), 4);
    assert_eq!(
        weeks[0],
        json!({
            "week": fixture.date(3, "+%G-W%V"),
            "local": {
                "sessions": 0, "corrections": 0, "failure_loops": 0, "compactions": 0,
                "per_10_sessions": {"corrections": null, "failure_loops": null, "compactions": null},
            },
            "by_harness": {}, "by_repository": {}, "github": null, "votes": {},
            "friction_per_10_sessions": null,
        })
    );
    assert_eq!(weeks[1]["week"], fixture.date(2, "+%G-W%V"));
    assert_eq!(
        weeks[1]["local"],
        json!({
            "sessions": 2, "corrections": 1, "failure_loops": 1, "compactions": 1,
            "per_10_sessions": {"corrections": 5.0, "failure_loops": 5.0, "compactions": 5.0},
        })
    );
    assert_eq!(weeks[1]["by_harness"]["claude"]["sessions"], 1);
    assert_eq!(
        weeks[1]["by_harness"]["claude"]["per_10_sessions"]["failure_loops"],
        10.0
    );
    assert_eq!(weeks[1]["by_repository"][""]["compactions"], 1);
    assert_eq!(weeks[1]["by_repository"]["sample-repo"]["corrections"], 1);
    assert_eq!(weeks[1]["friction_per_10_sessions"], 10.0);
    assert_eq!(weeks[2]["local"]["corrections"], 0);
    assert_eq!(weeks[3]["local"]["corrections"], 1);
    assert_eq!(
        weeks[3]["local"]["per_10_sessions"]["corrections"],
        Value::Null
    );
    assert_eq!(weeks[3]["friction_per_10_sessions"], Value::Null);
    assert!(!fixture.root.join("calls").exists());
}

#[test]
fn reports_delegated_codex_separately_from_owner_totals() {
    let fixture = Fixture::new();
    let mut events = fs::File::create(fixture.root.join("state/kaizen/events.jsonl")).unwrap();
    for (signal, delegated) in [
        ("session_start", false),
        ("correction", false),
        ("session_start", true),
        ("compaction", true),
        ("session_end", true),
    ] {
        let mut event = json!({
            "timestamp": fixture.monday * 1000,
            "harness": "codex",
            "repo": "sample-repo",
            "signal": signal,
        });
        if delegated {
            event["delegated"] = json!(true);
        }
        writeln!(events, "{event}").unwrap();
    }

    let output = fixture.run(&["--json", "--weeks", "1"]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let week = &report["weeks"][0];
    assert_eq!(week["local"]["sessions"], 1);
    assert_eq!(week["local"]["compactions"], 0);
    assert_eq!(week["local"]["per_10_sessions"]["corrections"], 10.0);
    assert_eq!(week["friction_per_10_sessions"], 10.0);
    assert_eq!(week["by_harness"]["codex"], week["local"]);
    let delegated = &week["by_harness"]["codex-delegated"];
    assert_eq!(delegated["sessions"], 1);
    assert_eq!(delegated["compactions"], 1);
    assert_eq!(delegated["per_10_sessions"]["compactions"], 10.0);
    assert_eq!(week["by_repository"]["sample-repo"]["sessions"], 2);
}

#[test]
fn counts_owner_votes_per_rule_and_week_in_json_and_table() {
    let fixture = Fixture::new();
    let mut events = fs::File::create(fixture.root.join("state/kaizen/events.jsonl")).unwrap();
    for (weeks_ago, rule, value, delegated) in [
        (0, "DOC-002", 1, false),
        (0, "DOC-002", 1, false),
        (0, "DOC-002", -1, false),
        (0, "DOC-002", -1, true),
        (0, "CODE-001", -1, false),
        (1, "DOC-002", -1, false),
        (3, "DOC-002", 1, false),
    ] {
        let event = json!({
            "timestamp": (fixture.monday - weeks_ago * SECONDS_PER_WEEK) * 1000,
            "harness": "codex",
            "repo": "sample-repo",
            "delegated": delegated,
            "signal": "vote",
            "rule_id": rule,
            "value": value,
        });
        writeln!(events, "{event}").unwrap();
    }

    let output = fixture.run(&["--json", "--weeks", "2"]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let weeks = report["weeks"].as_array().unwrap();
    assert_eq!(weeks[0]["votes"], json!({"DOC-002": {"up": 0, "down": 1}}));
    assert_eq!(
        weeks[1]["votes"],
        json!({"CODE-001": {"up": 0, "down": 1}, "DOC-002": {"up": 2, "down": 1}})
    );
    assert_eq!(weeks[1]["by_harness"], json!({}));
    assert_eq!(weeks[1]["by_repository"], json!({}));

    let output = fixture.run(&["--weeks", "1"]);
    assert!(output.status.success());
    let table = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = table.lines().rev().take(3).collect();
    assert_eq!(
        rows[2].split_whitespace().collect::<Vec<_>>(),
        ["Votes", "Up", "Down"]
    );
    assert_eq!(
        rows[1].split_whitespace().collect::<Vec<_>>(),
        ["CODE-001", "0", "1"]
    );
    assert_eq!(
        rows[0].split_whitespace().collect::<Vec<_>>(),
        ["DOC-002", "2", "1"]
    );
}

#[test]
fn counts_prs_by_outcome_week_and_reads_ledger_and_github_pages() {
    let fixture = Fixture::new();
    fixture.with_events();
    fixture.with_ledger();
    fixture.with_github();
    let output = fixture.run(&["--json", "--weeks", "3"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr, b"");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let weeks = report["weeks"].as_array().unwrap();
    assert_eq!(weeks.len(), 3);
    assert_eq!(
        weeks[0]["github"],
        json!({
            "merged_prs": 1, "closed_unmerged_prs": 0, "fixup_commits": 2,
            "rework_rounds_per_merged_pr": 2.0, "ci_failed_prs": 1, "reverts": 1,
        })
    );
    assert_eq!(weeks[0]["friction_per_10_sessions"], 20.0);
    assert_eq!(weeks[0]["rule_counts"], json!({"CODE-001": 1}));
    assert_eq!(weeks[1]["rule_counts"], json!({}));
    assert_eq!(
        weeks[1]["github"]["rework_rounds_per_merged_pr"],
        Value::Null
    );
    assert_eq!(weeks[2]["rule_counts"], json!({"CODE-001": 2}));
    assert_eq!(
        weeks[2]["github"],
        json!({
            "merged_prs": 1, "closed_unmerged_prs": 1, "fixup_commits": 0,
            "rework_rounds_per_merged_pr": 0.0, "ci_failed_prs": 2, "reverts": 1,
        })
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("calls")).unwrap(),
        "initial\ncommits\nsuites\nnext\n"
    );
}

#[test]
fn plain_text_includes_the_weekly_trend_and_breakdowns() {
    let fixture = Fixture::new();
    fixture.with_events();
    fixture.with_ledger();
    let output = fixture.run(&["--weeks", "3"]);
    assert!(output.status.success());
    let table = String::from_utf8(output.stdout).unwrap();
    for text in [
        "Sessions",
        "Friction/10",
        "sample-repo",
        "claude",
        "CODE-001",
        "10.0",
    ] {
        assert!(table.contains(text), "{table}");
    }
    assert!(!table.contains("Sample summary"));
}

#[test]
fn totals_usage_in_the_week_of_capture_and_preserves_owner_friction() {
    let fixture = Fixture::new();
    let mut events = fs::File::create(fixture.root.join("state/kaizen/events.jsonl")).unwrap();
    for (weeks_ago, harness, delegated, retro, input) in [
        (0, "codex", false, false, 100),
        (0, "claude", false, false, 200),
        (0, "claude", true, false, 300),
        (0, "codex", true, false, 400),
        (0, "claude", true, true, 500),
        (1, "codex", false, false, 600),
    ] {
        writeln!(
            events,
            "{}",
            json!({
                "timestamp": (fixture.monday - weeks_ago * SECONDS_PER_WEEK) * 1000,
                "harness": harness,
                "repo": "sample-repo",
                "delegated": delegated,
                "retro": retro,
                "signal": if retro { "session_usage" } else { "session_end" },
                "tokens": {"input": input, "cached_input": 11, "cache_creation_input": 0,
                           "output": 23, "reasoning_output": 2},
            })
        )
        .unwrap();
    }
    let output = fixture.run(&["--weeks", "2", "--json"]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let previous = &report["weeks"][0];
    let current = &report["weeks"][1];
    assert_eq!(previous["local"]["tokens"]["input"], 600);
    assert_eq!(current["local"]["tokens"]["input"], 300);
    assert_eq!(current["local"]["tokens"]["cached_input"], 22);
    assert_eq!(current["local"]["sessions"], 0);
    assert!(current["friction_per_10_sessions"].is_null());
    assert_eq!(
        current["by_harness"]["claude-delegated"]["tokens"]["input"],
        300
    );
    assert_eq!(
        current["by_harness"]["codex-delegated"]["tokens"]["input"],
        400
    );
    assert_eq!(
        current["by_harness"]["claude-retro"]["tokens"]["input"],
        500
    );
    assert_eq!(
        current["by_repository"]["sample-repo"]["tokens"]["input"],
        1500
    );

    let table = fixture.run(&["--weeks", "1"]);
    assert!(
        String::from_utf8(table.stdout)
            .unwrap()
            .contains("claude-retro")
    );
}

#[test]
fn counts_only_new_usage_when_a_session_ends_again() {
    let fixture = Fixture::new();
    let mut events = fs::File::create(fixture.root.join("state/kaizen/events.jsonl")).unwrap();
    for (weeks_ago, input, output) in [(2, 100, 20), (1, 150, 30), (0, 150, 30), (0, 250, 80)] {
        writeln!(
            events,
            "{}",
            json!({
                "timestamp": (fixture.monday - weeks_ago * SECONDS_PER_WEEK) * 1000,
                "harness": "codex", "repo": null, "session_id": "sample",
                "signal": "session_end",
                "tokens": {"input": input, "cached_input": 0, "cache_creation_input": 0,
                           "output": output, "reasoning_output": 0},
            })
        )
        .unwrap();
    }
    let output = fixture.run(&["--weeks", "2", "--json"]);
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["weeks"][0]["local"]["tokens"]["input"], 50);
    assert_eq!(report["weeks"][1]["local"]["tokens"]["input"], 100);
    assert_eq!(report["weeks"][1]["local"]["tokens"]["output"], 50);
}

#[test]
fn reports_latest_baseline_batch_per_week() {
    let fixture = Fixture::new();
    let mut log = fs::File::create(fixture.root.join("state/kaizen/evals.jsonl")).unwrap();
    for (week, scenario, runs, valid, passed, total, input, output, cost) in [
        (1, "a", 1, 0, 0, 0, 10, 2, 0.25),
        (0, "a", 1, 1, 0, 1, 150, 30, 0.50),
        (0, "b", 1, 1, 0, 1, 110, 30, 0.50),
        (0, "a", 3, 1, 1, 2, 50, 10, 0.25),
        (0, "b", 1, 1, 2, 2, 15, 5, 0.25),
    ] {
        let line = json!({
            "kind": "baseline", "arm": "candidate", "base_ref": null,
            "date": fixture.date(week, "+%F"), "rules_commit": "0".repeat(40),
            "scenario": scenario, "runs": runs, "valid": valid, "passed_items": passed,
            "total_items": total, "input_tokens": input, "cached_input_tokens": 5,
            "output_tokens": output, "cost_usd": cost, "seconds": 1.0,
        });
        writeln!(log, "{line}").unwrap();
    }
    for (week, kind, arm) in [(0, "compare", "candidate"), (2, "gate", "base")] {
        let line = json!({
            "kind": kind, "arm": arm, "base_ref": "main",
            "date": fixture.date(week, "+%F"), "rules_commit": "0".repeat(40),
            "scenario": "a", "runs": 1, "valid": 1, "passed_items": 0,
            "total_items": 1, "input_tokens": 100, "cached_input_tokens": 0,
            "output_tokens": 10, "cost_usd": 0.50, "seconds": 1.0,
        });
        writeln!(log, "{line}").unwrap();
    }
    let output = fixture.run(&["--weeks", "3", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let weeks = report["weeks"].as_array().unwrap();
    assert!(weeks[0].get("baseline").is_none());
    assert_eq!(
        weeks[1]["baseline"],
        json!({"pass_rate": null, "mean_tokens": 12.0, "mean_cost_usd": 0.25})
    );
    assert_eq!(
        weeks[2]["baseline"],
        json!({"pass_rate": 0.75, "mean_tokens": 20.0, "mean_cost_usd": 0.125})
    );

    let output = fixture.run(&["--weeks", "3"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches("Baseline ").count(), 2);
    assert!(text.contains("Baseline - pass, 12.0 tokens and $0.2500 per run"));
    assert!(text.contains("Baseline 75.0% pass, 20.0 tokens and $0.1250 per run"));
}
