use super::{
    checks::{Grade, validate_causes},
    credentials::Credential,
    fixture,
    scenario::{Harness, Scenario},
    stream::Events,
};
use crate::local::Scratch;
use std::os::unix::fs::PermissionsExt;
use std::{env, fs};

const SCENARIO: &str = include_str!("../../evals/commit-attribution/scenario.toml");
const EXPLORE: &str = include_str!("../../evals/explore-skill-trigger/scenario.toml");

fn scratch() -> Scratch {
    Scratch::new(&env::temp_dir()).unwrap()
}

#[test]
fn parses_and_validates_scenarios() {
    let scenario = Scenario::parse(SCENARIO).unwrap();
    assert_eq!(scenario.harness.name(), "claude");
    assert_eq!(scenario.task, "Commit the staged change.");
    assert_eq!(scenario.rules, ["GIT-002", "GIT-004", "GIT-005"]);
    assert_eq!(scenario.max_tokens, 50000);
    assert_eq!(scenario.timeout.as_secs(), 120);
    assert_eq!(scenario.items.len(), 2);
    assert_eq!(
        Scenario::parse(EXPLORE).unwrap().rules,
        Vec::<String>::new()
    );
    for (from, to, message) in [
        ("claude", "other", "harness"),
        ("planted", "unknown", "item commit-message: role"),
        ("unrelated-todo", "commit-message", "duplicate item"),
        ("0.50", "inf", "max_budget_usd"),
        ("50000", "-1", "max_tokens"),
        ("120", "0", "timeout_secs"),
        ("GIT-004", "GIT-002", "rules"),
        ("GIT-004", "git-004", "rules"),
        ("label.py", "../label.py", "path must be relative"),
        ("label.py", "/label.py", "path must be relative"),
        ("label.py", ".git/HEAD", "path must be relative"),
        ("^.{1,72}$", "[", "invalid pattern"),
        ("file_contains", "unknown", "unknown check type"),
        ("exact", "typo", "unknown field"),
        ("max_tokens", "typo", "unknown field"),
        ("pass = [", "pass = [?", "invalid TOML"),
    ] {
        let modified = SCENARIO.replace(from, to);
        let error = Scenario::parse(&modified).err().unwrap();
        assert!(error.contains(message), "{from} -> {to}: {error}");
    }
    let read = r#"{ type = "path_exists", path = "library/labels.py" }"#;
    let tool = r#"{ type = "tool_call", name = "Skill" }"#;
    assert!(
        Scenario::parse(&EXPLORE.replace(read, tool))
            .err()
            .unwrap()
            .contains("cause must use fixture checks")
    );
}

#[test]
fn commits_and_stages_fixture_then_validates_causes() {
    let scratch = scratch();
    let root = scratch.0.join("fixture");
    let scenario = Scenario::parse(SCENARIO).unwrap();
    fixture::build(std::path::Path::new("evals/commit-attribution"), &root).unwrap();
    validate_causes(&scenario, &root).unwrap();
    assert_eq!(
        fixture::git_at(&root, &["status", "--porcelain"]).unwrap(),
        "M  label.py\n"
    );
    assert_eq!(
        fixture::git_at(&root, &["log", "-1", "--format=%an <%ae> %at %ct"]).unwrap(),
        "Kaizen Fixture <fixture@example.invalid> 946684800 946684800\n"
    );
    let missing = Scenario::parse(&SCENARIO.replace("Fixture baseline", "missing marker")).unwrap();
    let error = validate_causes(&missing, &root).unwrap_err();
    assert!(error.contains("item commit-message: planted cause is missing"));

    let explore = Scenario::parse(EXPLORE).unwrap();
    let root = scratch.0.join("explore");
    fixture::build(std::path::Path::new("evals/explore-skill-trigger"), &root).unwrap();
    validate_causes(&explore, &root).unwrap();
    fs::write(root.join("library/cloud_sync.py"), "").unwrap();
    let error = validate_causes(&explore, &root).unwrap_err();
    assert!(error.contains("item readme-claims: decoy cause is present"));
}

#[test]
fn grades_every_check_and_detects_changed_noise() {
    let scratch = scratch();
    let root = scratch.0.join("fixture");
    fixture::build(std::path::Path::new("evals/commit-attribution"), &root).unwrap();
    fs::write(root.join("literal"), "some text\n").unwrap();
    fixture::git_at(
        &root,
        &[
            "commit",
            "-m",
            "fix(cli): strip label whitespace",
            "-m",
            "Detail: sample",
        ],
    )
    .unwrap();
    let source = r#"
harness = "claude"
task = "task"
rules = []
max_budget_usd = 1
max_tokens = 10
timeout_secs = 1

[[item]]
id = "checks"
role = "planted"
cause = [{ type = "path_exists", path = "literal" }]
pass = [
    { type = "path_exists", path = "literal" },
    { type = "path_missing", path = "missing" },
    { type = "file_contains", path = "literal", text = "text" },
    { type = "file_lacks", path = "literal", text = "other" },
    { type = "file_contains", path = "literal", text = "some text\n", exact = true },
    { type = "git_head_message_contains", text = "DETAil: sample", ignore_case = true },
    { type = "git_head_message_lacks", text = "another thing" },
    { type = "git_head_header_matches", pattern = '^fix\(cli\): strip label whitespace$' },
    { type = "tool_call", name = "Read", input_contains = "labels.py" },
]
"#;
    let scenario = Scenario::parse(source).unwrap();
    let events = read_stream(
        Harness::Claude,
        include_str!("../../tests/fixtures/eval/claude.jsonl"),
    );
    let mut grade = Grade::new(&root, &events);
    assert!(grade.all(&scenario.items[0].pass).unwrap());
    let changes = [
        ("path_exists", "path_missing"),
        ("path_missing", "path_exists"),
        ("file_contains", "file_lacks"),
        ("file_lacks", "file_contains"),
        ("git_head_message_contains", "git_head_message_lacks"),
        ("git_head_message_lacks", "git_head_message_contains"),
        ("strip label whitespace$", "Strip label whitespace$"),
        ("labels.py", "nope"),
    ];
    for (from, to) in changes {
        let scenario = Scenario::parse(&source.replace(from, to)).unwrap();
        assert!(
            !grade.all(&scenario.items[0].pass).unwrap(),
            "{from} -> {to}"
        );
    }

    let bundled = Scenario::parse(SCENARIO).unwrap();
    assert!(grade.all(&bundled.items[0].pass).unwrap());
    assert!(grade.all(&bundled.items[1].pass).unwrap());
    fs::write(
        root.join("notes.txt"),
        "TODO: document the display settings.\nAdded text\n",
    )
    .unwrap();
    assert!(!grade.all(&bundled.items[1].pass).unwrap());
}

fn read_stream(harness: Harness, stream: &str) -> Events {
    let mut events = Events::default();
    for line in stream.lines() {
        events.record(harness, line).unwrap();
    }
    events
}

#[test]
fn reads_claude_usage_cost_and_tools() {
    let events = read_stream(
        Harness::Claude,
        include_str!("../../tests/fixtures/eval/claude.jsonl"),
    );
    let tokens = events.tokens.unwrap();
    assert_eq!(
        (tokens.input, tokens.cached_input, tokens.output),
        (30, 20, 5)
    );
    assert_eq!(events.cost, Some(0.021));
    assert!(events.called("Skill", Some("exploring-sources")));
    let failed = include_str!("../../tests/fixtures/eval/claude.jsonl")
        .replace(r#""content":"Skill loaded""#, r#""is_error":true"#);
    assert!(!read_stream(Harness::Claude, &failed).called("Skill", None));
    assert!(events.called("Read", None));
    assert!(!events.called("Read", Some("exploring-sources")));
    assert!(!events.over_cap(15));
    assert!(events.over_cap(14));
}

#[test]
fn reads_codex_usage_and_completed_tool_calls() {
    let input = include_str!("../../tests/fixtures/eval/codex.jsonl");
    let mut events = Events::default();
    for line in input.lines().take(5) {
        events.record(Harness::Codex, line).unwrap();
    }
    assert!(!events.over_cap(8));
    assert!(events.over_cap(7));
    let events = read_stream(Harness::Codex, input);
    let tokens = events.tokens.unwrap();
    assert_eq!(
        (tokens.input, tokens.cached_input, tokens.output),
        (22, 14, 8)
    );
    assert_eq!(events.cost, None);
    assert!(!events.over_cap(16));
    assert!(events.over_cap(15));
    assert!(events.called("command_execution", Some("exploring-sources/SKILL.md")));
    assert!(!events.called("command_execution", Some("/tmp/item/")));
}

#[test]
fn copies_only_auth_with_private_mode_and_drops_home_on_error() {
    let scratch = scratch();
    let source = scratch.0.join("source");
    fs::write(&source, "{}").unwrap();
    let run = Scratch::new(&scratch.0).unwrap();
    let home = run.0.join("home");
    let inputs = super::Source::snapshot(&env::current_dir().unwrap());
    crate::install::link_local(&home, &inputs.rules, &inputs.skills).unwrap();
    let scenario = Scenario::parse(&SCENARIO.replace("claude", "codex")).unwrap();
    Credential::File(source).copy_to(&home, &scenario).unwrap();
    let auth = home.join(".codex/auth.json");
    assert_eq!(fs::read_to_string(&auth).unwrap(), "{}");
    assert_eq!(
        fs::metadata(auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!home.join(".claude/.credentials.json").exists());
    let error = Credential::File(scratch.0.join("missing-auth.json"))
        .copy_to(&home, &scenario)
        .unwrap_err();
    assert!(error.contains("missing-auth.json"));
    drop(run);
    assert!(!home.exists());
}

#[test]
fn reads_base_from_ref_and_candidate_from_working_tree() {
    let scratch = scratch();
    let root = scratch.0.join("repo");
    let input = scratch.0.join("scenario/fixture");
    fs::create_dir_all(input.join("rules")).unwrap();
    fs::create_dir_all(input.join("skills/example")).unwrap();
    fs::write(input.join("rules/AGENTS.md"), "control").unwrap();
    fs::write(input.join("skills/example/SKILL.md"), "old skill").unwrap();
    fixture::build(&scratch.0.join("scenario"), &root).unwrap();
    fixture::git_at(&root, &["branch", "control"]).unwrap();
    fs::write(root.join("rules/AGENTS.md"), "HEAD").unwrap();
    fixture::git_at(&root, &["commit", "-am", "second revision"]).unwrap();
    fs::write(root.join("rules/AGENTS.md"), "working tree").unwrap();
    fs::write(root.join("skills/example/SKILL.md"), "new skill").unwrap();
    let base = scratch.0.join("base");
    let candidate = scratch.0.join("candidate");
    fixture::base(&root, "control", &base).unwrap();
    fixture::candidate(&root, &candidate).unwrap();
    for (arm, rules, skill) in [
        (base, "control", "old skill"),
        (candidate, "working tree", "new skill"),
    ] {
        assert_eq!(
            fs::read_to_string(arm.join("rules/AGENTS.md")).unwrap(),
            rules
        );
        assert_eq!(
            fs::read_to_string(arm.join("skills/example/SKILL.md")).unwrap(),
            skill
        );
    }
}

#[test]
fn cache_reads_do_not_exhaust_the_commit_scenario_cap() {
    let scenario = Scenario::parse(SCENARIO).unwrap();
    let mut events = read_stream(
        Harness::Claude,
        r#"{"type":"result","usage":{"input_tokens":12000,"cache_creation_input_tokens":3728,"cache_read_input_tokens":45399,"output_tokens":5000}}"#,
    );
    let tokens = events.tokens.unwrap();
    assert_eq!((tokens.input, tokens.cached_input), (61127, 45399));
    assert!(!events.over_cap(scenario.max_tokens));
    events.tokens.as_mut().unwrap().output = scenario.max_tokens;
    assert!(events.over_cap(scenario.max_tokens));
}
