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
            .env("TMPDIR", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("forbidden-config"))
            .env("ANTHROPIC_API_KEY", "inert")
            .env("OPENAI_API_KEY", "inert")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        command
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
    fixture.verify_cleaned(2);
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
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        let arm = &report[0][arm];
        assert_eq!(arm["error"], "token cap exceeded (7)");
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
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    assert_eq!(report[0]["candidate"]["items"][0]["passed"], true);
    assert_eq!(report[0]["candidate"]["passed"], false);
    assert_eq!(report[0]["candidate"]["error"], "token cap exceeded (14)");
    fixture.verify_cleaned(2);
}

#[test]
fn times_out_and_cleans_both_arms() {
    let fixture = Fixture::new();
    fixture.add_scenario(
        "slow",
        &SCENARIO.replace("secs = 10", "secs = 1"),
        "timeout",
    );
    let output = fixture.eval(&["slow", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    assert_eq!(report[0]["candidate"]["error"], "timed out");
    assert_eq!(report[0]["base"]["error"], "timed out");
    fixture.verify_cleaned(2);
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
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    for arm in ["candidate", "base"] {
        let error = report[0][arm]["error"].as_str().unwrap();
        assert!(error.contains("scenario timeout plus 5 minutes"), "{error}");
        assert!(
            error.contains("Start a normal claude session first"),
            "{error}"
        );
    }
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
    assert_eq!(output.status.code(), Some(1));
    let report = machine_report(&output);
    let error = report[0]["candidate"]["error"].as_str().unwrap();
    assert!(
        error.contains("Start a normal codex session first"),
        "{error}"
    );
    assert!(!fixture.root.join("bin/locations").exists());
}
