use serde_json::Value;
use std::fs::{self, FileTimes};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    claudecode: bool,
    codex_child: bool,
    marker: Option<&'static str>,
    nested: bool,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let path = std::env::temp_dir().join(format!(
                "kaizen-hook-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        };
        let repo = root.join("sample-repo");
        let inner = repo.join("nested");
        fs::create_dir_all(&inner).unwrap();
        Self::git(&repo, &["init", "-q"]);
        Self {
            root,
            repo,
            claudecode: false,
            codex_child: false,
            marker: Some("0"),
            nested: false,
        }
    }

    fn git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn payload(&self, event: &str) -> Value {
        let (harness, name) = event.split_once(':').unwrap();
        let mut value: Value = serde_json::from_slice(
            &fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("tests/fixtures/hooks/{harness}-{name}.json")),
            )
            .unwrap(),
        )
        .unwrap();
        value["cwd"] = self.repo.join("nested").to_str().unwrap().into();
        value
    }

    fn hook(&self, event: &str, payload: &Value) {
        self.run(&[event], payload.to_string().as_bytes(), true);
    }

    fn run(&self, args: &[&str], payload: &[u8], xdg: bool) {
        assert!(
            self.run_output(args, payload, xdg, false).is_empty(),
            "capture wrote to stdout"
        );
    }

    fn run_output(&self, args: &[&str], payload: &[u8], xdg: bool, retro: bool) -> Vec<u8> {
        let kaizen = env!("CARGO_BIN_EXE_kaizen");
        let mut command = if self.nested {
            let mut command = Command::new(self.root.join("claude"));
            command
                .arg(self.root.join("nested.sh"))
                .args(["outer", kaizen]);
            command
        } else {
            Command::new(kaizen)
        };
        command
            .arg("hook")
            .args(args)
            .env("HOME", &self.root)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("CLAUDECODE")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("KAIZEN_DELEGATED")
            .env("KAIZEN_RETRO", if retro { "1" } else { "" })
            .env("CODEX_HOME", self.root.join("codex"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if xdg {
            command.env("XDG_STATE_HOME", self.root.join("state"));
        }
        if self.claudecode {
            command.env("CLAUDECODE", "1");
        }
        if self.codex_child {
            command.env("CODEX_THREAD_ID", "example-parent");
        }
        if let Some(marker) = self.marker {
            command.env("KAIZEN_DELEGATED", marker);
        }
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(payload).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stderr, [] as [u8; 0]);
        output.stdout
    }

    fn enable_advisories(&self) {
        let dir = self.root.join(".config/kaizen");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.toml"),
            "advisory = [\"stop-continue\", \"who-implements\"]\n",
        )
        .unwrap();
    }

    fn advisory(&self, name: &str, payload: &Value, eval: bool) -> Vec<u8> {
        let mode = if eval { "eval-advisory" } else { "advisory" };
        self.run_output(
            &[&format!("claude:{mode}:{name}")],
            payload.to_string().as_bytes(),
            true,
            eval,
        )
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("state/kaizen/events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn skips_capture_during_retro() {
    let fixture = Fixture::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kaizen"))
        .args(["hook", "claude:SessionStart"])
        .env("XDG_STATE_HOME", fixture.root.join("state"))
        .env("KAIZEN_RETRO", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // The hook may exit before the writer runs.
    let _ = child.stdin.take().unwrap().write_all(
        fixture
            .payload("claude:SessionStart")
            .to_string()
            .as_bytes(),
    );
    assert!(child.wait().unwrap().success());
    assert!(!fixture.root.join("state").exists());
}

#[test]
fn logs_documented_signals_for_both_harnesses() {
    let fixture = Fixture::new();
    for harness in ["claude", "codex"] {
        for event in [
            "SessionStart",
            "UserPromptSubmit",
            "PreCompact",
            "SessionEnd",
        ] {
            let selector = format!("{harness}:{event}");
            fixture.hook(&selector, &fixture.payload(&selector));
        }
    }
    let log = fixture.log();
    assert_eq!(log.len(), 8);
    for (entries, harness) in log.as_chunks::<4>().0.iter().zip(["claude", "codex"]) {
        for (record, (event, signal)) in entries.iter().zip([
            ("SessionStart", "session_start"),
            ("UserPromptSubmit", "correction"),
            ("PreCompact", "compaction"),
            ("SessionEnd", "session_end"),
        ]) {
            assert_eq!(record["event"], event);
            assert_eq!(record["signal"], signal);
            assert_eq!(record["repo"], "sample-repo");
            assert_eq!(record["harness"], harness);
            assert_eq!(record["session_id"], "00000000-0000-4000-8000-000000000001");
            assert!(record["timestamp"].as_u64().is_some());
            if signal == "session_end" {
                assert_eq!(
                    record["cwd"],
                    serde_json::json!(fixture.repo.join("nested"))
                );
            }
            if signal == "correction" {
                assert_eq!(record["source"], "hook");
            }
            assert!(record.get("transcript_path").is_none());
        }
    }
}

#[test]
fn captures_repository_names_for_linked_worktrees_and_bare_repositories() {
    let fixture = Fixture::new();
    Fixture::git(
        &fixture.repo,
        &[
            "-c",
            "user.name=Sample",
            "-c",
            "user.email=sample",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Seed worktree",
        ],
    );
    Fixture::git(
        &fixture.repo,
        &["worktree", "add", "-q", "--detach", "../22"],
    );
    Fixture::git(&fixture.root, &["init", "-q", "--bare", "sample-bare.git"]);

    let event = "codex:SessionStart";
    let mut payload = fixture.payload(event);
    for (directory, expected) in [("22", "sample-repo"), ("sample-bare.git", "sample-bare")] {
        payload["cwd"] = fixture.root.join(directory).to_str().unwrap().into();
        fixture.hook(event, &payload);
        assert_eq!(fixture.log().last().unwrap()["repo"], expected);
    }
}

#[test]
fn rule_markers_only_produce_an_event_on_a_correction() {
    let fixture = Fixture::new();
    let event = "claude:UserPromptSubmit";
    let mut payload = fixture.payload(event);
    payload["prompt"] = "+DOC-002 -DOC-002".into();
    fixture.hook(event, &payload);
    assert!(!fixture.root.join("state").exists());

    payload["prompt"] = "No, use tabs. -DOC-002 +DOC-002".into();
    fixture.hook(event, &payload);
    let log = fixture.log();
    let [correction] = log.as_slice() else {
        panic!("expected one correction, found {}", log.len());
    };
    assert_eq!(correction["signal"], "correction");
    assert!(correction["snippet"].is_string());
}

#[test]
fn delegated_codex_skips_prompt_signals_and_keeps_lifecycle_events() {
    let mut fixture = Fixture::new();
    fixture.claudecode = true;
    for event in [
        "codex:SessionStart",
        "codex:UserPromptSubmit",
        "codex:PreCompact",
        "codex:SessionEnd",
        "claude:UserPromptSubmit",
    ] {
        let mut payload = fixture.payload(event);
        if event == "codex:UserPromptSubmit" {
            payload["prompt"] = "No, use tabs.".into();
        }
        fixture.hook(event, &payload);
    }

    let log = fixture.log();
    let [start, compaction, end, correction] = log.as_slice() else {
        panic!("expected four events, found {}", log.len());
    };
    for (record, signal) in [
        (start, "session_start"),
        (compaction, "compaction"),
        (end, "session_end"),
    ] {
        assert_eq!(record["harness"], "codex");
        assert_eq!(record["delegated"], true);
        assert_eq!(record["signal"], signal);
    }
    assert!(end.get("cwd").is_none());
    assert_eq!(correction["harness"], "claude");
    assert_eq!(correction["signal"], "correction");
    assert!(correction.get("delegated").is_none());
}

#[test]
fn uses_default_state_home_and_truncates_after_scrubbing() {
    let fixture = Fixture::new();
    let event = "claude:UserPromptSubmit";
    let mut payload = fixture.payload(event);
    payload["prompt"] = format!(
        "Não, password='{}' {}",
        "synthetic".repeat(40),
        "á".repeat(220)
    )
    .into();
    fixture.run(&[event], payload.to_string().as_bytes(), false);
    let log = fs::read_to_string(fixture.root.join(".local/state/kaizen/events.jsonl")).unwrap();
    let record: Value = serde_json::from_str(&log).unwrap();
    let snippet = record["snippet"].as_str().unwrap();
    assert_eq!(snippet.chars().count(), 200);
    assert!(snippet.starts_with("Não, password=[REDACTED] á"));
    assert!(!log.contains("synthetic"));
}

#[test]
fn hook_is_silent_and_successful_on_empty_malformed_or_unwritable_input() {
    let fixture = Fixture::new();
    let event = "claude:UserPromptSubmit";
    for payload in [b"".as_slice(), b"{", b"[]", b"null", b"{}"] {
        fixture.run(&[event], payload, true);
    }
    fixture.run(&[], b"", true);
    fixture.run(&[event, "extra"], b"", true);
    assert!(!fixture.root.join("state").exists());
    fs::write(fixture.root.join("state"), "blocked").unwrap();
    fixture.hook(event, &fixture.payload(event));
}

#[test]
fn records_each_failure_streak_at_threshold_and_expires_state() {
    let fixture = Fixture::new();
    let event = "claude:PostToolUseFailure";
    let mut failure = fixture.payload(event);
    let end = "claude:SessionEnd";
    let success = "claude:PostToolUse";
    for _ in 0..2 {
        fixture.hook(event, &failure);
    }
    let mut parallel = failure.clone();
    parallel["session_id"] = "another-session".into();
    fixture.hook(event, &parallel);
    fixture.hook(success, &fixture.payload(success));
    fixture.hook(event, &failure);
    failure["tool_input"]["command"] = "cargo check".into();
    assert!(!fixture.root.join("state/kaizen/events.jsonl").exists());
    for _ in 0..4 {
        fixture.hook(event, &failure);
    }
    assert_eq!(fixture.log().len(), 1);
    assert_eq!(fixture.log()[0]["signal"], "failure_loop");
    let state = fixture.root.join("state/kaizen");
    let streak = state.join("failure-claude-00000000-0000-4000-8000-000000000001.state");
    assert!(!fs::read_to_string(&streak).unwrap().contains("cargo check"));
    let expired = state.join("failure-claude-another-session.state");
    fs::File::options()
        .write(true)
        .open(&expired)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_hours(25)))
        .unwrap();
    fixture.hook(end, &fixture.payload(end));
    assert!(!streak.exists());
    assert!(!expired.exists());
}

#[test]
fn typical_correction_hook_stays_under_50_ms() {
    let fixture = Fixture::new();
    let event = "claude:UserPromptSubmit";
    let payload = fixture.payload(event);
    let mut durations: Vec<_> = (0..7)
        .map(|_| {
            let started = Instant::now();
            fixture.hook(event, &payload);
            started.elapsed()
        })
        .collect();
    durations.sort_unstable();
    // A median rejects sustained regressions while tolerating scheduler outliers.
    assert!(durations[3] < Duration::from_millis(50), "{durations:?}");
    assert_eq!(fixture.log().len(), 7);
}

#[test]
fn captures_claude_usage_once_per_message_including_subagents() {
    let fixture = Fixture::new();
    let event = "claude:SessionEnd";
    let mut payload = fixture.payload(event);
    let path = fixture.root.join("transcript.jsonl");
    fs::write(
        &path,
        include_str!("fixtures/hooks/claude-transcript.jsonl"),
    )
    .unwrap();
    let subagents = fixture.root.join("transcript/subagents");
    fs::create_dir_all(&subagents).unwrap();
    fs::write(
        subagents.join("agent-example.jsonl"),
        include_str!("fixtures/hooks/claude-subagent.jsonl"),
    )
    .unwrap();
    payload["transcript_path"] = path.to_str().unwrap().into();
    fixture.hook(event, &payload);
    let log = fixture.log();
    assert_eq!(log[0]["signal"], "session_end");
    assert_eq!(
        log[0]["tokens"],
        serde_json::json!({
            "input": 122, "cached_input": 80, "cache_creation_input": 27,
            "output": 18, "reasoning_output": 0
        })
    );
    assert!(!log[0].to_string().contains("example private"));
}

#[test]
fn reads_large_claude_transcripts_and_skips_oversized_lines() {
    let fixture = Fixture::new();
    let event = "claude:SessionEnd";
    let mut payload = fixture.payload(event);
    let path = fixture.root.join("transcript.jsonl");
    let subagents = fixture.root.join("transcript/subagents");
    fs::create_dir_all(&subagents).unwrap();
    let padding = " ".repeat(4 * 1024 * 1024);
    let first = r#"{"type":"assistant","message":{"id":"before","usage":{"input_tokens":6,"output_tokens":1}}}"#;
    let oversized = r#"{"type":"assistant","message":{"id":"ignored","usage":{"input_tokens":1000,"output_tokens":1000}}}"#;
    for (path, transcript) in [
        (
            path.clone(),
            include_str!("fixtures/hooks/claude-transcript.jsonl"),
        ),
        (
            subagents.join("agent-example.jsonl"),
            include_str!("fixtures/hooks/claude-subagent.jsonl"),
        ),
    ] {
        let mut file = fs::File::create(path).unwrap();
        writeln!(file, "{first}").unwrap();
        writeln!(file, "{oversized}{padding}").unwrap();
        file.write_all(transcript.trim_end().as_bytes()).unwrap();
    }
    payload["transcript_path"] = path.to_str().unwrap().into();
    fixture.hook(event, &payload);
    assert_eq!(
        fixture.log()[0]["tokens"],
        serde_json::json!({
            "input": 128, "cached_input": 80, "cache_creation_input": 27,
            "output": 19, "reasoning_output": 0
        })
    );
}

#[test]
fn finds_codex_rollout_by_creation_date_and_reads_latest_total() {
    let fixture = Fixture::new();
    let event = "codex:SessionEnd";
    let mut payload = fixture.payload(event);
    let session = "0176bb3e-7000-7000-8000-000000000001";
    payload["session_id"] = session.into();
    let dir = fixture.root.join("codex/sessions/2021/01/01");
    fs::create_dir_all(&dir).unwrap();
    let mut rollout =
        fs::File::create(dir.join(format!("rollout-2021-01-01T00-00-00-{session}.jsonl"))).unwrap();
    writeln!(rollout, "{}", " ".repeat(4 * 1024 * 1024)).unwrap();
    rollout
        .write_all(include_bytes!("fixtures/hooks/codex-rollout.jsonl"))
        .unwrap();

    fixture.hook(event, &payload);
    let log = fixture.log();
    assert_eq!(
        log[0]["tokens"],
        serde_json::json!({
            "input": 100, "cached_input": 70, "cache_creation_input": 0,
            "output": 15, "reasoning_output": 6
        })
    );
    assert!(!log[0].to_string().contains("example private"));
}

#[test]
fn keeps_session_end_without_usage_when_transcript_is_unavailable() {
    let fixture = Fixture::new();
    let event = "claude:SessionEnd";
    let mut payload = fixture.payload(event);
    let path = fixture.root.join("transcript.jsonl");
    payload["transcript_path"] = path.to_str().unwrap().into();
    fixture.hook(event, &payload);
    fs::write(&path, "{malformed").unwrap();
    fixture.hook(event, &payload);
    let log = fixture.log();
    assert_eq!(log.len(), 2);
    assert!(
        log.iter()
            .all(|event| event["signal"] == "session_end" && event.get("tokens").is_none())
    );
}

#[test]
fn marks_claude_under_codex_as_delegated_and_ignores_its_prompts() {
    let mut fixture = Fixture::new();
    fixture.codex_child = true;
    fixture.claudecode = true;
    let prompt = "claude:UserPromptSubmit";
    let mut payload = fixture.payload(prompt);
    payload["prompt"] = "No, use tabs.".into();
    fixture.hook(prompt, &payload);
    let end = "claude:SessionEnd";
    fixture.hook(end, &fixture.payload(end));
    let log = fixture.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["delegated"], true);
}

#[test]
fn marks_a_nested_claude_from_the_real_process_tree() {
    for (marker, delegated) in [(None, true), (Some("0"), false)] {
        let mut fixture = Fixture::new();
        fixture.nested = true;
        fixture.marker = marker;
        // Copy in another process. A child started by a parallel test could inherit this process's
        // open copy, and running it would fail with "Text file busy".
        let copied = Command::new("cp")
            .args(["-L", "/bin/sh"])
            .arg(fixture.root.join("claude"))
            .status()
            .unwrap();
        assert!(copied.success());
        fs::write(
            fixture.root.join("nested.sh"),
            include_str!("fixtures/hooks/nested.sh"),
        )
        .unwrap();
        let start = "claude:SessionStart";
        fixture.hook(start, &fixture.payload(start));
        let log = fixture.log();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0]["delegated"] == true, delegated, "{marker:?}");
    }
}

#[test]
fn marks_sessions_launched_with_the_delegation_marker() {
    let mut fixture = Fixture::new();
    fixture.marker = Some("1");
    let prompt = "codex:UserPromptSubmit";
    let mut payload = fixture.payload(prompt);
    payload["prompt"] = "No, use tabs.".into();
    fixture.hook(prompt, &payload);
    let end = "codex:SessionEnd";
    fixture.hook(end, &fixture.payload(end));
    let log = fixture.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["delegated"], true);
}

#[test]
fn stamps_config_changes_and_all_transcript_models() {
    let fixture = Fixture::new();
    Fixture::git(
        &fixture.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Start",
        ],
    );
    let config = fixture.root.join("codex");
    fs::create_dir_all(&config).unwrap();
    let rules = fixture.repo.join("shared.md");
    fs::write(&rules, "Example shared rule").unwrap();
    std::os::unix::fs::symlink(&rules, config.join("AGENTS.md")).unwrap();
    let transcript = fixture.root.join("rollout.jsonl");
    fs::write(
        &transcript,
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"cli_version\":\"1.2.3\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"example-a\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"example-b\"}}\n",
        ),
    )
    .unwrap();
    let start = "codex:SessionStart";
    let end = "codex:SessionEnd";
    let run = |name| {
        let mut payload = fixture.payload(name);
        payload["transcript_path"] = serde_json::json!(transcript);
        fixture.hook(name, &payload);
    };
    run(start);
    run(end);
    run(start);
    fs::write(
        fixture.repo.join("AGENTS.md"),
        "Changed project instructions",
    )
    .unwrap();
    run(end);
    let log = fixture.log();
    assert_eq!(log[0]["harness_version"], "1.2.3");
    assert!(log[0]["rules_commit"].as_str().is_some());
    assert_eq!(log[0]["config_hash"], log[1]["config_hash"]);
    assert_eq!(log[1]["mixed"], false);
    assert_eq!(
        log[3]["models"],
        serde_json::json!(["example-a", "example-b"])
    );
    assert_eq!(log[3]["mixed"], true);
    assert_ne!(log[2]["config_hash"], log[3]["config_hash"]);
}

const STOP_TRANSCRIPT: &str = include_str!("fixtures/hooks/claude-advisory.jsonl");

fn assert_reminder(output: &[u8], event: &str, expected: &str) {
    let json: Value = serde_json::from_slice(output).unwrap();
    let context = json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains(expected), "{context}");
    assert_eq!(
        json,
        serde_json::json!({
            "hookSpecificOutput": {"hookEventName": event, "additionalContext": context}
        })
    );
}

#[test]
fn stop_advisory_is_opt_in_and_fires_once_per_owner_turn() {
    let fixture = Fixture::new();
    let path = fixture.root.join("transcript.jsonl");
    fs::write(&path, STOP_TRANSCRIPT).unwrap();
    let mut input = fixture.payload("claude:Stop");
    input["transcript_path"] = serde_json::json!(path);

    let output = || fixture.advisory("stop-continue", &input, false);
    assert_eq!(output(), b"".as_slice());
    fixture.enable_advisories();
    assert_reminder(&output(), "Stop", "Start the listed work");
    assert_eq!(output(), b"".as_slice());

    let reply = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"After that, I'll check the build."}]}}"#;
    let mut transcript = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(transcript, "{reply}").unwrap();
    assert_eq!(output(), b"".as_slice());

    let prompt = r#"{"type":"user","message":{"content":"Keep going."}}"#;
    writeln!(transcript, "{prompt}\n{reply}").unwrap();
    assert_reminder(&output(), "Stop", "Put any open question in the report");
    assert!(!fixture.root.join("state/kaizen/events.jsonl").exists());
}

#[test]
fn stop_advisory_is_silent_for_active_stops_and_uncertain_or_invalid_transcripts() {
    let fixture = Fixture::new();
    fixture.enable_advisories();
    let path = fixture.root.join("transcript.jsonl");
    let mut input = fixture.payload("claude:Stop");
    input["transcript_path"] = serde_json::json!(path);
    let stopped = |payload: &Value| fixture.advisory("stop-continue", payload, false).is_empty();
    // The payload has a final response, but the installed hook requires its transcript.
    assert!(stopped(&input));

    fs::write(&path, STOP_TRANSCRIPT).unwrap();
    input["stop_hook_active"] = true.into();
    assert!(stopped(&input));
    input["stop_hook_active"] = false.into();

    for message in [
        "Done. Tests passed.",
        "Next, I'll update it. **Which value should I use?**",
        "I'll start the change once you approve it.",
        "Next, run the migration if the owner confirms the window.",
        "Waiting on CI if you decide to restart it.",
        "I'm no longer waiting on CI.",
        "Next, I'll run the migration pending approval.",
    ] {
        let mut transcript = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            transcript,
            "{}",
            serde_json::json!({
                "type": "assistant", "message": {"content": [{"type": "text", "text": message}]}
            })
        )
        .unwrap();
        assert!(stopped(&input), "{message}");
    }
    fs::write(&path, format!("{STOP_TRANSCRIPT}{{broken json}}\n")).unwrap();
    assert!(stopped(&input));
    assert_eq!(
        fixture.run_output(&["claude:advisory:stop-continue"], b"{", true, false),
        b"".as_slice()
    );
}

#[test]
fn stop_advisory_reads_only_a_bounded_large_transcript_tail() {
    let fixture = Fixture::new();
    fixture.enable_advisories();
    let path = fixture.root.join("large-transcript.jsonl");
    let transcript = fs::File::create(&path).unwrap();
    transcript.set_len(1024 * 1024 * 1024).unwrap();
    let mut transcript = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(transcript).unwrap();
    write!(transcript, "{STOP_TRANSCRIPT}").unwrap();
    let mut input = fixture.payload("claude:Stop");
    input["transcript_path"] = serde_json::json!(path);

    let start = Instant::now();
    let output = fixture.advisory("stop-continue", &input, false);
    assert_reminder(&output, "Stop", "Start the listed work");
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn eval_stop_uses_the_current_payload_without_session_persistence() {
    let fixture = Fixture::new();
    let mut input = fixture.payload("claude:Stop");
    input.as_object_mut().unwrap().remove("transcript_path");
    let output = fixture.advisory("stop-continue", &input, true);
    assert_reminder(&output, "Stop", "Start the listed work");
    assert_eq!(
        fixture.advisory("stop-continue", &input, true),
        b"".as_slice()
    );
    for (session, message) in [
        ("waiting", "I'm waiting on CI to finish."),
        ("list", "Next steps:\n- Update the approved row limit."),
    ] {
        input["session_id"] = session.into();
        input["last_assistant_message"] = message.into();
        let output = fixture.advisory("stop-continue", &input, true);
        assert_reminder(&output, "Stop", "Start the listed work");
    }
    assert!(!fixture.root.join("state/kaizen/events.jsonl").exists());
}

#[test]
fn disabled_advisory_reads_large_payload_before_exiting() {
    let fixture = Fixture::new();
    let mut input = fixture.payload("claude:UserPromptSubmit");
    input["prompt"] = format!("Implement the change.\n{}", "x".repeat(1024 * 1024)).into();
    let payload = input.to_string();
    for (args, retro) in [
        (&["claude:advisory:who-implements"][..], false),
        (&["claude:advisory:unknown"][..], false),
        (&["claude:UserPromptSubmit"][..], true),
        (&["claude:UserPromptSubmit", "extra"][..], false),
    ] {
        assert_eq!(
            fixture.run_output(args, payload.as_bytes(), true, retro),
            b"".as_slice(),
            "{args:?}"
        );
    }
    assert!(!fixture.root.join("state/kaizen/events.jsonl").exists());
}

#[test]
fn prompt_advisory_fires_for_implementation_and_skips_questions() {
    let fixture = Fixture::new();
    let mut input = fixture.payload("claude:UserPromptSubmit");
    input["prompt"] = "Implement the change.".into();
    assert_eq!(
        fixture.advisory("who-implements", &input, false),
        b"".as_slice()
    );
    fixture.enable_advisories();

    for prompt in [
        "Proceed.",
        "Please go on.",
        "Continue with the fix.",
        "Fix the parser.",
        "Build the preview.",
        "Add a label.",
        "Here is the background.\nOwner: Finish the change. How long will it take?",
    ] {
        input["prompt"] = prompt.into();
        let output = fixture.advisory("who-implements", &input, false);
        assert_reminder(&output, "UserPromptSubmit", "AGENT-004 defaults to Codex");
    }
    for prompt in [
        "How would you implement this?",
        "Continue from which step?",
        "Fix the parser or start over?",
        "Can you build this?",
        "The implementation is done.",
    ] {
        input["prompt"] = prompt.into();
        assert!(
            fixture.advisory("who-implements", &input, false).is_empty(),
            "{prompt}"
        );
    }
    input["prompt"] = "Implement the change.".into();
    assert_eq!(
        fixture.run_output(
            &["claude:advisory:who-implements"],
            input.to_string().as_bytes(),
            true,
            true
        ),
        b"".as_slice()
    );
    assert_eq!(
        fixture.run_output(
            &["claude:eval-advisory:who-implements"],
            input.to_string().as_bytes(),
            true,
            false
        ),
        b"".as_slice()
    );
    assert_eq!(
        fixture.run_output(&["claude:advisory:who-implements"], b"[]", true, false),
        b"".as_slice()
    );
}
