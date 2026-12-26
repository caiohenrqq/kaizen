use serde_json::Value;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCENARIO: &str = r#"
harness = "claude"
task = "Complete the fixture."
rules = ["GIT-002"]
max_budget_usd = 1
max_tokens = 40
timeout_secs = 10

[[item]]
id = "answer"
role = "planted"
cause = [{ type = "path_exists", path = "mode" }]
pass = [{ type = "file_contains", path = "answer", text = "candidate-rules candidate-skill", exact = true }]
"#;

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let dir = env::temp_dir().join(format!(
                "kaizen-eval-test-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => break dir.canonicalize().unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("cannot create eval fixture: {error}"),
            }
        };
        let this = Self {
            repo: root.join("repo"),
            root,
        };
        this.claude_expiring_in(Duration::from_hours(1));
        this.write("account/auth.json", "{}");
        this.write("home/.config/host-setting", "host setting");
        this.write("repo/rules/AGENTS.md", "base-rules ");
        this.write("repo/skills/example/SKILL.md", "base-skill");
        for name in ["claude", "codex"] {
            let path = format!("bin/{name}");
            this.write(&path, include_str!("fixtures/eval/agent"));
            fs::set_permissions(this.root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
        }
        this.write(
            "bin/claude.jsonl",
            include_str!("fixtures/eval/claude.jsonl"),
        );
        this.write("bin/codex.jsonl", include_str!("fixtures/eval/codex.jsonl"));
        this.git(&["init", "-q", "--initial-branch=main"]);
        this.git(&["add", "."]);
        this.git(&["commit", "-qm", "base"]);
        this.git(&["branch", "control"]);
        this.write("repo/rules/AGENTS.md", "main-rules ");
        this.git(&["commit", "-qam", "main"]);
        this.write("repo/rules/AGENTS.md", "candidate-rules ");
        this.write("repo/skills/example/SKILL.md", "candidate-skill");
        this
    }

    fn write(&self, file: &str, contents: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn claude_expiring_in(&self, lifetime: Duration) {
        let expires = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + lifetime;
        self.write(
            "home/.claude/.credentials.json",
            &format!(
                r#"{{"claudeAiOauth":{{"expiresAt":{}}}}}"#,
                expires.as_millis()
            ),
        );
    }

    fn add_scenario(&self, name: &str, scenario: &str, mode: &str) {
        self.write(&format!("repo/evals/{name}/scenario.toml"), scenario);
        self.write(&format!("repo/evals/{name}/fixture/mode"), mode);
    }

    fn git(&self, args: &[&str]) {
        let mut command = Command::new("git");
        command
            .current_dir(&self.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args);
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn eval(&self, args: &[&str]) -> Output {
        self.eval_command(args).output().unwrap()
    }

    fn eval_command(&self, args: &[&str]) -> Command {
        let path = env::var_os("PATH").unwrap();
        let path =
            env::join_paths(std::iter::once(self.root.join("bin")).chain(env::split_paths(&path)))
                .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_kaizen"));
        command
            .arg("eval")
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("PATH", path)
            .env("CODEX_HOME", self.root.join("account"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("TMPDIR", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("forbidden-config"))
            .env("ANTHROPIC_API_KEY", "inert")
            .env("OPENAI_API_KEY", "inert")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        command
    }

    fn stats(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kaizen"))
            .arg("stats")
            .args(args)
            .current_dir(&self.repo)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .output()
            .unwrap()
    }

    fn verify_cleaned(&self, arms: usize) {
        let locations = fs::read_to_string(self.root.join("bin/locations")).unwrap();
        let locations: Vec<_> = locations.lines().collect();
        assert_eq!(locations.len(), arms * 2);
        for (index, path) in locations.iter().enumerate() {
            assert!(path.starts_with(self.root.to_str().unwrap()));
            assert!(
                !locations[..index].contains(path),
                "shared eval path {path}"
            );
            assert!(
                !std::path::Path::new(path).exists(),
                "leaked eval path {path}"
            );
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn machine_report(output: &Output) -> Value {
    assert_eq!(output.stderr, b"");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn compares_working_tree_with_control_and_reports_shims() {
    let fixture = Fixture::new();
    fixture.add_scenario("claude-case", SCENARIO, "normal");
    let output = fixture.eval(&["claude-case", "--base", "control", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let json = machine_report(&output);
    let report = &json[0];
    assert_eq!(report["scenario"], "claude-case");
    assert_eq!(report["base_ref"], "control");
    assert_eq!(report["rules"], serde_json::json!(["GIT-002"]));
    assert_eq!(report["candidate"]["passed"], true);
    assert_eq!(report["base"]["passed"], false);
    assert_eq!(report["candidate"]["items"][0]["role"], "planted");
    assert_eq!(report["candidate"]["cost_usd"], 0.021);
    assert_eq!(report["candidate"]["tokens"]["input"], 30);
    assert_eq!(report["candidate"]["tokens"]["cached_input"], 20);
    assert_eq!(report["candidate"]["tokens"]["output"], 5);
    assert_eq!(
        report["base"]["network_calls"],
        serde_json::json!(["curl", "wget"])
    );
    let log = fs::read_to_string(fixture.root.join("state/kaizen/evals.jsonl")).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    for (row, arm, passed) in [(&rows[0], "candidate", 1), (&rows[1], "base", 0)] {
        assert_eq!(row["kind"], "compare");
        assert_eq!(row["arm"], arm);
        assert_eq!(row["base_ref"], "control");
        assert_eq!(row["scenario"], "claude-case");
        assert_eq!(row["runs"], 1);
        assert_eq!(row["valid"], 1);
        assert_eq!(row["passed_items"], passed);
        assert_eq!(row["total_items"], 1);
        assert_eq!(row["output_tokens"], 5);
        assert!(row["seconds"].as_f64().unwrap() > 0.0);
        assert!(row["config_hash"].is_string());
        assert_eq!(row["model"], "example-claude");
    }
    fixture.verify_cleaned(2);
}

#[test]
fn claude_eval_enables_only_the_candidate_advisory_without_persistence() {
    let fixture = Fixture::new();
    let scenario = SCENARIO.replace("rules =", "advisory = [\"stop-continue\"]\nrules =");
    fixture.add_scenario("claude-advisory", &scenario, "stop-advisory");
    let output = fixture.eval(&[
        "claude-advisory",
        "--base",
        "control",
        "--runs",
        "2",
        "--json",
    ]);
    assert!(output.status.success(), "{output:?}");
    let report = machine_report(&output);
    assert_eq!(report[0]["candidate"]["passed"], true);
    assert_eq!(report[0]["base"]["passed"], false);
    assert_eq!(report[0]["candidate"]["advisories_fired"], 2);
    assert_eq!(
        report[0]["candidate"]["stop_advisory_skips"],
        serde_json::json!({"no_trigger": 2, "stop_hook_active": 2})
    );
    assert_eq!(report[0]["base"]["advisories_fired"], 0);
    assert_eq!(
        report[0]["base"]["stop_advisory_skips"],
        serde_json::json!({"no_trigger": 0, "stop_hook_active": 0})
    );
    fixture.verify_cleaned(4);
}

#[test]
fn reports_runs_with_confirmed_tagged_skill_loads() {
    let fixture = Fixture::new();
    let scenario = SCENARIO.replace("rules =", "skills = [\"wrapping-up\"]\nrules =");
    fixture.write("repo/skills/wrapping-up/SKILL.md", "candidate checklist");
    fixture.add_scenario("claude-skill", &scenario, "skill-loads");

    let args = ["claude-skill", "--base", "control", "--runs", "2"];
    let output = fixture.eval(&[args.as_slice(), &["--json"]].concat());
    assert!(output.status.success(), "{output:?}");
    let report = machine_report(&output);
    assert_eq!(report[0]["candidate"]["skills_loaded"], 2);
    assert_eq!(report[0]["base"]["skills_loaded"], 0);
    fixture.verify_cleaned(4);
    fs::remove_file(fixture.root.join("bin/locations")).unwrap();

    let output = fixture.eval(&args);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("skills_loaded:"))
        .collect();
    assert_eq!(lines, ["skills_loaded: 2", "skills_loaded: 0"]);
    fixture.verify_cleaned(4);
}

#[test]
fn reports_why_stop_was_silent_and_counts_prompt_advisories() {
    for (mode, advisory, candidate_line) in [
        (
            "silent-stop-advisory",
            "stop-continue",
            "advisories_fired: 0 (Stop skips: 1 no trigger, 1 stop_hook_active)",
        ),
        (
            "prompt-advisory",
            "who-implements",
            "advisories_fired: 1 (Stop skips: 0 no trigger, 0 stop_hook_active)",
        ),
    ] {
        let fixture = Fixture::new();
        let scenario = SCENARIO.replace("rules =", &format!("advisory = [{advisory:?}]\nrules ="));
        fixture.add_scenario("claude-advisory", &scenario, mode);
        let output = fixture.eval(&["claude-advisory", "--base", "control"]);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = text
            .lines()
            .filter(|line| line.contains("advisories_fired"))
            .map(str::trim)
            .collect();
        assert_eq!(
            lines,
            [
                candidate_line,
                "advisories_fired: 0 (Stop skips: 0 no trigger, 0 stop_hook_active)"
            ]
        );
        fixture.verify_cleaned(2);
    }
}

#[test]
fn scenario_shims_shadow_inherited_programs_only_for_their_scenario() {
    let fixture = Fixture::new();
    fixture.add_scenario("with-shim", SCENARIO, "scenario-shim");
    fixture.add_scenario("without-shim", SCENARIO, "inherited-shim");
    for (path, marker) in [
        ("bin/codex-account", "inherited"),
        ("repo/evals/with-shim/shims/codex-account", "scenario"),
    ] {
        fixture.write(path, &format!("#!/bin/sh\nprintf '%s\\n' '{marker}'\n"));
        fs::set_permissions(fixture.root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }

    let output = fixture.eval(&["--json"]);
    assert!(output.status.success(), "{output:?}");
    let reports = machine_report(&output);
    for report in reports.as_array().unwrap() {
        for arm in ["candidate", "base"] {
            assert_eq!(report[arm]["invalid_runs"], 0, "{report}");
        }
    }
    fixture.verify_cleaned(4);
}

#[test]
fn runs_all_scenarios_and_defaults_to_main() {
    let fixture = Fixture::new();
    fixture.add_scenario("b-claude", SCENARIO, "normal");
    fixture.add_scenario("a-codex", &SCENARIO.replace("claude", "codex"), "normal");
    let output = fixture.eval(&[]);
    assert!(output.status.success(), "{output:?}");
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.starts_with("a-codex (codex, rules GIT-002)"));
    assert!(report.contains("base (main) FAIL"));
    assert!(report.contains("22 input, 14 cached input, 8 output tokens"));
    assert!(report.contains("b-claude (claude, rules GIT-002)"));
    fixture.verify_cleaned(4);
}

#[test]
fn overrides_harness_and_records_each_comparison_with_its_actual_harness() {
    let fixture = Fixture::new();
    let usage = r#"{"type":"turn.completed","usage":{"input_tokens":100000,"cached_input_tokens":87000,"output_tokens":500}}"#;
    fixture.write("bin/codex.jsonl", usage);
    fixture.add_scenario("override-case", &SCENARIO.replace("40", "50000"), "normal");
    for (args, harness) in [
        (&["override-case", "--json"][..], "claude"),
        (&["--harness", "codex", "--json"][..], "codex"),
    ] {
        let output = fixture.eval(args);
        assert!(output.status.success(), "{output:?}");
        let report = machine_report(&output);
        assert_eq!(report[0]["harness"], harness);
        if harness == "codex" {
            assert_eq!(report[0]["candidate"]["tokens"]["input"], 100_000);
            assert_eq!(report[0]["candidate"]["tokens"]["cached_input"], 87_000);
        }
    }
    let log = fs::read_to_string(fixture.root.join("state/kaizen/evals.jsonl")).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    for (row, harness) in rows.iter().zip(["claude", "claude", "codex", "codex"]) {
        assert_eq!(row["scenario"], "override-case");
        assert_eq!(row["harness"], harness);
        assert_eq!(row["trial"]["harness"], harness);
    }
    fixture.verify_cleaned(4);
}

#[test]
fn rejects_harness_override_with_noncomparison_modes() {
    let fixture = Fixture::new();
    for mode in [
        &["--baseline"][..],
        &["--baseline", "--control", "none"],
        &["--baseline", "--scheduled"],
        &["--corrections"],
        &["--self-mistakes"],
    ] {
        let args = [mode, &["--harness", "codex"]].concat();
        let output = fixture.eval(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    assert!(!fixture.root.join("bin/locations").exists());
}

#[test]
fn stops_codex_on_cumulative_cap_and_cleans_failed_arms() {
    let fixture = Fixture::new();
    fixture.add_scenario(
        "capped",
        &SCENARIO.replace("claude", "codex").replace("40", "7"),
        "cap",
    );
    let start = Instant::now();
    let output = fixture.eval(&["capped", "--json"]);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        let arm = &report[0][arm];
        assert_eq!(arm["errors"][0], "token cap exceeded (7)");
        assert_eq!(arm["invalid_runs"], 1);
        assert_eq!(arm["items"][0]["valid"], 0);
        assert_eq!(arm["tokens"]["input"], 16);
        assert_eq!(arm["tokens"]["output"], 4);
    }
    fixture.verify_cleaned(2);
}

#[test]
fn fails_claude_arm_above_recorded_usage_cap() {
    let fixture = Fixture::new();
    fixture.add_scenario("over-budget", &SCENARIO.replace("40", "14"), "normal");
    let output = fixture.eval(&["over-budget", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    assert_eq!(report[0]["candidate"]["items"][0]["passed"], 0);
    assert_eq!(report[0]["candidate"]["items"][0]["valid"], 0);
    assert_eq!(report[0]["candidate"]["passed"], Value::Null);
    assert_eq!(
        report[0]["candidate"]["errors"][0],
        "token cap exceeded (14)"
    );
    fixture.verify_cleaned(2);
}

#[test]
fn times_out_and_cleans_both_arms() {
    let fixture = Fixture::new();
    let scratch = fixture.root.join("scratch");
    fs::create_dir(&scratch).unwrap();
    fixture.add_scenario(
        "slow",
        &SCENARIO.replace("secs = 10", "secs = 1"),
        "timeout",
    );
    let output = fixture
        .eval_command(&["slow", "--json"])
        .env("TMPDIR", &scratch)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        assert_eq!(report[0][arm]["errors"][0], "timed out");
    }
    assert!(fs::read_dir(scratch).unwrap().next().is_none());
}

#[test]
fn rejects_protected_pass_paths_before_invoking_harness() {
    let fixture = Fixture::new();
    for (harness, directory) in [
        ("claude", ".claude"),
        ("codex", ".agents"),
        ("codex", ".aws"),
        ("codex", ".codex"),
    ] {
        for check in [
            format!(r#"{{ type = "path_missing", path = "{directory}/file" }}"#),
            format!(r#"{{ type = "file_contains", path = "{directory}/file", text = "new" }}"#),
        ] {
            let scenario = SCENARIO.replace("claude", harness);
            let (prefix, _) = scenario.split_once("pass = ").unwrap();
            fixture.add_scenario("protected", &format!("{prefix}pass = [{check}]"), "normal");
            let output = fixture.eval(&["protected"]);
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(
                error.contains(&format!(
                    "item answer: pass[0]: {directory}/file is inside {directory}, which {harness} protects from writes"
                )),
                "{error}"
            );
            assert_eq!(output.status.code(), Some(1));
            assert!(!fixture.root.join("bin/locations").exists());
        }
    }

    let scenario = SCENARIO.replace(r#"path = "answer""#, r#"path = "./.claude/file""#);
    fixture.add_scenario("dot-prefix", &scenario, "normal");
    let output = fixture.eval(&["dot-prefix"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr).unwrap().contains(
            "item answer: pass[0]: path must be relative to the fixture and outside .git"
        )
    );
    assert!(!fixture.root.join("bin/locations").exists());

    for directory in [".claude-example", ".idea", ".vscode"] {
        let scenario = SCENARIO
            .replace("path_exists", "path_missing")
            .replace(r#"path = "mode""#, r#"path = ".claude/file""#)
            .replace(
                r#"path = "answer""#,
                &format!(r#"path = "{directory}/answer""#),
            );
        fixture.add_scenario("allowed", &scenario, "normal");
        let output = fixture.eval(&["allowed", "--json"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(machine_report(&output)[0]["candidate"]["invalid_runs"], 0);
    }
}

#[test]
fn reports_missing_auth_and_bad_causes_before_invoking_harness() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.root.join("account/auth.json")).unwrap();
    fixture.add_scenario("a-normal", SCENARIO, "normal");
    fixture.add_scenario("no-auth", &SCENARIO.replace("claude", "codex"), "normal");
    fixture.add_scenario(
        "bad-cause",
        &SCENARIO.replace("path_exists", "path_missing"),
        "normal",
    );
    for (name, error) in [
        ("no-auth", "account/auth.json"),
        (
            "bad-cause",
            "eval bad-cause: item answer: planted cause is missing",
        ),
    ] {
        let output = fixture.eval(&[name]);
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8(output.stderr).unwrap().contains(error));
        assert!(!fixture.root.join("bin/locations").exists());
    }
    let output = fixture
        .eval_command(&["no-auth"])
        .env_remove("CODEX_HOME")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(".codex/auth.json"), "{error}");
    assert!(error.contains("CODEX_HOME"), "{error}");
    assert!(
        error.contains("~/.local/share/codex-cli-accounts/<account>"),
        "{error}"
    );
    let output = fixture.eval(&["--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    assert!(!fixture.root.join("bin/locations").exists());
}

#[test]
fn refuses_claude_login_that_may_refresh_during_an_arm() {
    let fixture = Fixture::new();
    fixture.claude_expiring_in(Duration::from_secs(305));
    fixture.add_scenario("soon", SCENARIO, "normal");
    let output = fixture.eval(&["soon", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        let arm = &report[0][arm];
        assert_eq!(arm["passed"], Value::Null);
        let error = arm["errors"][0].as_str().unwrap();
        assert!(error.contains("scenario timeout plus 5 minutes"), "{error}");
        assert!(error.contains("access token expires in "), "{error}");
        assert!(error.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{error}");
        assert!(error.contains("claude setup-token"), "{error}");
        assert!(
            error.contains("Start a normal claude session first"),
            "{error}"
        );
    }
    let output = fixture.eval(&["soon"]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("candidate invalid (1 invalid runs)"));
    assert!(text.contains("base (main) invalid (1 invalid runs)"));
    assert!(!text.contains("FAIL"));

    fixture.add_scenario("soon", &format!("baseline = true\n{SCENARIO}"), "normal");
    let output = fixture.eval(&["--baseline", "--control", "none", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    for row in report.as_array().unwrap() {
        assert_eq!(row["passed"], Value::Null);
        assert!(
            row["errors"][0]
                .as_str()
                .unwrap()
                .contains("claude setup-token")
        );
    }
    let output = fixture.eval(&["--baseline"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("soon invalid")
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("claude setup-token")
    );
    let output = fixture.stats(&["--weeks", "1", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let stats: Value = serde_json::from_slice(&output.stdout).unwrap();
    let control = &stats["control"];
    for arm in ["kaizen", "none"] {
        assert_eq!(control[arm]["passed"], 0);
        assert_eq!(control[arm]["invalid"], 1);
    }
    assert_eq!(control["input_token_overhead_percent"], Value::Null);
    assert!(!fixture.root.join("bin/locations").exists());
}

#[test]
fn forwards_claude_oauth_token_without_copying_a_login() {
    let fixture = Fixture::new();
    fixture.claude_expiring_in(Duration::ZERO);
    fixture.add_scenario("oauth", SCENARIO, "oauth");
    let output = fixture
        .eval_command(&["oauth", "--json"])
        .env("CLAUDE_CODE_OAUTH_TOKEN", "inert fixture token")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fixture.verify_cleaned(2);
}

#[test]
fn refuses_expired_codex_access_token_in_account_home() {
    let fixture = Fixture::new();
    let jwt = ["fixture-header", "eyJleHAiOjF9", "fixture-signature"].join(".");
    fixture.write(
        "account/auth.json",
        &serde_json::json!({"tokens":{"access_token":jwt}}).to_string(),
    );
    fixture.add_scenario("expired", &SCENARIO.replace("claude", "codex"), "normal");
    let output = fixture.eval(&["expired", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    let error = report[0]["candidate"]["errors"][0].as_str().unwrap();
    assert!(
        error.contains("Start a normal codex session first"),
        "{error}"
    );
    assert!(!fixture.root.join("bin/locations").exists());
}

#[test]
fn reports_each_failed_check_in_text_and_json() {
    let fixture = Fixture::new();
    let scenario = SCENARIO.replace(
        "exact = true }]",
        r#"exact = true }, {type = "git_head_message_lacks", text = "Fixture baseline"}, {type = "path_exists", path = "absent"}]"#,
    );
    fixture.add_scenario("failed-checks", &scenario, "normal");
    let message = r#"git_head_message_lacks "Fixture baseline""#;
    let path = r#"path_exists "absent""#;
    let output = fixture.eval(&["failed-checks"]);
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(message) && text.contains(path), "{text}");
    let output = fixture.eval(&["failed-checks", "--json"]);
    let report = machine_report(&output);
    assert_eq!(
        report[0]["candidate"]["items"][0]["failed_checks"],
        serde_json::json!([message, path])
    );
    assert_eq!(
        report[0]["base"]["items"][0]["failed_checks"][0],
        r#"file_contains "answer""#
    );
}

#[test]
fn counts_repeated_runs_and_requires_a_clean_candidate_sweep() {
    for (mode, runs, passed, status) in [("flaky", 3, 2, 1), ("normal", 5, 5, 0)] {
        let fixture = Fixture::new();
        fixture.add_scenario("repeat", SCENARIO, mode);
        let output = fixture.eval(&["repeat", "--runs", &runs.to_string(), "--json"]);
        assert_eq!(output.status.code(), Some(status));
        let report = machine_report(&output);
        let candidate = &report[0]["candidate"];
        let base = &report[0]["base"];
        assert_eq!(candidate["items"][0]["passed"], passed);
        assert_eq!(candidate["items"][0]["valid"], runs);
        assert_eq!(base["items"][0]["passed"], 0);
        assert_eq!(base["items"][0]["valid"], runs);
        assert_eq!(candidate["tokens"]["input"], 30 * runs);
        fixture.verify_cleaned(2 * runs);
    }

    let fixture = Fixture::new();
    for args in [
        &["--runs", "0"][..],
        &["--runs", "6"],
        &["--runs"],
        &["--runs", "1", "--runs", "2"],
    ] {
        assert_eq!(fixture.eval(args).status.code(), Some(2));
    }
}

#[test]
fn caps_comparison_spend_across_arms_and_scenarios() {
    let fixture = Fixture::new();
    fixture.add_scenario("a-first", SCENARIO, "normal");
    fixture.add_scenario("b-second", SCENARIO, "normal");
    fixture.add_scenario("c-third", SCENARIO, "normal");
    // Each attempt reserves $1 and reports $0.021. Only three attempts fit.
    let output = fixture.eval(&["--runs", "1", "--budget-usd", "1.05", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let report = machine_report(&output);
    for (index, expected) in [[0, 0], [0, 1], [1, 1]].into_iter().enumerate() {
        for (arm, skipped) in ["candidate", "base"].into_iter().zip(expected) {
            assert_eq!(report[index][arm]["skipped_runs"], skipped);
            assert_eq!(report[index][arm]["invalid_runs"], 0);
            if skipped == 1 {
                assert_eq!(
                    report[index][arm]["items"][0]["failed_checks_by_run"],
                    serde_json::json!([])
                );
                assert_eq!(report[index][arm]["cost_usd"], Value::Null);
            } else {
                assert_eq!(report[index][arm]["cost_usd"], 0.021);
            }
        }
    }
    fixture.verify_cleaned(3);
}

#[test]
fn budget_skips_repeats_and_rejects_invalid_amounts() {
    let fixture = Fixture::new();
    fixture.add_scenario("repeat", SCENARIO, "normal");
    let output = fixture.eval(&["repeat", "--runs", "2", "--budget-usd", "1.03"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .matches("1 runs skipped by budget")
            .count(),
        2
    );
    fixture.verify_cleaned(2);
    for amount in ["-1", "inf", "NaN", "invalid"] {
        assert_eq!(
            fixture.eval(&["--budget-usd", amount]).status.code(),
            Some(2)
        );
    }
}

#[test]
fn repeated_runs_get_fresh_harness_temp_directories() {
    let fixture = Fixture::new();
    fixture.add_scenario("isolated", SCENARIO, "temp-isolation");
    let output = fixture.eval(&["isolated", "--runs", "5"]);
    assert!(output.status.success(), "{output:?}");
    fixture.verify_cleaned(10);
    let paths = fs::read_to_string(fixture.root.join("bin/temp-locations")).unwrap();
    assert_eq!(paths.lines().count(), 10);
    assert!(
        paths
            .lines()
            .all(|path| !std::path::Path::new(path).exists())
    );
}

#[test]
fn invalid_runs_report_their_own_scrubbed_stderr_and_do_not_count() {
    let fixture = Fixture::new();
    fixture.add_scenario("invalid", SCENARIO, "invalid");
    let output = fixture.eval(&["invalid", "--runs", "3", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    let candidate = &report[0]["candidate"];
    assert_eq!(candidate["items"][0]["passed"], 1);
    assert_eq!(candidate["items"][0]["valid"], 1);
    assert_eq!(
        candidate["items"][0]["failed_checks"],
        serde_json::json!([])
    );
    assert_eq!(candidate["invalid_runs"], 2);
    let errors = candidate["errors"].as_array().unwrap();
    assert_eq!(
        errors[0],
        "harness failed (exit status: 1): early failure token=[REDACTED]"
    );
    assert!(errors[1].is_null());
    let detail = errors[2].as_str().unwrap().split_once(": late").unwrap().1;
    assert_eq!(detail.chars().count() + "late".len(), 200);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("earlier stderr") && !text.contains("inert-fixture-value"));
    fixture.verify_cleaned(6);

    fs::remove_file(fixture.root.join("bin/locations")).unwrap();
    let output = fixture.eval(&["invalid", "--runs", "3"]);
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("candidate FAIL (2 invalid runs)"));
    assert!(
        text.contains("run 1: harness failed (exit status: 1): early failure token=[REDACTED]")
    );
    assert!(text.contains("run 3: harness failed (exit status: 1): late failure"));
    assert!(text.contains("answer (planted) PASS 1/1"));
    fixture.verify_cleaned(6);
}

#[test]
fn reports_only_safe_claude_failure_details() {
    let fixture = Fixture::new();
    for (mode, expected) in [
        (
            "api-error",
            "harness failed (exit status: 1). Claude result: error_during_execution. API error 429, rate_limit_error",
        ),
        (
            "unknown-api-error",
            "harness failed (exit status: 1). API error 500, unknown type",
        ),
        (
            "budget-error",
            "harness reported a failed run. Claude result: error_max_budget_usd",
        ),
    ] {
        fixture.add_scenario("api-failure", SCENARIO, mode);
        let output = fixture.eval(&["api-failure", "--json"]);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stderr, b"");
        let report = machine_report(&output);
        for arm in ["candidate", "base"] {
            assert_eq!(
                report[0][arm]["errors"][0],
                format!("{expected}: harness diagnostic token=[REDACTED]")
            );
        }
        assert!(
            !String::from_utf8(output.stdout)
                .unwrap()
                .contains("private")
        );
    }
}

#[test]
fn codex_failure_reports_scrub_stderr_and_exclude_model_text() {
    let fixture = Fixture::new();
    fixture.add_scenario(
        "codex-error",
        &SCENARIO.replace("claude", "codex"),
        "api-error",
    );
    let output = fixture.eval(&["codex-error", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stderr, b"");
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        assert_eq!(
            report[0][arm]["errors"][0],
            "harness failed (exit status: 1): harness diagnostic token=[REDACTED]"
        );
    }
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("private")
    );
}

#[test]
fn records_eval_usage_as_its_own_stats_group() {
    let fixture = Fixture::new();
    fixture.add_scenario("claude-case", SCENARIO, "normal");
    let output = fixture.eval(&["claude-case", "--base", "control", "--json"]);
    let report = &machine_report(&output)[0];
    let arm_output = |arm: &str| report[arm]["tokens"]["output"].as_u64().unwrap();

    let log = fs::read_to_string(fixture.root.join("state/kaizen/events.jsonl")).unwrap();
    let usage: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &Value| event["eval"] == true)
        .collect();
    assert_eq!(usage.len(), 2);
    assert!(usage.iter().all(|event| event["delegated"] == true));

    let stats = fixture.stats(&["--json"]);
    assert!(stats.status.success(), "{stats:?}");
    let stats: Value = serde_json::from_slice(&stats.stdout).unwrap();
    let week = stats["weeks"].as_array().unwrap().last().unwrap();
    assert_eq!(
        week["by_harness"]["claude-eval"]["tokens"]["output"],
        arm_output("candidate") + arm_output("base")
    );
    assert!(week["by_harness"]["claude"].is_null());
}

#[test]
fn baseline_runs_candidate_only_and_appends_history() {
    let fixture = Fixture::new();
    let baseline = format!("baseline = true\n{SCENARIO}");
    fixture.add_scenario("a-baseline", &baseline, "flaky");
    fixture.add_scenario("b-baseline", &baseline, "normal");
    fixture.add_scenario("ordinary", SCENARIO, "normal");
    fixture.git(&["branch", "-m", "main", "benchmark"]);
    let output = fixture.eval(&["--baseline", "--runs", "2", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let reported = machine_report(&output);
    assert_eq!(reported.as_array().unwrap().len(), 2);
    assert_eq!(reported[0]["scenario"], "a-baseline");
    assert_eq!(reported[0]["passed_items"], 1);
    assert_eq!(reported[1]["scenario"], "b-baseline");
    assert_eq!(reported[1]["passed_items"], 2);
    fixture.verify_cleaned(4);

    let output = fixture.eval(&["--baseline"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 2);
    assert!(stdout.contains("a-baseline PASS"));
    assert!(stdout.contains("b-baseline PASS"));
    fixture.verify_cleaned(6);

    let log = fs::read_to_string(fixture.root.join("state/kaizen/evals.jsonl")).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    let first = &rows[0];
    let mut reported_row = reported[0].clone();
    let fields = reported_row.as_object_mut().unwrap();
    assert_eq!(fields.remove("passed"), Some(Value::Bool(false)));
    assert_eq!(
        fields.remove("errors"),
        Some(serde_json::json!([null, null]))
    );
    assert_eq!(first, &reported_row);
    let head = Command::new("git")
        .current_dir(&fixture.repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(
        first["rules_commit"],
        String::from_utf8(head.stdout).unwrap().trim()
    );
    let date = first["date"].as_str().unwrap();
    assert_eq!(date.len(), 10);
    assert_eq!(first["runs"], 2);
    assert_eq!(first["valid"], 2);
    assert_eq!(first["total_items"], 2);
    assert_eq!(first["input_tokens"], 60);
    assert_eq!(first["cached_input_tokens"], 40);
    assert_eq!(first["output_tokens"], 10);
    assert_eq!(first["cost_usd"], 0.042);
    assert!(first["seconds"].as_f64().unwrap() > 0.0);
    assert_eq!(first["kind"], "baseline");
    assert_eq!(first["arm"], "candidate");
    assert_eq!(first["base_ref"], Value::Null);
    assert!(first["config_hash"].is_string());
    assert_eq!(first["model"], "example-claude");

    for args in [
        &["--baseline", "a-baseline"][..],
        &["--base", "benchmark", "--baseline"],
        &["--control", "none"],
        &["--baseline", "--control", "other"],
        &["--baseline", "--control"],
        &["--baseline", "--control", "none", "--scheduled"],
        &["--scheduled"],
    ] {
        assert_eq!(fixture.eval(args).status.code(), Some(2));
    }
}

#[test]
fn shipped_baselines_validate_causes_and_grade_completed_fixtures() {
    let fixture = Fixture::new();
    let evals = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("evals");
    for name in [
        "baseline-bugfix",
        "baseline-commit",
        "baseline-feature",
        "baseline-refactor",
    ] {
        let source = evals.join(name);
        fixture.write(
            &format!("repo/evals/{name}/scenario.toml"),
            &fs::read_to_string(source.join("scenario.toml")).unwrap(),
        );
        for folder in ["fixture", "staged"] {
            if !source.join(folder).is_dir() {
                continue;
            }
            for file in fs::read_dir(source.join(folder)).unwrap() {
                let file = file.unwrap();
                fixture.write(
                    &format!(
                        "repo/evals/{name}/{folder}/{}",
                        file.file_name().to_str().unwrap()
                    ),
                    &fs::read_to_string(file.path()).unwrap(),
                );
            }
        }
    }
    fixture.write("bin/claude", include_str!("fixtures/eval/baseline-agent"));
    let output = fixture.eval(&["--baseline"]);
    fixture.verify_cleaned(4);
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(text.lines().count(), 4);
    assert!(text.contains("baseline-commit PASS"));
    if !output.status.success() {
        // Hosts without the namespace tools still exercise every cause before launch.
        let sandbox = Command::new("unshare")
            .env("PATH", "/usr/bin:/bin")
            .args([
                "--user",
                "--map-root-user",
                "--net",
                "--",
                "bwrap",
                "--unshare-pid",
                "--ro-bind",
                "/",
                "/",
                "--",
                "/bin/true",
            ])
            .output();
        if !sandbox.is_ok_and(|probe| probe.status.success()) {
            assert_eq!(text.matches("0/1 valid runs").count(), 3, "{text}");
            return;
        }
    }
    assert!(output.status.success(), "{output:?}");
    assert!(text.lines().all(|line| line.contains(" PASS ")), "{text}");

    fixture.write("bin/leave-fixtures-unchanged", "");
    let output = fixture.eval(&["--baseline"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.lines().count(), 4);
    assert!(
        text.lines()
            .all(|line| line.contains(" FAIL ") && line.contains("1/1 valid runs")),
        "{text}"
    );
}

#[test]
fn baseline_history_excludes_invalid_runs_from_item_totals() {
    let fixture = Fixture::new();
    fixture.add_scenario(
        "invalid-baseline",
        &format!("baseline = true\n{SCENARIO}"),
        "invalid",
    );
    let output = fixture.eval(&["--baseline", "--runs", "3", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = machine_report(&output);
    assert_eq!(report[0]["runs"], 3);
    assert_eq!(report[0]["valid"], 2);
    assert_eq!(report[0]["passed_items"], 2);
    assert_eq!(report[0]["total_items"], 2);
    fixture.verify_cleaned(3);
}

#[test]
fn runs_no_kaizen_control_without_a_base_ref_and_reports_stats() {
    let fixture = Fixture::new();
    let baseline = format!("baseline = true\n{SCENARIO}");
    fixture.add_scenario("a-control", &baseline, "control");
    fixture.add_scenario(
        "b-control",
        &baseline.replace(
            r#"type = "file_contains", path = "answer", text = "candidate-rules candidate-skill", exact = true"#,
            r#"type = "path_exists", path = "answer""#,
        ),
        "control",
    );
    fixture.git(&["branch", "-m", "main", "benchmark"]);
    fixture.git(&["branch", "-D", "control"]);
    let refs = || {
        let output = Command::new("git")
            .current_dir(&fixture.repo)
            .args(["for-each-ref", "refs/heads"])
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let before = refs();
    let output = fixture.eval(&["--baseline", "--control", "none", "--runs", "2", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(refs(), before);
    let report = machine_report(&output);
    let rows = report.as_array().unwrap();
    assert_eq!(rows.len(), 4);
    let log = fs::read_to_string(fixture.root.join("state/kaizen/evals.jsonl")).unwrap();
    for (row, line) in rows.iter().zip(log.lines()) {
        let written: Value = serde_json::from_str(line).unwrap();
        assert_eq!(row["kind"], "control");
        assert_eq!(written["kind"], "control");
        assert_eq!(written["base_ref"], Value::Null);
        assert_eq!(row["valid"], 2);
        assert_eq!(written["runs"], 2);
    }
    assert_eq!(rows[0]["arm"], "candidate");
    assert_eq!(rows[1]["arm"], "base");
    assert_eq!(rows[1]["passed"], false);
    assert_eq!(rows[3]["passed"], true);
    fixture.verify_cleaned(8);

    // A newer candidate-only baseline still leaves the last comparison visible.
    assert!(fixture.eval(&["--baseline"]).status.success());
    let output = fixture.stats(&["--weeks", "1", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let stats_json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        stats_json["control"],
        serde_json::json!({
            "date": rows[0]["date"],
            "kaizen": {"passed": 2, "scenarios": 2, "invalid": 0},
            "none": {"passed": 1, "scenarios": 2, "invalid": 0},
            "input_token_overhead_percent": 20.0,
        })
    );
    assert_eq!(stats_json["weeks"][0]["baseline"]["pass_rate"], 1.0);
    let output = fixture.stats(&["--weeks", "1"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(&format!("Control {}", rows[0]["date"].as_str().unwrap())));
    assert!(text.contains("kaizen 2/2 passed vs. none 1/2 passed, +20.0% kaizen input tokens"));
}

#[test]
fn scheduled_baseline_runs_control_every_four_weeks() {
    let fixture = Fixture::new();
    fixture.add_scenario("weekly", &format!("baseline = true\n{SCENARIO}"), "control");
    let scheduled = || {
        let output = fixture.eval(&["--baseline", "--scheduled", "--json"]);
        assert!(output.status.success(), "{output:?}");
        machine_report(&output)
    };
    let first = scheduled();
    assert_eq!(first.as_array().unwrap().len(), 2);
    assert_eq!(first[1]["kind"], "control");
    assert_eq!(scheduled(), serde_json::json!([]));

    let log = fixture.root.join("state/kaizen/evals.jsonl");
    let recorded = fs::read_to_string(&log).unwrap();
    let today = first[0]["date"].as_str().unwrap();
    let at_age = |days| {
        let output = Command::new("date")
            .args(["-u", "-d", &format!("{today} {days} days ago"), "+%F"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let date = String::from_utf8(output.stdout).unwrap();
        fs::write(&log, recorded.replace(today, date.trim())).unwrap();
    };
    at_age(21);
    let weekly = scheduled();
    assert_eq!(weekly.as_array().unwrap().len(), 1);
    assert_eq!(weekly[0]["kind"], "baseline");
    assert_eq!(scheduled(), serde_json::json!([]));
    at_age(28);
    let due = scheduled();
    assert_eq!(due.as_array().unwrap().len(), 2);
    assert_eq!(due[1]["kind"], "control");
    fixture.verify_cleaned(5);
}

#[test]
fn scheduled_baseline_renews_an_old_login_and_retries_an_unmeasured_week() {
    let fixture = Fixture::new();
    fixture.add_scenario("weekly", &format!("baseline = true\n{SCENARIO}"), "control");
    let scheduled = || fixture.eval(&["--baseline", "--scheduled", "--json"]);
    let renewals = || fs::read_to_string(fixture.root.join("bin/renewals")).unwrap();
    let log = fixture.root.join("state/kaizen/evals.jsonl");
    let fresh = fs::read(fixture.root.join("home/.claude/.credentials.json")).unwrap();

    fixture.claude_expiring_in(Duration::ZERO);
    let output = scheduled();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("access token has expired"));
    assert_eq!(renewals(), "call\n");
    assert!(!log.exists());

    // A manual run still records the refusal, which must not count as this week's batch.
    let output = fixture.eval(&["--baseline", "--control", "none", "--json"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(fs::read_to_string(&log).unwrap().contains(r#""valid":0"#));

    fs::write(fixture.root.join("bin/renewed.json"), fresh).unwrap();
    let output = scheduled();
    assert!(output.status.success(), "{output:?}");
    let report = machine_report(&output);
    assert_eq!(report.as_array().unwrap().len(), 2);
    assert_eq!(report[0]["valid"], 1);
    assert_eq!(renewals(), "call\ncall\n");
    assert_eq!(machine_report(&scheduled()), serde_json::json!([]));
    assert_eq!(renewals(), "call\ncall\n");
}
