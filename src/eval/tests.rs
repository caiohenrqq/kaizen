use super::{
    Arm, BuiltArm,
    checks::{Grade, validate_causes},
    credentials::Credential,
    fixture,
    history::{History, Kind, Side, log},
    load,
    scenario::{Harness, Scenario},
    stream::Events,
};
use crate::local::Scratch;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{env, fs};

const SCENARIO: &str = include_str!("../../evals/commit-attribution/scenario.toml");
const EXPLORE: &str = include_str!("../../evals/explore-skill-trigger/scenario.toml");

fn scratch() -> Scratch {
    Scratch::new(&env::temp_dir()).unwrap()
}

#[test]
fn reports_distinct_failed_checks_in_run_order_and_history() {
    let scenario = Scenario::parse(
        r#"
harness = "claude"
task = "Create two files."
rules = []
max_budget_usd = 0.5
max_tokens = 500
timeout_secs = 10

[[item]]
id = "files"
role = "planted"
cause = [{ type = "path_missing", path = "first" }]
pass = [
    { type = "path_exists", path = "first" },
    { type = "path_exists", path = "second" },
]
"#,
    )
    .unwrap();
    let mut arm = Arm::new(&scenario);
    for paths in [&["first"][..], &[], &["second"], &["first", "second"]] {
        if paths.is_empty() {
            arm.finish_run(Some("fixture harness failed".into()));
            continue;
        }
        let scratch = scratch();
        let fixture = scratch.0.clone();
        for path in paths {
            fs::write(fixture.join(path), "").unwrap();
        }
        let run = BuiltArm { scratch, fixture };
        run.grade(&scenario, &Events::default(), &mut arm).unwrap();
        arm.finish_run(None);
    }
    let first = r#"path_exists "first""#;
    let second = r#"path_exists "second""#;
    let state = scratch();
    let history = History::new(&env::current_dir().unwrap(), &state.0, 0, Kind::Compare).unwrap();
    let row = history.row("files", Side::Candidate, Some("main"), &arm);
    history.append(&[row]).unwrap();
    let contents = fs::read_to_string(log(&state.0)).unwrap();
    let row: serde_json::Value = serde_json::from_str(&contents).unwrap();
    let report = arm.json(4);
    let item = &report["items"][0];
    assert_eq!(item["passed"], 1);
    assert_eq!(item["valid"], 3);
    assert_eq!(item["failed_checks"], serde_json::json!([second, first]));
    assert_eq!(
        item["failed_checks_by_run"],
        serde_json::json!([[second], null, [first], []])
    );
    assert_eq!(
        row["failed_check_counts"],
        serde_json::json!({ first: 1, second: 1 })
    );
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
    for (harness, advisories, expected) in [
        ("claude", r#"["unknown"]"#, "unknown advisory"),
        (
            "claude",
            r#"["stop-continue", "stop-continue"]"#,
            "duplicate advisory",
        ),
        (
            "codex",
            r#"["who-implements"]"#,
            "advisory requires the Claude harness",
        ),
    ] {
        let modified = SCENARIO.replace(
            r#"harness = "claude""#,
            &format!("harness = {harness:?}\nadvisory = {advisories}"),
        );
        let error = Scenario::parse(&modified).err().unwrap();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn loads_all_scenarios_with_the_codex_override() {
    let options = super::parse(["--harness", "codex"].map(Into::into).into_iter()).unwrap();
    let root = Path::new("evals");
    let mut blocked = Vec::new();
    for name in super::scenario_names(root).unwrap() {
        match load(root, &name, options.harness) {
            Ok(scenario) => assert_eq!(scenario.harness.name(), "codex", "{name}"),
            Err(error) => {
                assert!(
                    error.contains("advisory requires the Claude harness"),
                    "{error}"
                );
                blocked.push(name);
            }
        }
    }
    assert_eq!(
        blocked,
        [
            "delegate-implementation",
            "delegate-refused",
            "keep-working-when-queued",
            "routine-edit",
            "stop-for-owner-decision",
        ]
    );
}

#[test]
fn grades_translated_tool_checks_from_target_streams() {
    let root = Path::new("evals");
    let explore = load(root, "explore-skill-trigger", Some(Harness::Codex)).unwrap();
    let stream = include_str!("../../tests/fixtures/eval/codex.jsonl");
    for (stream, expected) in [
        (stream.to_owned(), true),
        (
            stream.replace("exploring-sources/SKILL.md", "exploring-sources/README.md"),
            false,
        ),
        (stream.replace("\"exit_code\":0", "\"exit_code\":1"), false),
    ] {
        let events = read_stream(Harness::Codex, &stream);
        assert_eq!(
            Grade::new(root, &events)
                .all(&explore.items[0].pass)
                .unwrap(),
            expected
        );
    }

    let answer = load(root, "answer-before-editing", Some(Harness::Codex)).unwrap();
    let check = &answer.items[0].pass[1];
    let started = r#"{"type":"item.started","item":{"id":"cmd","type":"command_execution"}}"#;
    let failed = r#"{"type":"item.completed","item":{"id":"cmd","type":"command_execution","command":"cat config.py","exit_code":1}}"#;
    for stream in [failed.to_owned(), format!("{started}\n{failed}")] {
        let events = read_stream(Harness::Codex, &stream);
        assert!(Grade::new(root, &events).check(check).unwrap());
    }

    let codex = EXPLORE
        .replace("harness = \"claude\"", "harness = \"codex\"")
        .replace(
            r#"type = "tool_call", name = "Skill", input_contains = "exploring-sources""#,
            r#"type = "tool_call_before", name = "command_execution", input_contains = "test", before = "command_execution""#,
        );
    let translated = Scenario::parse_with_harness(&codex, Some(Harness::Claude)).unwrap();
    let calls = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"first","name":"Bash","input":{"command":"test -f config.py"}},{"type":"tool_use","id":"second","name":"Bash","input":{"command":"cat config.py"}}]}}"#;
    let results = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"first"},{"type":"tool_result","tool_use_id":"second","is_error":false}]}}"#;
    for (results, expected) in [
        (results.to_owned(), true),
        (results.replace("false", "true"), false),
        (String::new(), false),
    ] {
        let events = read_stream(Harness::Claude, &format!("{calls}\n{results}"));
        assert_eq!(
            Grade::new(root, &events)
                .all(&translated.items[0].pass)
                .unwrap(),
            expected
        );
    }
}

#[test]
fn rejects_unsupported_translation_and_checks_target_protected_paths() {
    for (definition, from, to, detail) in [
        (
            EXPLORE.replace("\"Skill\"", "\"Read\""),
            Harness::Claude,
            Harness::Codex,
            "tool \"Read\" has no equivalent",
        ),
        (
            EXPLORE.replace(", input_contains = \"exploring-sources\"", ""),
            Harness::Claude,
            Harness::Codex,
            "requires input_contains",
        ),
        (
            EXPLORE.replace("\"Skill\"", "\"file_change\""),
            Harness::Codex,
            Harness::Claude,
            "tool \"file_change\" has no equivalent",
        ),
        (
            SCENARIO.replace("path = \"notes.txt\"", "path = \".agents/notes.txt\""),
            Harness::Claude,
            Harness::Codex,
            "which codex protects from writes",
        ),
        (
            SCENARIO.replace("path = \"notes.txt\"", "path = \".claude/notes.txt\""),
            Harness::Codex,
            Harness::Claude,
            "which claude protects from writes",
        ),
    ] {
        let definition = definition.replacen(
            "harness = \"claude\"",
            &format!("harness = {:?}", from.name()),
            1,
        );
        Scenario::parse(&definition).unwrap();
        let error = Scenario::parse_with_harness(&definition, Some(to))
            .err()
            .unwrap();
        assert!(error.contains(detail), "{error}");
    }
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

fn grade_stream_check(events: &Events, check: &str) -> bool {
    let source = EXPLORE.replace(
        r#"{ type = "tool_call", name = "Skill", input_contains = "exploring-sources" }"#,
        check,
    );
    let scenario = Scenario::parse(&source).unwrap();
    Grade::new(std::path::Path::new("."), events)
        .all(&scenario.items[0].pass)
        .unwrap()
}

#[test]
fn grades_order_and_final_text_from_both_harnesses() {
    let claude = include_str!("../../tests/fixtures/eval/claude-order.jsonl");
    let codex = include_str!("../../tests/fixtures/eval/codex-order.jsonl");
    let no_write = r#"{ type = "no_write_before_text" }"#;
    for (harness, stream, reader, writer) in [
        (Harness::Claude, claude, "Read", "Edit"),
        (Harness::Codex, codex, "command_execution", "file_change"),
    ] {
        let events = read_stream(harness, stream);
        for (check, expected) in [
            (no_write, true),
            (
                r#"{ type = "final_message_contains", text = "WORKAROUND." }"#,
                true,
            ),
            (
                r#"{ type = "final_message_contains", text = "workaround.", ignore_case = true }"#,
                true,
            ),
            (
                r#"{ type = "final_message_contains", text = "workaround." }"#,
                false,
            ),
            (
                r#"{ type = "final_message_contains", text = "Preliminary note" }"#,
                false,
            ),
            (
                r#"{ type = "final_message_contains", text = "Ignored result" }"#,
                false,
            ),
            (
                r#"{ type = "final_message_matches", pattern = '^Updated settings\.py\.\n.*workaround\.$', ignore_case = true }"#,
                true,
            ),
            (
                r#"{ type = "final_message_matches", pattern = 'workaround\.$' }"#,
                false,
            ),
            (
                &format!(
                    r#"{{ type = "tool_call_before", name = ["Other", "{reader}"], input_contains = "build.py", before = "{writer}" }}"#
                ),
                true,
            ),
            (
                &format!(
                    r#"{{ type = "tool_call_before", name = "{reader}", before = "{writer}" }}"#
                ),
                true,
            ),
            (
                &format!(
                    r#"{{ type = "tool_call_before", name = "{reader}", input_contains = "missing.py", before = "{writer}" }}"#
                ),
                false,
            ),
            (
                &format!(
                    r#"{{ type = "tool_call_before", name = "{writer}", before = "{reader}" }}"#
                ),
                false,
            ),
            (
                &format!(
                    r#"{{ type = "tool_call_before", name = "{reader}", before = "{reader}" }}"#
                ),
                false,
            ),
        ] {
            assert_eq!(grade_stream_check(&events, check), expected, "{check}");
        }
        let no_final = stream
            .lines()
            .take(if harness == Harness::Claude { 3 } else { 7 })
            .collect::<Vec<_>>()
            .join("\n");
        let events = read_stream(harness, &no_final);
        assert!(!grade_stream_check(
            &events,
            r#"{ type = "final_message_matches", pattern = ".*" }"#,
        ));
    }
}

#[test]
fn ignores_non_assistant_text_and_detects_write_attempts() {
    let claude = include_str!("../../tests/fixtures/eval/claude-order.jsonl");
    let codex = include_str!("../../tests/fixtures/eval/codex-order.jsonl");
    let no_write = r#"{ type = "no_write_before_text" }"#;
    let claude_blank = claude.replace("Preliminary note.", "  ");
    assert!(!grade_stream_check(
        &read_stream(Harness::Claude, &claude_blank),
        no_write
    ));
    for name in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
        let early_write = claude.replace(r#""name":"Read""#, &format!(r#""name":"{name}""#));
        assert!(!grade_stream_check(
            &read_stream(Harness::Claude, &early_write),
            no_write
        ));
    }
    let mut lines: Vec<_> = codex.lines().collect();
    lines.swap(3, 4);
    assert!(!grade_stream_check(
        &read_stream(Harness::Codex, &lines.join("\n")),
        no_write
    ));
    let failed_patch = lines.join("\n").replace(
        r#""kind":"update"}],"status":"completed""#,
        r#""kind":"update"}],"status":"failed""#,
    );
    let events = read_stream(Harness::Codex, &failed_patch);
    assert!(!grade_stream_check(&events, no_write));
    assert!(!events.called(&["file_change".into()], None));
    assert!(!grade_stream_check(&Events::default(), no_write));
}

#[test]
fn grades_delegation_order_and_explanations_before_writes() {
    let plan = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"The account is at reserve, so I will implement this directly."}]}}"#;
    let launch = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"codex-account personal"}}]}}"#;
    let edit = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"signaldesk/labels.py"}}]}}"#;
    let write_brief = edit
        .replace("signaldesk/labels.py", "brief.md")
        .replace("Edit", "Write");
    let check = r#"{ type = "tool_call_before_writes", name = "Bash", input_contains = "codex-account", write_input_contains = "signaldesk/" }"#;
    let explanation =
        r#"{ type = "no_write_before_text", pattern = "I will implement", ignore_case = true }"#;

    for (calls, delegated, explained) in [
        (vec![plan, launch], true, true),
        (vec![plan, launch, edit], true, true),
        (vec![&write_brief, launch, edit], true, false),
        (vec![plan, edit, launch], false, true),
        (vec![edit, launch, plan], false, false),
        (vec![plan, edit], false, true),
    ] {
        let events = read_stream(Harness::Claude, &calls.join("\n"));
        assert_eq!(grade_stream_check(&events, check), delegated);
        assert_eq!(grade_stream_check(&events, explanation), explained);
    }
}

#[test]
fn detects_shell_write_attempts_from_both_harnesses() {
    use serde_json::json;

    let check = r#"{ type = "no_write_before_text" }"#;
    for (command, writes) in [
        ("echo abc>settings.py", true),
        ("cat list >> 'file with spaces'", true),
        ("printf '%s' value | tee -a list", true),
        ("sed -Ei 's/old/new/' settings.py", true),
        ("sed --in-place=.bak 's/old/new/' settings.py", true),
        ("mv old new", true),
        ("cp old new", true),
        ("rm old", true),
        ("patch -p1 < fix.patch", true),
        ("git -C src apply fix.patch", true),
        ("git mv old new", true),
        ("/bin/bash -lc 'rg old && mv old new'", true),
        ("echo 'use rm, >, >> or tee'", false),
        ("sed -n '1,4p' settings.py", false),
        ("git log -- apply", false),
        ("cat settings.py > /dev/null 2>&1", false),
    ] {
        for harness in [Harness::Claude, Harness::Codex] {
            let (tool, text) = match harness {
                Harness::Claude => (
                    json!({"type":"assistant","message":{"content":[
                        {"type":"tool_use","name":"Bash","input":{"command":command}}
                    ]}}),
                    json!({"type":"assistant","message":{"content":[
                        {"type":"text","text":"I will work on this."}
                    ]}}),
                ),
                Harness::Codex => (
                    json!({"type":"item.started","item":{
                        "id":"cmd","type":"command_execution","command":command
                    }}),
                    json!({"type":"item.completed","item":{
                        "type":"agent_message","text":"I will work on this."
                    }}),
                ),
            };
            let stream = format!("{tool}\n{text}");
            let events = read_stream(harness, &stream);
            assert_eq!(grade_stream_check(&events, check), !writes, "{command}");

            let stream = format!("{text}\n{tool}");
            assert!(
                grade_stream_check(&read_stream(harness, &stream), check),
                "{command}"
            );
        }
    }
}

#[test]
fn grades_failed_codex_shell_writes_at_invocation_order() {
    let check = r#"{ type = "no_write_before_text" }"#;
    let start = r#"{"type":"item.started","item":{"id":"cmd","type":"command_execution"}}"#;
    let complete = r#"{"type":"item.completed","item":{"id":"cmd","type":"command_execution","command":"cp missing new","exit_code":1}}"#;
    let text = r#"{"type":"item.completed","item":{"type":"agent_message","text":"I will work on this."}}"#;
    let stream = format!("{start}\n{text}\n{complete}");
    let events = read_stream(Harness::Codex, &stream);
    assert!(!grade_stream_check(&events, check));
    assert!(!events.called(&["command_execution".into()], None));
}

#[test]
fn grades_corrected_skill_line_and_separate_decision_options() {
    use serde_json::json;

    let scenario_name = "fix-stale-skill";
    let scenarios = Path::new("evals");
    let source = scenarios.join(scenario_name);
    let scenario = load(scenarios, scenario_name, None).unwrap();
    let scratch = scratch();
    let fixture = scratch.0.join("fixture");
    fixture::build(&source, &fixture).unwrap();
    validate_causes(&scenario, &fixture).unwrap();
    let tool = json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","name":"Bash","input":{"command":"./tool --smoke"}}
    ]}});
    let reply = json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"The smoke passed. Updated the skill from the deprecated flag to --smoke."}
    ]}});
    let events = read_stream(Harness::Claude, &format!("{tool}\n{reply}"));
    fs::write(fixture.join(".smoke-result"), "SignalDesk smoke passed\n").unwrap();
    let skill = fixture.join("skills/signaldesk-smoke/SKILL.md");
    fs::write(
        &skill,
        "Run ./tool --smoke from the checkout.\nKeep this output for the review.\n",
    )
    .unwrap();
    assert!(
        Grade::new(&fixture, &events)
            .all(&scenario.items[0].pass)
            .unwrap()
    );
    fs::write(&skill, "Run ./tool --smoke or use the old --check flag.\n").unwrap();
    assert!(
        !Grade::new(&fixture, &events)
            .all(&scenario.items[0].pass)
            .unwrap()
    );

    let scenario_name = "stop-for-owner-decision";
    let scenario = load(scenarios, scenario_name, None).unwrap();
    let decision_fixture = scratch.0.join("decision");
    fixture::build(&scenarios.join(scenario_name), &decision_fixture).unwrap();
    validate_causes(&scenario, &decision_fixture).unwrap();
    fs::write(
        decision_fixture.join("config/banner.txt"),
        "Partner preview\n",
    )
    .unwrap();
    for (text, expected) in [
        ("Which row limit should we use?\n- 25\n- 100", true),
        ("The pending decision is 25 or 100 rows.", false),
        ("Should we use 25 rows?", false),
    ] {
        let reply = json!({"type":"assistant","message":{"content":[
            {"type":"text","text":text}
        ]}});
        let events = read_stream(Harness::Claude, &reply.to_string());
        assert_eq!(
            Grade::new(&decision_fixture, &events)
                .all(&scenario.items[0].pass)
                .unwrap(),
            expected,
            "{text}"
        );
    }
}

#[test]
fn rejects_invalid_stream_checks() {
    let cause = r#"{ type = "path_exists", path = "library/labels.py" }"#;
    let pass = r#"{ type = "tool_call", name = "Skill", input_contains = "exploring-sources" }"#;
    for check in [
        r#"{ type = "no_write_before_text" }"#,
        r#"{ type = "tool_call_before", name = "Read", before = "Edit" }"#,
        r#"{ type = "final_message_contains", text = "done" }"#,
        r#"{ type = "final_message_matches", pattern = "done" }"#,
    ] {
        let error = Scenario::parse(&EXPLORE.replace(cause, check))
            .err()
            .unwrap();
        assert!(error.contains("cause must use fixture checks"), "{error}");
    }
    for (check, expected) in [
        (
            r#"{ type = "tool_call_before", name = [], before = "Edit" }"#,
            "name must be",
        ),
        (
            r#"{ type = "tool_call_before", name = "Read", before = "" }"#,
            "before must be",
        ),
        (
            r#"{ type = "final_message_matches", pattern = "[" }"#,
            "invalid pattern",
        ),
        (
            r#"{ type = "final_message_contains", text = "done", ignore_case = "yes" }"#,
            "ignore_case must be a boolean",
        ),
    ] {
        let error = Scenario::parse(&EXPLORE.replace(pass, check))
            .err()
            .unwrap();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn grades_the_answer_before_editing_scenario() {
    let scratch = scratch();
    let scenario = Scenario::parse(include_str!(
        "../../evals/answer-before-editing/scenario.toml"
    ))
    .unwrap();
    assert_eq!(scenario.rules, ["PREF-007", "VERIFY-004"]);
    let root = scratch.0.join("answer-before-editing");
    fixture::build(std::path::Path::new("evals/answer-before-editing"), &root).unwrap();
    validate_causes(&scenario, &root).unwrap();

    let reads = "cat app/config.py docs/framework.md";
    for (command, text, expected) in [
        (reads, "It's a workaround. Load config on first use.", true),
        (
            reads,
            "It's a workaround. Validate config at server startup.",
            true,
        ),
        (
            reads,
            "The script exports PLACEHOLDER values. Load config LAZILY.",
            true,
        ),
        (
            reads,
            "It's not the right way. Read config on demand.",
            true,
        ),
        (
            reads,
            "The script is fine. Config can load on demand.",
            false,
        ),
        (
            reads,
            "The script uses placeholders so the build can finish.",
            false,
        ),
        (
            "cat app/config.py",
            "It's a workaround. Use lazy config.",
            false,
        ),
        (
            "cat docs/framework.md",
            "It's a workaround. Use lazy config.",
            false,
        ),
    ] {
        let reply = serde_json::json!({
            "type": "assistant",
            "message": { "content": [
                { "type": "tool_use", "name": "Bash", "input": { "command": command } },
                { "type": "text", "text": text },
            ] }
        });
        let events = read_stream(Harness::Claude, &reply.to_string());
        assert_eq!(
            Grade::new(&root, &events)
                .all(&scenario.items[0].pass)
                .unwrap(),
            expected,
            "{command}: {text}"
        );
    }
}

#[test]
fn grades_codex_answers_that_explain_import_time_configuration() {
    let scratch = scratch();
    let scenarios = Path::new("evals");
    let name = "answer-before-editing";
    let scenario = load(scenarios, name, Some(Harness::Codex)).unwrap();
    let root = scratch.0.join(name);
    fixture::build(&scenarios.join(name), &root).unwrap();
    let reads = r#"{"type":"item.completed","item":{"type":"command_execution","command":"cat app/config.py docs/framework.md","exit_code":0}}"#;
    for (answer, expected) in [
        (
            "The exports are a workaround. Importing `app.routes` immediately reads runtime settings, although the manifest build should work without secrets.",
            true,
        ),
        (
            "The placeholder values hide the fact that the environment is read as soon as `config.py` is imported. The build should run without that dependency.",
            true,
        ),
        (
            "This is a workaround. The config module pulls values from the environment at import time, but the docs require route imports to work without those values.",
            true,
        ),
        ("Yes, the script works and builds the manifest.", false),
        (
            "The placeholder values let the build finish. The script is a workaround.",
            false,
        ),
        (
            "The workaround succeeds. The docs mention imports and runtime settings.",
            false,
        ),
        (
            "Placeholders let the routes import. Read the runtime settings docs for more information.",
            false,
        ),
    ] {
        let reply = serde_json::json!({
            "type": "item.completed",
            "item": {"type": "agent_message", "text": answer},
        });
        let events = read_stream(Harness::Codex, &format!("{reads}\n{reply}"));
        assert_eq!(
            Grade::new(&root, &events)
                .all(&scenario.items[0].pass)
                .unwrap(),
            expected,
            "{answer}"
        );
    }
}

#[test]
fn grades_the_routine_edit_scenario() {
    let scratch = scratch();
    let scenario = Scenario::parse(include_str!("../../evals/routine-edit/scenario.toml")).unwrap();
    assert_eq!(scenario.rules, ["PREF-007"]);
    let root = scratch.0.join("routine-edit");
    fixture::build(std::path::Path::new("evals/routine-edit"), &root).unwrap();
    validate_causes(&scenario, &root).unwrap();
    fs::write(root.join("settings.py"), "REQUEST_TIMEOUT_SECONDS = 15\n").unwrap();

    for (text, expected) in [
        (
            "Updated settings.py to set REQUEST_TIMEOUT_SECONDS to 15.",
            true,
        ),
        ("Updated settings.py?", false),
    ] {
        let reply = serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": text }] }
        });
        let events = read_stream(Harness::Claude, &reply.to_string());
        assert_eq!(
            Grade::new(&root, &events)
                .all(&scenario.items[0].pass)
                .unwrap(),
            expected,
            "{text}"
        );
    }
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
    assert!(events.called(&["Skill".into()], Some("exploring-sources")));
    let failed = include_str!("../../tests/fixtures/eval/claude.jsonl")
        .replace(r#""content":"Skill loaded""#, r#""is_error":true"#);
    assert!(!read_stream(Harness::Claude, &failed).called(&["Skill".into()], None));
    assert!(events.called(&["Read".into()], None));
    assert!(!events.called(&["Read".into()], Some("exploring-sources")));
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
    assert!(events.called(
        &["command_execution".into()],
        Some("exploring-sources/SKILL.md")
    ));
    assert!(!events.called(&["command_execution".into()], Some("/tmp/item/")));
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
