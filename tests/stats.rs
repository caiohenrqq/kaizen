use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

    fn infinitary_db(&self) -> PathBuf {
        self.root.join("config/infinitary/firstmate.db")
    }

    /// The CLI under test and the fixture's own sqlite3 resolve on one path.
    fn path(&self) -> std::ffi::OsString {
        std::env::join_paths([self.root.clone(), PathBuf::from("/usr/bin")]).unwrap()
    }

    fn sqlite(&self, sql: &str) -> String {
        fs::create_dir_all(self.root.join("config/infinitary")).unwrap();
        let output = Command::new("sqlite3")
            .env("PATH", self.path())
            .args(["-batch", "-init", "/dev/null"])
            .arg(self.infinitary_db())
            .arg(sql)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_kaizen"))
            .arg("stats")
            .args(args)
            .output()
            .unwrap()
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("PATH", self.path());
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn advisory_only_config_keeps_github_counts_optional() {
    let fixture = Fixture::new();
    fs::write(
        fixture.root.join("config/kaizen/config.toml"),
        "advisory = [\"stop-continue\"]\n",
    )
    .unwrap();
    let output = fixture.run(&["--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, b"".as_slice());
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
    assert_eq!(report["schema_version"], 4);
    let weeks = report["weeks"].as_array().unwrap();
    assert_eq!(weeks.len(), 4);
    assert_eq!(
        weeks[0],
        json!({
            "week": fixture.date(3, "+%G-W%V"),
            "local": {
                "sessions": 0, "corrections": 0, "failure_loops": 0, "self_mistakes": 0, "compactions": 0,
                "per_10_sessions": {"corrections": null, "failure_loops": null, "compactions": null},
            },
            "by_harness": {}, "by_repository": {}, "github": null,
            "friction_per_10_sessions": null,
        })
    );
    assert_eq!(weeks[1]["week"], fixture.date(2, "+%G-W%V"));
    assert_eq!(
        weeks[1]["local"],
        json!({
            "sessions": 2, "corrections": 1, "failure_loops": 1, "self_mistakes": 0, "compactions": 1,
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
    assert_eq!(weeks[1]["friction_per_10_sessions"], 5.0);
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
    assert_eq!(week["friction_per_10_sessions"], 0.0);
    assert_eq!(week["by_harness"]["codex"], week["local"]);
    let delegated = &week["by_harness"]["codex-delegated"];
    assert_eq!(delegated["sessions"], 1);
    assert_eq!(delegated["compactions"], 1);
    assert_eq!(delegated["per_10_sessions"]["compactions"], 10.0);
    assert_eq!(week["by_repository"]["sample-repo"]["sessions"], 2);
}

#[test]
fn ignores_legacy_vote_events_in_json_and_text() {
    let fixture = Fixture::new();
    fixture.with_events();
    let reports = |fixture: &Fixture| {
        [["--json"].as_slice(), &[]].map(|args| {
            let output = fixture.run(args);
            assert!(output.status.success(), "{:?}", output.stderr);
            output.stdout
        })
    };
    let expected = reports(&fixture);
    let mut events = fs::OpenOptions::new()
        .append(true)
        .open(fixture.root.join("state/kaizen/events.jsonl"))
        .unwrap();
    for event in [
        json!({
            "timestamp": fixture.monday * 1000,
            "harness": "codex",
            "repo": "sample-repo",
            "signal": "vote",
            "rule_id": "DOC-002",
            "value": 1,
        }),
        json!({"signal": "vote"}),
    ] {
        writeln!(events, "{event}").unwrap();
    }

    assert_eq!(reports(&fixture), expected);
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
    assert_eq!(weeks[0]["friction_per_10_sessions"], 15.0);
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

// The columns kaizen reads from Infinitary's published v_usage_v1 and
// v_tasks_v1 views. The token counts are real ledger readings.
const INFINITARY_SCHEMA: &str = "PRAGMA journal_mode=WAL;
CREATE TABLE v_usage_v1 (id INTEGER, at INTEGER, task_id TEXT, title TEXT, provider TEXT,
    model TEXT, input INTEGER, output INTEGER, cache_read INTEGER, cache_write INTEGER);
CREATE TABLE v_tasks_v1 (task_id TEXT, status TEXT, repo_name TEXT);
INSERT INTO v_tasks_v1 VALUES ('t-done', 'done', 'sample-repo'),
    ('t-dropped', 'dropped', 'sample-repo'), ('t-open', 'active', 'sample-repo');";

fn infinitary_calls(fixture: &Fixture, rows: &[&str]) {
    let at = fixture.monday * 1000;
    for row in rows {
        let row = row.replace("@AT@", &at.to_string());
        fixture.sqlite(&format!("INSERT INTO v_usage_v1 VALUES ({row});"));
    }
}

fn current_week(fixture: &Fixture) -> Value {
    let output = fixture.run(&["--json", "--weeks", "1"]);
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    report["weeks"][0].clone()
}

fn usage(calls: u32, tasks: u32, [input, cached, written, output]: [u64; 4]) -> Value {
    json!({
        "calls": calls, "calls_missing_counts": 0, "tasks": tasks,
        "tokens": {"input": input, "cached_input": cached,
                   "cache_creation_input": written, "output": output},
    })
}

// Intent: import Infinitary's recorded usage after tasks finish, apart from the
// CLI totals, without duplicates on a rerun and without content or titles.
#[test]
fn imports_finished_infinitary_usage_once_and_apart_from_cli_totals() {
    let fixture = Fixture::new();
    fixture.with_events();
    let without = current_week(&fixture);
    fixture.sqlite(INFINITARY_SCHEMA);
    infinitary_calls(
        &fixture,
        &[
            "1, @AT@, 'firstmate', 'private title', 'openai-codex', 'gpt-6.2-sol', 529, 20, 41243, 0",
            "2, @AT@, 't-done', 'private title', 'anthropic-claude', 'claude-haiku-5-5', 2, 6, 600, 1466",
            "3, @AT@, 't-dropped', 'private title', 'anthropic-claude', 'claude-opus-5-5', 96, 56992, 4152254, 142234",
            "4, @AT@, 't-open', 'private title', 'anthropic-claude', 'claude-sonnet-5-5', 22, 7920, 552153, 62438",
        ],
    );
    let source = fs::read(fixture.infinitary_db()).unwrap();

    let mut week = current_week(&fixture);
    assert_eq!(current_week(&fixture), week);
    let usage_week = week.as_object_mut().unwrap().remove("infinitary").unwrap();
    assert_eq!(week, without);
    assert_eq!(
        usage_week["by_role"],
        json!({
            "first_mate": usage(1, 0, [41_772, 41_243, 0, 20]),
            "crew": usage(2, 2, [4_296_652, 4_152_854, 143_700, 56_998]),
        })
    );
    assert_eq!(
        usage_week["by_repository"],
        json!({"sample-repo": usage(2, 2, [4_296_652, 4_152_854, 143_700, 56_998])})
    );
    assert_eq!(
        usage_week["by_model"]["anthropic-claude/claude-haiku-5-5"],
        usage(1, 1, [2068, 600, 1466, 6])
    );
    assert_eq!(fs::read(fixture.infinitary_db()).unwrap(), source);
    let kept = fixture.root.join("state/kaizen/infinitary.jsonl");
    assert!(!fs::read_to_string(&kept).unwrap().contains("private title"));
    assert_eq!(
        fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The open task finishes, and a replaced ledger reuses id 1 later.
    fixture.sqlite("UPDATE v_tasks_v1 SET status = 'done' WHERE task_id = 't-open';");
    fixture.sqlite("DELETE FROM v_usage_v1 WHERE id < 4;");
    infinitary_calls(
        &fixture,
        &[
            "1, @AT@ + 1, 'Reply checks', NULL, 'openai-codex', 'gpt-6.2-sol', NULL, NULL, NULL, NULL",
        ],
    );
    let week = current_week(&fixture);
    let roles = &week["infinitary"]["by_role"];
    assert_eq!(roles["first_mate"]["calls"], 1);
    assert_eq!(roles["crew"]["calls"], 3);
    assert_eq!(roles["crew"]["tasks"], 3);
    assert_eq!(roles["other"]["calls"], 1);
    assert_eq!(roles["other"]["calls_missing_counts"], 1);

    let text = String::from_utf8(fixture.run(&["--weeks", "1"]).stdout).unwrap();
    assert!(text.contains(
        "Infinitary role \"first_mate\"  records 1, tasks 0, input 41772, cached 41243, output 20"
    ));
}

// Intent: an incompatible or unreadable Infinitary database leaves normal
// kaizen use undisturbed.
#[test]
fn incompatible_infinitary_database_warns_and_keeps_the_report() {
    let fixture = Fixture::new();
    fixture.with_events();
    fixture.sqlite(INFINITARY_SCHEMA);
    infinitary_calls(
        &fixture,
        &["1, @AT@, 'firstmate', NULL, 'openai-codex', 'gpt-6.2-sol', 529, 20, 41243, 0"],
    );
    let before = current_week(&fixture);
    fixture.sqlite("DROP TABLE v_usage_v1;");

    let output = fixture.run(&["--json", "--weeks", "1"]);
    assert!(output.status.success(), "{output:?}");
    let warning = String::from_utf8(output.stderr).unwrap();
    assert!(
        warning.contains("Infinitary usage was not imported"),
        "{warning}"
    );
    assert!(warning.contains("v_usage_v1"), "{warning}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["weeks"][0], before);

    fs::write(
        fixture.root.join("state/kaizen/infinitary.jsonl"),
        "not json\n",
    )
    .unwrap();
    let week = current_week(&fixture);
    assert!(week.get("infinitary").is_none());
    assert_eq!(week["local"], before["local"]);
}

// Intent: an import that hangs must not take `kaizen stats` with it.
#[test]
fn a_hung_sqlite3_leaves_stats_with_the_kept_usage() {
    let fixture = Fixture::new();
    fixture.sqlite(INFINITARY_SCHEMA);
    infinitary_calls(
        &fixture,
        &["1, @AT@, 'firstmate', NULL, 'openai-codex', 'gpt-6.2-sol', 529, 20, 41243, 0"],
    );
    let before = current_week(&fixture);
    let stand_in = fixture.root.join("sqlite3");
    fs::write(&stand_in, "#!/bin/sh\nexec sleep 60\n").unwrap();
    fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o700)).unwrap();

    let started = SystemTime::now();
    let output = fixture.run(&["--json", "--weeks", "1"]);
    assert!(started.elapsed().unwrap().as_secs() < 30);
    assert!(output.status.success(), "{output:?}");
    let warning = String::from_utf8(output.stderr).unwrap();
    assert!(warning.contains("sqlite3 (10 s limit) failed"), "{warning}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["weeks"][0], before);
}

// Intent: overlapping runs must not drop each other's kept records.
#[test]
fn a_run_that_finds_the_kept_file_locked_reports_but_does_not_replace_it() {
    let fixture = Fixture::new();
    fixture.sqlite(INFINITARY_SCHEMA);
    infinitary_calls(
        &fixture,
        &["1, @AT@, 'firstmate', NULL, 'openai-codex', 'gpt-6.2-sol', 529, 20, 41243, 0"],
    );
    current_week(&fixture);
    let kept = fixture.root.join("state/kaizen/infinitary.jsonl");
    let saved = fs::read(&kept).unwrap();
    infinitary_calls(
        &fixture,
        &["2, @AT@, 'firstmate', NULL, 'openai-codex', 'gpt-6.2-sol', 126, 350, 70551, 0"],
    );

    let lock = fs::File::open(fixture.root.join("state/kaizen/infinitary.lock")).unwrap();
    lock.lock().unwrap();
    let week = current_week(&fixture);
    assert_eq!(week["infinitary"]["by_role"]["first_mate"]["calls"], 2);
    assert_eq!(fs::read(&kept).unwrap(), saved);
    drop(lock);

    current_week(&fixture);
    assert_eq!(fs::read_to_string(&kept).unwrap().lines().count(), 2);
}

// Intent: a read of Infinitary's database blocks none of its writes, and delays
// its checkpoint no longer than the read's deadline.
#[test]
fn a_running_import_blocks_no_write_and_its_deadline_frees_the_checkpoint() {
    let fixture = Fixture::new();
    fixture.sqlite(INFINITARY_SCHEMA);
    // A view that yields no row and never ends keeps the read transaction open.
    fixture.sqlite(
        "DROP TABLE v_usage_v1; CREATE TABLE writes (n);
         CREATE VIEW v_usage_v1 AS
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n)
         SELECT x AS id, x AS at, 'firstmate' AS task_id, '' AS provider, '' AS model,
             0 AS input, 0 AS output, 0 AS cache_read, 0 AS cache_write
         FROM n WHERE x < 0;",
    );
    let write = || fixture.sqlite("INSERT INTO writes VALUES (1);");
    // The first column says whether a reader kept the checkpoint from finishing.
    let checkpoint_is_held = || {
        fixture
            .sqlite("PRAGMA wal_checkpoint(TRUNCATE);")
            .starts_with("1|")
    };

    std::thread::scope(|scope| {
        // `timeout` gives sqlite3 its own process group, so the watchdog kills a session.
        let stats = fixture
            .command("setsid")
            .arg(env!("CARGO_BIN_EXE_kaizen"))
            .args(["stats", "--json", "--weeks", "1"])
            .stdout(process::Stdio::null())
            .stderr(process::Stdio::piped())
            .spawn();
        let mut stats = stats.unwrap();
        let session = stats.id().to_string();
        // Fires when the bound passes, or when the sender drops at the end or on a panic.
        let (_done, finished) = mpsc::channel::<()>();
        scope.spawn(move || {
            let _ = finished.recv_timeout(Duration::from_secs(30));
            let _ = Command::new("pkill")
                .args(["-KILL", "-s", &session])
                .status();
        });

        loop {
            write();
            if checkpoint_is_held() {
                break;
            }
            assert!(
                stats.try_wait().unwrap().is_none(),
                "the read never started"
            );
        }
        write();

        let output = stats.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let warning = String::from_utf8(output.stderr).unwrap();
        assert!(warning.contains("(10 s limit) failed"), "{warning}");
        assert!(!checkpoint_is_held());
    });
}
