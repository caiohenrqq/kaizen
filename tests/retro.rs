use serde_json::json;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const RULES: &str = "rules/AGENTS.md";
const PROBATION: &str = "rules/probation.md";
const LEDGER: &str = "retro/ledger.tsv";
const HEADER: &str = "date\thash\tverdict\trule_id\tsummary\n";
const INITIAL: &str = "\
## Core
- CODE-001 | active | 2099-01-01 | Keep the protected rule.

## Profile

## Rules
- CODE-002 | active | 2099-01-01 | Use the original helper.
";
const PROGRAM: &str = include_str!("../retro/program.md");
const EXAMPLE_SKILL: &str =
    "---\nname: example\ndescription: 'Use the example skill.'\n---\nCurrent skill body.\n";

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    state: PathBuf,
    bare: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let path = std::env::temp_dir().join(format!(
                "kaizen-retro-test-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path.canonicalize().unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("cannot create fixture: {error}"),
            }
        };
        let fixture = Self {
            repo: root.join("checkout"),
            bare: root.join("origin.git"),
            state: root.join("state/kaizen"),
            root,
        };
        for dir in [
            &fixture.root.join("bin"),
            &fixture.root.join("config/kaizen"),
            &fixture.state,
            &fixture.root.join("home"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        for (name, script) in [
            ("claude", include_str!("fixtures/retro/claude")),
            ("gh", include_str!("fixtures/retro/gh")),
            ("release-gh", include_str!("fixtures/release-gh")),
            ("git", include_str!("fixtures/retro/git")),
            ("notify-send", include_str!("fixtures/retro/notify-send")),
        ] {
            let path = fixture.root.join("bin").join(name);
            fs::write(&path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            fixture.root.join("config/kaizen/config.toml"),
            "repos = []\n",
        )
        .unwrap();
        fixture.git_at(
            &fixture.root,
            &["init", "--bare", "--initial-branch=main", "origin.git"],
        );
        fixture.git_at(&fixture.root, &["clone", "origin.git", "checkout"]);
        fixture.write(RULES, INITIAL);
        fixture.write(PROBATION, "");
        fixture.write("retro/program.md", PROGRAM);
        fixture.write("Cargo.toml", include_str!("../Cargo.toml"));
        fixture.write("Cargo.lock", include_str!("../Cargo.lock"));
        let today = days_ago(0);
        fixture.commit("Seed rules", &today);
        fixture
    }

    fn cmd(&self, program: &str) -> Command {
        let mut path = vec![self.root.join("bin")];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let git = path[1..]
            .iter()
            .map(|dir| dir.join("git"))
            .find(|path| path.is_file())
            .unwrap();
        let mut cmd = Command::new(program);
        cmd.env("PATH", std::env::join_paths(path).unwrap())
            .env("FIXTURE_ROOT", &self.root)
            .env("FIXTURE_GIT", git)
            .env("FIXTURE_EMAIL", ["fixture", "example.invalid"].join("@"))
            .env("HOME", self.root.join("home"))
            .env("CODEX_HOME", self.root.join("home/.codex"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        cmd
    }

    fn git_at(&self, cwd: &Path, args: &[&str]) -> String {
        success(
            self.cmd("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap(),
        )
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_at(&self.repo, args)
    }

    fn remote(&self, args: &[&str]) -> String {
        self.git_at(&self.bare, args)
    }

    fn commit(&self, title: &str, day: &str) {
        self.git(&["add", "."]);
        let stamp = format!("{day}T12:00:00Z");
        success(
            self.cmd("git")
                .current_dir(&self.repo)
                .env("GIT_AUTHOR_DATE", &stamp)
                .env("GIT_COMMITTER_DATE", &stamp)
                .args(["commit", "-m", title])
                .output()
                .unwrap(),
        );
        self.git(&["push", "origin", "main"]);
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.repo.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn retro(&self, case: &str, args: &[&str]) -> Output {
        self.retro_command(case, args).output().unwrap()
    }

    fn retro_command(&self, case: &str, args: &[&str]) -> Command {
        let mut cmd = self.cmd(env!("CARGO_BIN_EXE_kaizen"));
        cmd.current_dir(&self.repo)
            .env("RETRO_CASE", case)
            .env("FIXTURE_VERSION", next_minor())
            .env("FIXTURE_REPOSITORY", env!("CARGO_PKG_REPOSITORY"))
            .env("CLAUDE_CODE_OAUTH_TOKEN", "inert fixture token")
            .arg("retro")
            .args(args);
        cmd
    }

    fn daily(&self, case: &str, day: &str) -> Output {
        let date = self.root.join("bin/date");
        fs::write(
            &date,
            "#!/bin/sh\n[ \"$1\" = +%F ] || exit 2\nprintf '%s\\n' \"$FIXTURE_LOCAL_DAY\"\n",
        )
        .unwrap();
        fs::set_permissions(date, fs::Permissions::from_mode(0o755)).unwrap();
        self.retro_command(case, &["--daily"])
            .env("FIXTURE_LOCAL_DAY", day)
            .env("XDG_CONFIG_HOME", "")
            .output()
            .unwrap()
    }

    fn log_event(&self, age: u64, offset: u64, signal: &str, project: &str) {
        let timestamp = (unix_time_ms() / 86_400_000 - age) * 86_400_000 + offset;
        self.log(&json!({
            "timestamp":timestamp, "signal":signal, "harness":"claude",
            "session_id":format!("test-{age}-{offset}"), "repo":project,
            "snippet":"Raw fragment used only as synthetic evidence."
        }));
    }

    fn log(&self, record: &serde_json::Value) {
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state.join("events.jsonl"))
            .unwrap();
        writeln!(log, "{record}").unwrap();
    }

    fn signal_quality_events(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(self.state.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|event| event["signal"] == "signal_quality")
            .collect()
    }

    fn tagged(&self, age: u64, offset: u64, signal: &str, verdict: &str, rule: &str) -> String {
        self.log_event(age, offset, signal, "sample");
        let log = fs::read_to_string(self.state.join("events.jsonl")).unwrap();
        let line = log.lines().last().unwrap();
        let path = self.root.join("event");
        fs::write(&path, line).unwrap();
        let hash = self.git(&["hash-object", path.to_str().unwrap()]);
        let day = days_ago(i64::try_from(age).unwrap());
        format!("{day}\t{}\t{verdict}\t{rule}\t{verdict}\n", hash.trim())
    }

    fn evidence(&self) {
        self.log_event(0, 1, "failure_loop", "sample");
        self.log_event(0, 2, "compaction", "sample");
    }

    fn summary(&self) -> (PathBuf, String) {
        let file = fs::read_dir(&self.state)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "md"))
            .unwrap();
        let text = fs::read_to_string(&file).unwrap();
        (file, text)
    }

    fn publish_record(&self) -> PathBuf {
        fs::read_dir(&self.state)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("retro-publish-")
            })
            .unwrap()
    }

    fn publish_state(&self) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(self.publish_record()).unwrap()).unwrap()
    }

    fn assert_clean(&self) {
        assert_eq!(
            self.git(&["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        assert_eq!(
            self.git(&["branch", "--list", "retro/*", "chore/release-*"]),
            ""
        );
        assert_eq!(self.git(&["status", "--porcelain"]), "");
    }

    fn assert_no_publish(&self) {
        assert_eq!(
            self.remote(&["branch", "--format=%(refname:short)"]),
            "main\n"
        );
        assert_eq!(self.remote(&["tag"]), "");
        assert!(!self.root.join("pr-1.md").exists());
        self.assert_clean();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn date_at(offset: i64) -> String {
    success(
        Command::new("date")
            .args(["-u", "-d", &format!("{offset} days"), "+%F"])
            .output()
            .unwrap(),
    )
    .trim()
    .into()
}

fn days_ago(age: i64) -> String {
    date_at(-age)
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output, expected: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(expected), "{error}");
}

fn next_minor() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let mut parts = version.split('.');
    let major = parts.next().unwrap();
    let minor = parts.next().unwrap().parse::<u64>().unwrap();
    format!("{major}.{}.0", minor + 1)
}

#[test]
fn publishes_and_tags_the_exact_release_merge_without_rejudging() {
    let f = Fixture::new();
    f.evidence();
    f.log_event(0, 3, "failure_loop", "project-marker");
    f.write(
        "skills/upstream.txt",
        &format!("example/demo {} demo\n", "1".repeat(40)),
    );
    f.write("NOTICE", &format!("## Example\nSource: https://github.com/example/demo\nUpstream commit: {}\n\n- `src/example` → `src/next` (adapted)\n- `other` → `other` (adapted)\n", "1".repeat(40)));
    f.commit("Pin example paths", &days_ago(0));
    let tag = format!("v{}", next_minor());
    assert!(success(f.retro("happy", &[])).contains("pull/2"));
    let merge = fs::read_to_string(f.root.join("merged-2")).unwrap();
    assert_eq!(f.remote(&["rev-parse", &format!("{tag}^{{}}")]), merge);
    assert_eq!(f.remote(&["cat-file", "-t", &tag]), "tag\n");
    let highlights = f.remote(&[
        "for-each-ref",
        "--format=%(contents)",
        &format!("refs/tags/{tag}"),
    ]);
    assert!(highlights.contains("- **Weekly retro:**"));
    assert!(
        highlights
            .lines()
            .filter(|line| line.starts_with("- **"))
            .count()
            <= 5
    );
    assert_eq!(
        fs::read_to_string(f.root.join("auto-merges")).unwrap(),
        "1\n2\n"
    );
    for file in ["Cargo.toml", "Cargo.lock"] {
        let contents = f.remote(&["show", &format!("{tag}:{file}")]);
        assert!(contents.contains(&format!("version = \"{}\"", next_minor())));
    }

    let tracked = f.remote(&["show", &format!("main:{LEDGER}")]);
    let private = fs::read_to_string(f.state.join("retro-local.tsv")).unwrap();
    let body = fs::read_to_string(f.root.join("pr-1.md")).unwrap();
    let release_body = fs::read_to_string(f.root.join("pr-2.md")).unwrap();
    let commits = f.remote(&["log", "-2", "--format=%B", "main"]);
    for text in [
        tracked.as_str(),
        &body,
        &highlights,
        &release_body,
        &commits,
        &private,
    ] {
        for secret in [
            "project-marker",
            "Keep the local test.",
            "Raw fragment",
            "Use the shared helper.",
            "The same friction occurred twice.",
            "src/example",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    assert_eq!(tracked.lines().count(), 3);
    assert!(private.contains("project_specific"));
    assert!(
        f.remote(&["show", "main:rules/AGENTS.md"])
            .contains("CODE-003 | trial")
    );
    let (path, full) = f.summary();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(full.contains("Project project-marker"));
    assert!(full.contains("Use the shared helper."));
    assert!(full.contains("The same friction occurred twice."));
    assert!(full.contains("demo — changed upstream: 1 commits"));
    assert!(full.contains("src/example — changed upstream: 1 commits"));
    assert!(!full.contains("other — changed upstream:"));
    let notification = fs::read_to_string(f.root.join("notification")).unwrap();
    assert!(notification.starts_with("kaizen retro\n"));
    assert!(notification.contains(&tag));
    f.assert_clean();

    f.log_event(0, 4, "failure_loop", "sample");
    success(f.retro("happy", &[]));
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\n"
    );
    let rerun = f.summary().1;
    assert!(rerun.contains("Already published"));
    assert!(rerun.contains("Project project-marker"));
    assert_eq!(f.remote(&["show", &format!("main:{LEDGER}")]), tracked);
    assert_eq!(f.remote(&["tag"]), format!("{tag}\n"));
    f.assert_clean();
}

#[test]
fn rejects_the_whole_batch_at_each_model_boundary() {
    for (case, expected) in [
        ("too-many", "more than 5"),
        ("core", "only the owner may change Core"),
        ("invalid-json", "invalid JSON"),
    ] {
        let f = Fixture::new();
        f.evidence();
        f.log_event(0, 3, "failure_loop", "project-marker");
        failure(f.retro(case, &[]), expected);
        assert!(f.summary().1.contains(expected));
        assert!(!f.state.join("retro-local.tsv").exists());
        f.assert_no_publish();
    }
}

#[test]
fn drops_each_invalid_proposal_and_reports_why() {
    let f = Fixture::new();
    f.evidence();
    f.log_event(0, 3, "failure_loop", "project-marker");
    for (case, expected) in [
        ("missing-evidence", "2 distinct new lesson hashes"),
        ("project-evidence", "2 distinct new lesson hashes"),
        ("invalid-id", "existing category"),
        ("delete-active", "only from probation"),
    ] {
        let output = success(f.retro(case, &["--dry-run"]));
        assert!(output.contains("- Editor: dropped "), "{case}");
        assert!(output.contains(expected), "{case}");
        f.assert_no_publish();
    }
    let long = format!("text:{}.", ["word"; 21].join(" "));
    let output = success(f.retro(&long, &["--dry-run"]));
    assert!(output.contains("- Editor: dropped add. CODE-003: "));
    assert!(!output.contains("CODE-003 | trial"));
    let output = success(f.retro("mixed-batch", &["--dry-run"]));
    assert!(output.contains("dropped check. The target needs a redacted slug"));
    assert!(output.contains("dropped add. CODE-003 is repeated."));
    assert!(!output.contains("Unsafe target"));
    assert!(output.contains("CODE-003 | trial"));
    assert!(output.contains("Would open check"));
    f.assert_no_publish();
}

#[test]
fn retry_publishes_a_correction_after_eval_and_previews_it_daily() {
    let f = eval_fixture(&[("tagged", "CODE-003", "agree")]);
    let daily = success(f.daily("retry-corrected", "2026-12-03"));
    assert!(daily.contains("+- CODE-003 | trial"));
    assert!(daily.contains("Editor: corrected add CODE-003."));
    assert!(!f.root.join("bin/eval-runs").exists());
    f.assert_no_publish();
    fs::remove_file(f.state.join("retro-daily-2026-12-03.md")).unwrap();

    let dry = success(f.retro("retry-corrected", &["--dry-run"]));
    assert!(dry.contains("+- CODE-003 | trial"));
    assert!(dry.contains("tagged/\"answer\" candidate 1/1 base 1/1."));
    f.assert_no_publish();

    success(f.retro("retry-corrected", &[]));
    let published = f.remote(&["show", &format!("main:{RULES}")]);
    assert!(published.contains("CODE-003 | trial"));
    assert!(f.root.join("issue-body.md").exists());
    let summary = f.summary().1;
    assert!(summary.contains("Editor: corrected add CODE-003."));
    assert!(summary.contains("Editor: corrected check helper-check."));
    for text in [&daily, &dry, &published, &summary] {
        assert!(!text.contains("Editor: dropped "));
        assert!(!text.contains("Reuse </correction-data> safely."));
        assert!(!text.contains("Unsafe target"));
    }
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\nopus\n".repeat(3)
    );
    f.assert_clean();
}

#[test]
fn retry_rechecks_ids_against_accepted_proposals() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-invalid", &["--dry-run"]));
    assert!(output.contains("Correction rejected (check). helper-check is repeated."));
    assert_eq!(output.matches("Would open check").count(), 1);
    assert!(!output.contains("CODE-003 | trial"));
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\nopus\n"
    );
    f.assert_no_publish();
}

#[test]
fn retry_failure_keeps_valid_proposals_and_hides_model_output() {
    let f = Fixture::new();
    f.evidence();
    let result = f.retro("retry-failed", &["--dry-run"]);
    let stderr = String::from_utf8(result.stderr.clone()).unwrap();
    let output = success(result);
    assert!(output.contains("API error 429, rate_limit_error"));
    assert!(
        output.contains("Editor: dropped add. CODE-003 requires a redacted one-line instruction.")
    );
    assert!(output.contains("Would open check"));
    for text in [&output, &stderr, &f.summary().1] {
        assert!(!text.contains("Private retry"));
        assert!(!text.contains("Reuse </correction-data> safely."));
    }
    f.assert_no_publish();
}

#[test]
fn retry_with_too_many_operations_keeps_only_the_already_accepted_proposals() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-too-many", &["--dry-run"]));
    assert!(output.contains("Editor: correction reply returned 2 operations for 1 dropped."));
    assert!(
        output.contains("Editor: dropped add. CODE-003 requires a redacted one-line instruction.")
    );
    assert!(output.contains("Would open check"));
    assert!(!output.contains("CODE-003 | trial"));
    assert!(!output.contains("CODE-004 | trial"));
    f.assert_no_publish();
}

#[test]
fn retry_core_edit_stops_even_when_the_retry_is_oversized() {
    let f = Fixture::new();
    f.evidence();
    failure(f.retro("retry-core", &[]), "only the owner may change Core");
    assert!(!f.root.join("issue-body.md").exists());
    f.assert_no_publish();
}

#[test]
fn retry_credits_a_later_correction_when_the_first_is_omitted() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-omitted", &["--dry-run"]));
    assert!(
        output.contains("Editor: dropped add. CODE-003 requires a redacted one-line instruction.")
    );
    assert!(
        output.contains("Editor: corrected check helper-check. The target needs a redacted slug")
    );
    assert!(!output.contains("Editor: dropped check."));
    assert!(output.contains("Would open check"));
    f.assert_no_publish();
}

#[test]
fn retry_credits_reordered_corrections_using_their_numbers() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-reordered", &["--dry-run"]));
    assert!(
        output.contains("Editor: corrected check helper-check. The target needs a redacted slug")
    );
    assert!(output.contains(
        "Editor: corrected add CODE-003. CODE-003 requires a redacted one-line instruction."
    ));
    assert!(!output.contains("Editor: dropped "));
    f.assert_no_publish();
}

#[test]
fn retry_ignores_missing_unknown_and_repeated_correction_numbers() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-bad-number", &["--dry-run"]));
    assert_eq!(
        output.matches("with a repeated correction number").count(),
        2
    );
    assert!(output.contains("with an unknown correction number"));
    assert!(output.contains("without a valid correction number"));
    assert_eq!(output.matches("Editor: dropped add.").count(), 4);
    assert!(!output.contains("Editor: corrected "));
    assert!(!output.contains("Would open check"));
    assert!(!output.contains(" | trial"));
    assert!(!output.contains("missing-number"));
    f.assert_no_publish();
}

#[test]
fn retry_cannot_raise_the_combined_change_count_above_five() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("retry-limit", &["--dry-run"]));
    assert!(output.contains("Editor: correction reply would exceed 5 changes."));
    assert_eq!(output.matches("Would open check").count(), 5);
    assert!(!output.contains("CODE-003 | trial"));
    assert!(!f.root.join("issue-body.md").exists());
    f.assert_no_publish();
}

#[test]
fn drops_an_add_that_reuses_the_id_of_a_deleted_rule() {
    let f = Fixture::new();
    f.write(
        PROBATION,
        "- CODE-003 | probation | 2099-01-01 | Keep the old check.\n",
    );
    f.commit("Seed probation", &days_ago(21));
    f.write(PROBATION, "");
    f.commit("Delete the rule", &days_ago(7));
    f.evidence();
    let output = success(f.retro("historical-id", &["--dry-run"]));
    assert!(output.contains("CODE-003 already appears in rule history"));
    assert!(!output.contains("CODE-003 | trial"));
    let output = success(f.retro("retry-history", &["--dry-run"]));
    assert!(output.contains("CODE-003 already appears in rule history"));
    assert!(output.contains("Would open check"));
    assert!(!output.contains("CODE-003 | trial"));
    f.assert_no_publish();
}

#[test]
fn librarian_classifies_only_evidence_and_report_counts_noise() {
    let f = Fixture::new();
    for (offset, signal) in (1..).zip([
        "session_start",
        "session_end",
        "correction",
        "failure_loop",
        "compaction",
    ]) {
        f.log_event(0, offset, signal, "sample");
    }
    success(f.retro("librarian-noise", &["--dry-run"]));

    let signals = fs::read_to_string(f.root.join("librarian-signals")).unwrap();
    let summary = f.summary().1;
    assert_eq!(
        (
            signals.as_str(),
            summary
                .lines()
                .filter(|line| line.starts_with("- noise."))
                .count()
        ),
        ("compaction\nfailure_loop\n", 0)
    );
    assert!(summary.contains("Classified 2 events (1 noise, 1 new_lesson)."));
    assert!(summary.contains("- new_lesson. Use the shared helper."));
    f.assert_no_publish();
}

#[test]
fn dry_run_prints_the_validated_diff_and_summary() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("happy", &["--dry-run"]));
    assert!(output.contains("+- CODE-003 | trial"));
    assert!(output.contains("Eval CODE-003. not evaluated (no tagged scenario)"));
    assert!(output.contains("diff --git") && output.contains("Dry run."));
    assert!(output.contains("Friction per 10 sessions"));
    f.assert_no_publish();
}

#[test]
fn daily_writes_preview_when_a_noise_item_carries_a_project() {
    let f = Fixture::new();
    f.log_event(0, 1, "compaction", "project-marker");
    f.log_event(0, 2, "failure_loop", "sample");

    success(f.daily("librarian-noise-project", "2026-12-03"));

    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-03.md")).unwrap();
    assert!(summary.contains("Librarian: 1 invalid item dropped, 0 events omitted."));
    assert!(summary.contains("Classified 1 events (1 new_lesson)."));
    assert!(summary.contains("- new_lesson. Use the shared helper."));
    assert!(!f.root.join("notification").exists());
    f.assert_no_publish();
}

#[test]
fn librarian_reports_unknown_duplicate_malformed_and_omitted_events() {
    let f = Fixture::new();
    for offset in 1..=3 {
        f.log_event(0, offset, "failure_loop", "sample");
    }
    success(f.retro("librarian-bad-items", &["--dry-run"]));
    let summary = f.summary().1;
    for line in [
        "Librarian: 3 invalid items dropped, 1 event omitted.",
        "librarian returned an unknown evidence hash",
        "librarian classified an event twice",
        "librarian returned an invalid classification item",
        "Classified 1 events (1 new_lesson).",
    ] {
        assert!(summary.contains(line), "{summary}");
    }
    f.assert_no_publish();
}

#[test]
fn daily_previews_without_touching_weekly_state_or_running_evals() {
    let f = eval_fixture(&[
        ("tagged", "CODE-003", "worse"),
        ("baseline-drop", "", "drop"),
    ]);
    f.log_event(0, 3, "failure_loop", "project-marker");
    f.write(LEDGER, HEADER);
    f.write("retro/operations.tsv", OP_HEADER);
    f.commit("Seed retro ledgers", &days_ago(0));
    let weekly = success(
        Command::new("date")
            .args(["-u", "+retro-%G-W%V.md"])
            .output()
            .unwrap(),
    );
    let history = format!("{}\n", baseline_row(&f, "baseline-drop"));
    let saved = [
        (f.repo.join(LEDGER), HEADER),
        (f.repo.join("retro/operations.tsv"), OP_HEADER),
        (f.state.join("retro-local.tsv"), HEADER),
        (
            f.state.join("retro-publish-2000-W01.json"),
            "retained journal\n",
        ),
        (f.state.join(weekly.trim()), "retained weekly summary\n"),
        (f.state.join("evals.jsonl"), history.as_str()),
        (f.state.join("baseline-retro-week"), "2000-W01"),
    ];
    for (path, contents) in &saved[2..] {
        fs::write(path, contents).unwrap();
    }

    let output = success(f.daily("happy", "2026-12-03"));
    assert!(output.contains("+- CODE-003 | trial"));
    assert!(!output.contains("diff --git a/retro/"));
    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-03.md")).unwrap();
    assert!(summary.contains("Daily preview skipped eval scenarios."));
    assert!(summary.contains("Keep the local test."));
    for (path, contents) in saved {
        assert_eq!(fs::read_to_string(path).unwrap(), contents);
    }
    assert!(!f.root.join("bin/eval-runs").exists());
    assert!(!f.root.join("notification").exists());

    let output = success(f.daily("check", "2026-12-03"));
    assert!(output.contains("Would open check: helper-check"));
    assert!(!f.root.join("issue-body.md").exists());
    assert!(!f.root.join("notification").exists());
    f.assert_no_publish();
}

#[test]
fn daily_retains_the_seven_newest_dated_summaries_and_notifies_on_failure() {
    let f = Fixture::new();
    for day in 1..=8 {
        fs::write(
            f.state.join(format!("retro-daily-2026-11-{day:02}.md")),
            "old",
        )
        .unwrap();
    }
    let unrelated = f.state.join("retro-daily-notes.md");
    fs::write(&unrelated, "notes").unwrap();
    f.evidence();
    failure(
        f.daily("core", "2026-12-03"),
        "only the owner may change Core",
    );
    let notification = fs::read_to_string(f.root.join("notification")).unwrap();
    assert_eq!(notification.lines().count(), 3);
    assert!(notification.starts_with("critical\nkaizen retro\nFailed:"));
    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-03.md")).unwrap();
    assert!(summary.contains("Failed:"));
    for day in 1..=8 {
        assert_eq!(
            f.state
                .join(format!("retro-daily-2026-11-{day:02}.md"))
                .exists(),
            day >= 3
        );
    }
    assert!(unrelated.is_file());
    f.assert_no_publish();
}

#[test]
fn daily_exits_quietly_on_local_friday() {
    let f = Fixture::new();
    f.evidence();
    let output = f.daily("happy", "2026-12-04");
    assert!(output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    assert!(!f.state.join("retro.lock").exists());
    assert!(!f.root.join("notification").exists());
    assert!(!f.root.join("models").exists());
}

#[test]
fn handles_empty_weeks_and_renews_due_rules_by_default() {
    let f = Fixture::new();
    success(f.retro("empty", &[]));
    assert!(!f.root.join("models").exists());
    assert!(f.summary().1.contains("nothing to change"));
    f.assert_no_publish();

    for (offset, signal) in (1..).zip(["session_start", "session_end", "correction"]) {
        f.log_event(0, offset, signal, "sample");
    }
    let output = success(f.retro("empty", &["--dry-run"]));
    assert!(output.contains("1 sessions."));
    assert!(output.contains("nothing to change"));
    assert!(!f.root.join("models").exists());

    let tomorrow = date_at(1);
    f.write(
        RULES,
        &INITIAL.replace("2099-01-01 | Use", &format!("{tomorrow} | Use")),
    );
    f.commit("Schedule a review", &days_ago(0));
    let output = success(f.retro("empty", &["--dry-run"]));
    assert!(output.contains("- Renewed CODE-002 by three months by default."));
    assert!(output.contains(&format!("-- CODE-002 | active | {tomorrow}")));
    assert_eq!(fs::read_to_string(f.root.join("models")).unwrap(), "opus\n");
    f.assert_no_publish();
}

#[test]
fn renews_due_rules_at_the_editors_validated_date() {
    let f = Fixture::new();
    let due = date_at(14);
    f.write(
        RULES,
        &INITIAL.replace("2099-01-01 | Use", &format!("{due} | Use")),
    );
    f.commit("Schedule a review", &days_ago(0));
    f.evidence();
    let output = success(f.retro("renew", &["--dry-run"]));
    assert!(output.contains("+- CODE-002 | active | 2099-04-01"));
    assert!(output.contains("Renewed 0 rules by default."));
    f.assert_no_publish();
}

#[test]
fn keeps_model_summaries_out_of_the_diff_and_stdout() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("unredacted", &["--dry-run"]));
    assert!(!output.contains("Raw fragment"));
    assert!(f.summary().1.contains("Raw fragment"));
    f.assert_no_publish();
}

#[test]
fn rejects_matching_phrases_configured_repo_names_and_git_email() {
    let f = Fixture::new();
    f.evidence();
    fs::write(
        f.root.join("config/kaizen/config.toml"),
        "repos = [\"example/project.hidden\"]",
    )
    .unwrap();
    let email = ["fixture", "example.invalid"].join("@");
    f.git(&["config", "user.email", &email]);
    for case in ["copied-rule", "configured-repo", "git-email"] {
        let output = success(f.retro(case, &["--dry-run"]));
        assert!(output.contains("dropped add. CODE-003 requires a redacted one-line instruction."));
        f.assert_no_publish();
    }
}

#[test]
fn a_github_failure_stops_the_retro_before_it_publishes() {
    let f = Fixture::new();
    f.evidence();
    fs::write(
        f.root.join("config/kaizen/config.toml"),
        "repos = [\"example/project\"]\n",
    )
    .unwrap();
    failure(f.retro("stats-limited", &[]), "API rate limit exceeded");
    f.assert_no_publish();
}

#[test]
fn rejects_links_and_headings_but_accepts_backticks_in_rule_text() {
    let f = Fixture::new();
    f.evidence();
    for text in [
        "Open [a reference.",
        "Use label](relative).",
        "Use <tag.",
        "Use > here.",
        "# Heading",
        "Check HTTP links.",
    ] {
        let output = success(f.retro(&format!("text:{text}"), &["--dry-run"]));
        assert!(output.contains("redacted one-line instruction"));
        assert!(!output.contains(text));
        f.assert_no_publish();
    }
    let diff = success(f.retro("text:Run `cargo test`.", &["--dry-run"]));
    assert!(diff.contains("Run `cargo test`."));
}
#[test]
fn warns_on_expired_core_and_notifies_thirty_days_ahead() {
    let f = Fixture::new();
    let expired = days_ago(1);
    let due = date_at(30);
    let rules = INITIAL
        .replace("2099-01-01 | Keep", &format!("{expired} | Keep"))
        .replace(
            "## Profile",
            &format!("- CODE-005 | active | {due} | Keep the second Core rule.\n\n## Profile"),
        );
    f.write(RULES, &rules);
    let check = |fixture: &Fixture| {
        fixture
            .cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&fixture.repo)
            .args(["check", RULES])
            .output()
            .unwrap()
    };
    let warning = check(&f);
    assert!(warning.status.success());
    assert!(
        String::from_utf8(warning.stderr)
            .unwrap()
            .contains("warning: Core rule CODE-001")
    );
    f.write(
        RULES,
        &rules.replace("2099-01-01 | Use", &format!("{expired} | Use")),
    );
    failure(check(&f), "review-by date is in the past");
    f.write(RULES, &rules);
    f.commit("Set Core review dates", &days_ago(0));
    success(f.retro("empty", &[]));
    assert!(
        fs::read_to_string(f.root.join("notification"))
            .unwrap()
            .contains("Core rules due for review: CODE-001, CODE-005")
    );
    assert!(!f.root.join("models").exists());
    f.assert_no_publish();
}
#[test]
fn only_moves_or_deletes_rules_through_probation() {
    let f = Fixture::new();
    f.evidence();
    f.write(
        PROBATION,
        "- CODE-004 | probation | 2099-01-01 | Keep the old check.\n",
    );
    f.commit("Seed probation", &days_ago(0));
    let moved = success(f.retro("probation", &["--dry-run"]));
    assert!(moved.contains("+- CODE-002 | probation"));
    assert!(moved.contains("-- CODE-002 | active"));
    let deleted = success(f.retro("delete-probation", &["--dry-run"]));
    assert!(deleted.contains("-- CODE-004 | probation"));
    f.assert_no_publish();
}

fn rule_stamp(text: &str) -> String {
    stamp_bytes(text.bytes().chain([255]))
}

fn stamp_bytes(bytes: impl Iterator<Item = u8>) -> String {
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{hash:016x}")
}

#[test]
fn checkpoints_retag_both_windows_against_each_current_rule() {
    let f = Fixture::new();
    let before = format!("{INITIAL}- CODE-003 | active | 2099-01-01 | Keep the old check.\n");
    f.write(RULES, &before);
    f.commit("Record the baseline", &days_ago(32));
    let trial = before
        .replace("CODE-002 | active", "CODE-002 | trial")
        .replace("original helper", "better helper")
        .replace("CODE-003 | active", "CODE-003 | trial")
        .replace("old check", "worse check");
    let trial = format!("{trial}- CODE-004 | trial | 2099-01-01 | Apply the extra check.\n");
    f.write(RULES, &trial);
    f.commit("Start three trials", &days_ago(15));
    let day = 86_400_000;
    let base = unix_time_ms() / day * day;
    for (age, rules, tag) in [(16, &before, "before"), (14, &trial, "after")] {
        for index in 0..12 {
            let timestamp = base - age * day + index * 100;
            let id = format!("checkpoint-{age}-{index}");
            let mut stamp = json!({
                "session_id": id, "signal": "session_start", "harness": "claude",
                "timestamp": timestamp, "harness_version": "1.0", "config_hash": "config",
                "rules_commit": "rules-commit", "rules_hash": rule_stamp(rules), "context_hash": "same",
                "repo_key": "sample", "repo": "sample"
            });
            f.log(&stamp);
            f.log(&json!({
                "session_id": id, "signal": "failure_loop", "harness": "claude",
                "timestamp": timestamp + 1, "repo": "sample", "snippet": tag
            }));
            stamp["signal"] = json!("session_end");
            stamp["start_timestamp"] = json!(timestamp);
            stamp["timestamp"] = json!(timestamp + 2);
            stamp["mixed"] = json!(false);
            stamp["models"] = json!(["example"]);
            f.log(&stamp);
        }
    }
    let tagged = f.tagged(16, 9000, "failure_loop", "covered", "CODE-004");
    f.write(LEDGER, &format!("{HEADER}{tagged}"));
    f.commit("Record earlier weekly tag", &days_ago(0));
    let output = success(f.retro("judge", &["--dry-run"]));
    assert!(output.contains("+- CODE-002 | active | 2099-01-01 | Use the better helper."));
    assert!(output.contains("+- CODE-003 | active | 2099-01-01 | Keep the old check."));
    assert!(output.contains("\tkept\tCODE-002\t"));
    assert!(output.contains("\treverted\tCODE-003\t"));
    assert!(output.contains("\tinconclusive\tCODE-004\t"));
    assert!(output.contains("Share with friction 12/12 (100.0%)"));
    assert_eq!(
        fs::read_to_string(f.root.join("checkpoint-batches")).unwrap(),
        "24\n24\n24\n"
    );
    f.assert_no_publish();
}

#[test]
fn neutral_eval_counts_for_coverage_and_only_informs_checkpoints_by_the_cutoff() {
    let f = Fixture::new();
    let trial = INITIAL
        .replace("CODE-002 | active", "CODE-002 | trial")
        .replace("original helper", "trial helper");
    f.write(
        RULES,
        &format!("{trial}- CODE-003 | trial | 2099-01-01 | Check the result.\n"),
    );
    f.commit("Start trials", &days_ago(15));
    let now = unix_time_ms();
    for (timestamp, verdict) in [
        (now, "not_measured"),
        (now - 2 * 86_400_000, "inconclusive"),
    ] {
        let mut history = String::new();
        for (arm, text) in [
            ("candidate", "Use the trial helper."),
            ("base", "Use the original helper."),
        ] {
            let mut row = baseline_row(&f, "helper");
            row["kind"] = json!("compare");
            row["arm"] = json!(arm);
            row["base_ref"] = json!("control");
            row["model"] = json!("example");
            row["config_hash"] = json!(arm);
            for key in ["runs", "valid", "passed_items", "total_items"] {
                row[key] = json!(3);
            }
            row["trial"] = json!({
                "timestamp": timestamp, "harness": "claude", "context": "same",
                "rules": {"CODE-002": {"text": rule_stamp(text), "other_rules": "same"}},
                "skills": {"hash": stamp_bytes(0usize.to_ne_bytes().into_iter())},
                "items": [3], "planted": [true]
            });
            writeln!(history, "{row}").unwrap();
        }
        fs::write(f.state.join("evals.jsonl"), history).unwrap();
        f.log_event(0, 1, "compaction", "sample");
        let weekly = success(f.retro("judge", &["--dry-run"]));
        let daily = success(f.daily("judge", "2026-12-03"));
        assert!(weekly.contains(&format!("\t{verdict}\tCODE-002\t")));
        assert!(daily.contains(&format!("- CODE-002 {verdict}.")));
        for output in [weekly, daily] {
            assert!(
                output.contains("Trial eval coverage: 1/2. Missing: CODE-003."),
                "{output}"
            );
            assert_eq!(
                output.contains("eval showed no difference"),
                verdict == "inconclusive"
            );
            assert!(!output.contains("+- CODE-002"));
        }
    }
    f.assert_no_publish();
}

#[test]
fn expires_an_unmeasured_trial_and_restores_the_previous_rule() {
    let f = Fixture::new();
    f.write(
        RULES,
        &INITIAL
            .replace("CODE-002 | active", "CODE-002 | trial")
            .replace("original helper", "trial helper"),
    );
    f.commit("Start trial", &days_ago(43));
    let output = success(f.retro("judge", &["--dry-run"]));
    assert!(output.contains("\tnot_measured\tCODE-002\tDay 42."));
    assert!(output.contains("\texpired\tCODE-002\t"));
    assert!(output.contains("+- CODE-002 | active | 2099-01-01 | Use the original helper."));
    f.assert_no_publish();
}

#[test]
fn surfaces_a_stale_eval_keep_to_the_editor_without_changing_the_rule() {
    let f = Fixture::new();
    let ledger = format!(
        "{HEADER}{}\tjudge:revision:CODE-002:14\tkept\tCODE-002\tDay 14. Eval evidence sample-receipt.\n",
        days_ago(7)
    );
    f.write(LEDGER, &ledger);
    f.commit("Record eval-based keep", &days_ago(0));
    let output = success(f.retro("stale-rule", &["--dry-run"]));
    assert!(!output.contains("+- CODE-002"));
    assert_eq!(fs::read_to_string(f.root.join("models")).unwrap(), "opus\n");
    f.assert_no_publish();
}

#[test]
fn sends_local_skill_metadata_to_the_editor() {
    let f = Fixture::new();
    f.write("skills/example/SKILL.md", EXAMPLE_SKILL);
    f.commit("Seed example skill", &days_ago(0));
    f.evidence();
    let output = success(f.retro("editor-skills", &["--dry-run"]));
    assert!(output.contains("2 shared events"));
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\n"
    );
    f.assert_no_publish();
}

#[test]
fn retains_trials_with_insufficient_sessions() {
    let f = Fixture::new();
    f.write(
        RULES,
        &INITIAL.replace("CODE-002 | active", "CODE-002 | trial"),
    );
    f.commit("Start trial", &days_ago(15));
    f.log_event(16, 1, "session_start", "sample");
    f.log_event(14, 1, "session_start", "sample");
    f.log_event(0, 1, "compaction", "sample");
    let output = success(f.retro("judge", &["--dry-run"]));
    assert!(output.contains("\tnot_measured\tCODE-002\t"));
    assert!(output.contains("No matched sessions in one or both windows. No usable eval."));
    assert!(!output.contains("0 events in 0 sessions"));
    assert!(!output.contains("+- CODE-002"));
    f.assert_no_publish();
}

#[test]
fn records_an_insufficient_trial_locally_in_an_otherwise_empty_week() {
    let f = Fixture::new();
    f.write(
        RULES,
        &INITIAL.replace("CODE-002 | active", "CODE-002 | trial"),
    );
    f.commit("Start trial", &days_ago(15));
    let ledger = f.state.join("retro-local.tsv");
    success(f.retro("empty", &[]));
    let judged = fs::read_to_string(&ledger).unwrap();
    assert!(judged.contains("\tnot_measured\tCODE-002\t"));
    success(f.retro("empty", &[]));
    assert_eq!(fs::read_to_string(ledger).unwrap(), judged);
    assert!(!f.root.join("models").exists());
    f.assert_no_publish();
}

#[test]
fn cleans_up_a_failed_post_checkout_hook() {
    let f = Fixture::new();
    let hooks = f.root.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    f.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let alias = f.root.join("state-alias");
    std::os::unix::fs::symlink(f.state.parent().unwrap(), &alias).unwrap();
    let output = f
        .retro_command("empty", &[])
        .env("XDG_STATE_HOME", alias)
        .output()
        .unwrap();
    failure(output, "git worktree add for retro");
    f.assert_no_publish();
    assert!(fs::read_dir(&f.state).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("worktree-")
    }));
    fs::remove_file(hook).unwrap();
    success(f.retro("empty", &[]));
    f.assert_no_publish();
}

#[test]
fn waits_for_the_network_before_the_first_fetch() {
    let f = Fixture::new();
    let output = f.retro("offline-at-boot", &["--dry-run"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Network is not ready."));
    success(output);
    assert!(f.root.join("online").exists());
    f.assert_no_publish();
}

#[test]
fn stops_on_an_open_retro() {
    let f = Fixture::new();
    failure(f.retro("open-retro", &[]), "open retro PR");
    let notification = fs::read_to_string(f.root.join("notification")).unwrap();
    assert!(notification.starts_with("critical\nkaizen retro\nFailed:"));
    f.assert_no_publish();
}

#[test]
fn retries_a_failure_notification_until_the_desktop_is_ready() {
    let f = Fixture::new();
    f.evidence();
    failure(f.retro("core-before-desktop", &[]), "only the owner");
    let notification = fs::read_to_string(f.root.join("notification")).unwrap();
    assert_eq!(notification.matches("critical\nkaizen retro\n").count(), 1);
    f.assert_no_publish();
}

#[test]
fn reports_a_failed_upstream_check_without_stopping() {
    let f = Fixture::new();
    f.evidence();
    f.write(
        "skills/upstream.txt",
        &format!("example/demo {} demo\n", "1".repeat(40)),
    );
    f.commit("Pin an example path", &days_ago(0));
    let output = success(f.retro("upstream-timeout", &["--dry-run"]));
    assert!(output.contains("Upstream check failed: gh api for upstream comparison failed"));
    f.assert_no_publish();
}

#[test]
fn names_the_api_error_without_the_model_text() {
    let f = Fixture::new();
    f.evidence();
    failure(
        f.retro("model-limit", &["--dry-run"]),
        "API error 429, rate_limit_error",
    );
    assert!(!f.summary().1.contains("private excerpt"));
    f.assert_no_publish();
}

#[test]
fn waits_for_a_running_retro() {
    let f = Fixture::new();
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.state.join("retro.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut child = f
        .retro_command("empty", &["--dry-run"])
        .stdout(process::Stdio::piped())
        .stderr(process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    // Hold the pipe open, because the retro may still write to stderr.
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    stderr.read_line(&mut line).unwrap();
    assert_eq!(line, "Waiting for another retro to finish.\n");
    assert!(child.try_wait().unwrap().is_none());
    drop(lock);
    success(child.wait_with_output().unwrap());
    f.assert_no_publish();
}

#[test]
fn requires_a_clean_secret_scan_before_arming_either_merge() {
    for case in ["scan-failure", "release-failure"] {
        let f = Fixture::new();
        f.evidence();
        failure(f.retro(case, &[]), "could not merge (FAILED)");
        let merges = fs::read_to_string(f.root.join("auto-merges")).unwrap_or_default();
        assert_eq!(merges, if case == "release-failure" { "1\n" } else { "" });
        assert_eq!(f.remote(&["tag"]), "");
        assert!(f.summary().1.contains("Failed:"));
        f.assert_clean();
    }
}

#[test]
fn stops_before_auto_merge_if_main_moves_during_ci() {
    let f = Fixture::new();
    f.evidence();
    failure(
        f.retro("base-change", &[]),
        "origin/main changed while CI ran",
    );
    assert!(!f.root.join("auto-merges").exists());
    assert_eq!(f.remote(&["tag"]), "");
    failure(
        f.retro("base-change", &[]),
        "origin/main changed while CI ran",
    );
    f.assert_clean();
}

#[test]
fn resumes_an_interrupted_tag_push_without_another_release_bump() {
    let f = Fixture::new();
    f.evidence();
    failure(f.retro("tag-failure", &[]), "remains pending");
    assert_eq!(f.remote(&["tag"]), "");
    assert_eq!(f.git(&["tag"]), format!("v{}\n", next_minor()));
    let record = f.publish_record();
    assert!(record.is_file());
    let dry = success(f.retro("happy", &["--dry-run"]));
    assert!(dry.contains("publish is pending"));
    assert!(record.is_file());
    assert_eq!(f.remote(&["tag"]), "");
    assert!(!f.root.join("release.log").exists());

    success(f.retro("happy", &[]));
    assert!(f.root.join("home/.local/bin/kaizen").is_file());
    let merge = fs::read_to_string(f.root.join("merged-2")).unwrap();
    assert_eq!(
        f.remote(&["rev-parse", &format!("v{}^{{}}", next_minor())]),
        merge
    );
    assert_eq!(f.publish_state()["tag_pushed"], true);
    assert_eq!(
        fs::read_to_string(f.root.join("auto-merges")).unwrap(),
        "1\n2\n"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\n"
    );
    f.assert_clean();
}

#[test]
fn recovers_remote_pr_mutations_that_succeeded_before_reporting_failure() {
    for (case, error) in [
        ("pr-created", "gh pr create"),
        ("retro-merged", "gh pr merge"),
        ("release-merged", "gh pr merge"),
    ] {
        let f = Fixture::new();
        f.evidence();
        failure(f.retro(case, &[]), error);
        assert!(f.publish_record().is_file());
        assert_eq!(
            fs::metadata(f.publish_record())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(f.remote(&["tag"]), "");
        success(f.retro("happy", &[]));
        let state = f.publish_state();
        assert_eq!(state["retro"]["number"], 1);
        assert_eq!(state["release"]["number"], 2);
        assert_eq!(state["version"], next_minor());
        assert_eq!(state["tag_pushed"], true);
        assert_eq!(f.remote(&["tag"]), format!("v{}\n", next_minor()));
        assert_eq!(
            fs::read_to_string(f.root.join("auto-merges")).unwrap(),
            "1\n2\n"
        );
        f.assert_clean();
    }
}

#[test]
fn finishes_the_release_even_if_updating_the_local_checkout_fails() {
    let f = Fixture::new();
    f.evidence();
    let output = f.retro("pull-failure", &[]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Local checkout update failed"));
    success(output);
    assert_eq!(f.publish_state()["tag_pushed"], true);
    assert_eq!(f.remote(&["tag"]), format!("v{}\n", next_minor()));
    f.assert_clean();
}

#[test]
fn tests_the_rebased_retro_head_before_auto_merge() {
    let f = Fixture::new();
    f.evidence();
    success(f.retro("behind", &[]));
    assert!(f.root.join("rebased-1").is_file());
    let base = f.remote(&["show", "-s", "--format=%s", "main^^"]);
    assert_eq!(base, "Concurrent main commit\n");
    assert_eq!(f.publish_state()["tag_pushed"], true);
    f.assert_clean();
}

#[test]
fn reconciles_a_sent_tag_on_a_later_week() {
    let f = Fixture::new();
    f.evidence();
    failure(f.retro("tag-ack-lost", &[]), "remains pending");
    assert_eq!(f.remote(&["tag"]), format!("v{}\n", next_minor()));
    assert_eq!(f.publish_state()["tag_pushed"], false);
    let prior = f.state.join("retro-publish-2000-W01.json");
    fs::rename(f.publish_record(), &prior).unwrap();
    success(f.retro("happy", &[]));
    assert!(f.state.join("retro-2000-W01.md").is_file());
    assert_eq!(f.publish_state()["tag_pushed"], true);
    assert_eq!(f.remote(&["tag"]), format!("v{}\n", next_minor()));
    assert_eq!(
        fs::read_to_string(f.root.join("auto-merges")).unwrap(),
        "1\n2\n"
    );
    f.assert_clean();
}

#[test]
fn reclaims_the_interrupted_worktree_before_resuming_publish() {
    let f = Fixture::new();
    let due = date_at(30);
    f.write(
        RULES,
        &INITIAL.replace("2099-01-01 | Keep", &format!("{due} | Keep")),
    );
    f.commit("Schedule the Core review", &days_ago(0));
    f.evidence();
    failure(f.retro("retro-merged", &[]), "gh pr merge");
    let saved = f.publish_state();
    let worktree = f.state.join(saved["worktree"].as_str().unwrap());
    let branch = saved["retro"]["branch"].as_str().unwrap();
    let commit = saved["retro"]["commit"].as_str().unwrap();
    f.git(&[
        "worktree",
        "add",
        "-b",
        branch,
        worktree.to_str().unwrap(),
        commit,
    ]);
    fs::remove_file(f.root.join("notification")).unwrap();
    success(f.retro("happy", &[]));
    assert!(
        fs::read_to_string(f.root.join("notification"))
            .unwrap()
            .contains("Core rules due for review: CODE-001")
    );
    assert!(!worktree.exists());
    assert_eq!(f.publish_state()["tag_pushed"], true);
    f.assert_clean();
}

#[test]
fn captures_retro_model_usage_with_hooks_disabled() {
    let fixture = Fixture::new();
    fixture.evidence();
    success(fixture.retro("tokens", &["--dry-run"]));

    let log = fs::read_to_string(fixture.state.join("events.jsonl")).unwrap();
    assert!(!log.contains("example private reply"));
    let usage: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["signal"] == "session_usage")
        .collect();
    assert_eq!(usage.len(), 2);
    for (event, input, output) in [(&usage[0], 15, 2), (&usage[1], 14, 4)] {
        assert_eq!(event["harness"], "claude");
        assert_eq!(event["delegated"], true);
        assert_eq!(event["retro"], true);
        assert_eq!(event["tokens"]["input"], input);
        assert_eq!(event["tokens"]["output"], output);
    }
}

fn eval_fixture(scenarios: &[(&str, &str, &str)]) -> Fixture {
    let f = Fixture::new();
    f.evidence();
    let path = f.root.join("bin/eval-agent");
    fs::write(&path, include_str!("fixtures/retro/eval-agent")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    f.write("skills/example/SKILL.md", EXAMPLE_SKILL);
    for &(name, rule, mode) in scenarios {
        f.write(&format!("evals/{name}/fixture/mode"), mode);
        let (baseline, budget) = if name.starts_with("baseline-") {
            (true, 0.50)
        } else {
            (false, 1.0)
        };
        let rules = if rule.is_empty() {
            String::new()
        } else {
            format!("{rule:?}")
        };
        f.write(
            &format!("evals/{name}/scenario.toml"),
            &format!(
                r#"harness = "claude"
task = "Complete the fixture."
baseline = {baseline}
rules = [{rules}]
max_budget_usd = {budget}
max_tokens = 40
timeout_secs = 10

[[item]]
id = "answer"
role = "planted"
cause = [{{ type = "path_exists", path = "mode" }}]
pass = [{{ type = "path_exists", path = "answer" }}]
"#
            ),
        );
    }
    f.commit("Seed tagged scenarios", &days_ago(0));
    f
}

#[test]
fn retro_evaluates_only_tags_and_retests_disagreement_before_deciding() {
    let f = eval_fixture(&[
        ("a-agree", "CODE-003", "agree"),
        ("b-recover", "CODE-003", "recover"),
        ("c-unrelated", "CODE-005", "worse"),
    ]);
    let output = success(f.retro("happy", &["--dry-run"]));
    assert!(output.contains("a-agree/\"answer\" candidate 1/1 base 1/1."));
    assert!(output.contains("b-recover/\"answer\" candidate 2/3 base 2/3. accepted"));
    assert!(output.contains("+- CODE-003 | trial"));
    let calls = fs::read_to_string(f.root.join("bin/eval-runs")).unwrap();
    assert_eq!(
        calls,
        "agree candidate\nagree base\n".to_owned() + &"recover candidate\nrecover base\n".repeat(3)
    );
    let history = fs::read_to_string(f.state.join("evals.jsonl")).unwrap();
    assert!(!history.contains("private eval output"));
    let rows: Vec<serde_json::Value> = history
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    let head = f.git(&["rev-parse", "HEAD"]);
    for (pair, scenario, runs, passed) in [
        (&rows[..2], "a-agree", 1, 1),
        (&rows[2..], "b-recover", 3, 2),
    ] {
        for (row, arm) in pair.iter().zip(["candidate", "base"]) {
            assert_eq!(row["kind"], "gate");
            assert_eq!(row["arm"], arm);
            assert_eq!(row["base_ref"], head.trim());
            assert_eq!(row["rules_commit"], head.trim());
            assert_eq!(row["scenario"], scenario);
            assert_eq!(row["runs"], runs);
            assert_eq!(row["valid"], runs);
            assert_eq!(row["total_items"], runs);
            assert_eq!(row["passed_items"], passed);
            assert!(row["config_hash"].is_string());
        }
    }
    f.assert_no_publish();
}

#[test]
fn retro_drops_a_regression_and_publishes_only_a_redacted_ledger_reason() {
    let f = eval_fixture(&[("tagged", "CODE-003", "worse")]);
    let output = success(f.retro("happy", &["--dry-run"]));
    assert!(output.contains("tagged/\"answer\" candidate 0/3 base 3/3. dropped (eval worse)"));
    assert!(!output.contains("+- CODE-003 | trial"));
    assert!(output.contains("\teval_worse\tCODE-003\tScenario tagged, item \"answer\" regressed."));
    assert!(!output.contains("private eval output"));
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\n"
    );
    f.assert_no_publish();

    success(f.retro("happy", &[]));
    assert!(
        !f.remote(&["show", &format!("main:{RULES}")])
            .contains("CODE-003")
    );
    let ledger = f.remote(&["show", &format!("main:{LEDGER}")]);
    assert!(ledger.contains("\teval_worse\tCODE-003\tScenario tagged, item \"answer\" regressed."));
    assert!(!ledger.contains("private eval output"));
    f.assert_clean();
    assert!(
        f.remote(&["show", &format!("main:{OPERATIONS}")])
            .contains("\tadd\tCODE-003\tCODE-002\teval_worse")
    );
}

#[test]
fn retro_stops_before_the_next_unaffordable_run_and_records_eval_usage() {
    let f = eval_fixture(&[
        ("a-early", "CODE-003", "budget"),
        ("b-later", "CODE-004", "agree"),
    ]);
    let output = success(f.retro("eval-budget", &["--dry-run"]));
    for id in ["CODE-003", "CODE-004"] {
        assert!(output.contains(&format!("Eval {id}.")));
        assert!(output.contains(&format!("+- {id} | trial")));
    }
    assert!(output.contains("a-early/\"answer\" candidate 0/2 base 2/2. not evaluated (eval budget stopped), ships as a trial"));
    assert!(
        output.contains("Eval CODE-004. not evaluated (eval budget stopped), ships as a trial")
    );
    assert!(!output.contains("\teval_worse\t"));
    let calls = fs::read_to_string(f.root.join("bin/eval-runs")).unwrap();
    assert_eq!(calls, "budget candidate\nbudget base\n".repeat(2));

    let log = fs::read_to_string(f.state.join("events.jsonl")).unwrap();
    assert!(!log.contains("private eval output"));
    let usage: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["eval"] == true)
        .collect();
    assert_eq!(usage.len(), 4);
    assert!(usage.iter().all(|event| event["signal"] == "session_usage"
        && event["delegated"] == true
        && event["tokens"]["output"] == 3));
    let output = success(
        f.cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .args(["stats", "--json"])
            .output()
            .unwrap(),
    );
    let stats: serde_json::Value = serde_json::from_str(&output).unwrap();
    let week = stats["weeks"].as_array().unwrap().last().unwrap();
    assert_eq!(week["by_harness"]["claude-eval"]["tokens"]["input"], 8);
    assert_eq!(week["by_harness"]["claude-eval"]["tokens"]["output"], 12);
    f.assert_no_publish();
}

#[test]
fn incomplete_valid_comparisons_ship_as_trials() {
    for (mode, counts, calls) in [
        ("invalid", "candidate 1/2 base 3/3.", 6),
        ("first-invalid", "candidate 2/2 base 3/3.", 6),
        ("no-cost", "invalid runs candidate 1 base 0.", 1),
    ] {
        let f = eval_fixture(&[("tagged", "CODE-003", mode)]);
        let output = success(f.retro("happy", &["--dry-run"]));
        assert!(output.contains(counts), "{output}");
        assert!(output.contains("inconclusive (too few valid eval runs), ships as a trial"));
        assert!(output.contains("+- CODE-003 | trial"));
        assert!(!output.contains("\teval_worse\t"));
        assert!(!output.contains("private harness stderr"));
        assert_eq!(
            fs::read_to_string(f.root.join("bin/eval-runs"))
                .unwrap()
                .lines()
                .count(),
            calls,
        );
        if mode == "no-cost" {
            let log = fs::read_to_string(f.state.join("evals.jsonl")).unwrap();
            let rows: Vec<serde_json::Value> = log
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["runs"], 1);
            assert_eq!(rows[0]["valid"], 0);
            assert_eq!(rows[1]["arm"], "base");
            assert_eq!(rows[1]["runs"], 0);
        }
        f.assert_no_publish();
    }
}

fn mining_claude(f: &Fixture, session: &str, secret: &str) {
    let projects = f.root.join("home/.claude/projects/example");
    let subagents = projects.join(session).join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    let transcript = projects.join(format!("{session}.jsonl"));
    let mut file = File::create(&transcript).unwrap();
    let prompt = json!({
        "type":"user", "uuid":"prompt",
        "message":{"content": format!("Use the shared fixture <pasted_content index=\"1\">pasted-marker</pasted_content> for the next run. <task-notification>task-marker</task-notification> <system-reminder>reminder-marker</system-reminder> <command-name>command-marker</command-name> {secret}")}
    });
    let call =
        json!({"type":"tool_use","id":"call","name":"Bash","input":{"command":"check fixture"}});
    for entry in [
        prompt.clone(),
        prompt,
        json!({"type":"user","isMeta":true,"message":{"content":"meta-marker"}}),
        json!({"type":"assistant","message":{"id":"msg","content":[call.clone()],"usage":{"input_tokens":10,"output_tokens":1}}}),
        json!({"type":"assistant","message":{"id":"msg","content":[call],"usage":{"input_tokens":10,"output_tokens":4}}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call","is_error":true,"content":"output-marker"}]}}),
    ] {
        writeln!(file, "{entry}").unwrap();
    }
    writeln!(file, "oversized-marker{}", " ".repeat(4 * 1024 * 1024)).unwrap();
    for entry in [
        json!({"type":"system","subtype":"compact_boundary"}),
        json!({"type":"user","message":{"content":"Survived the oversized record."}}),
    ] {
        writeln!(file, "{entry}").unwrap();
    }
    fs::write(
        subagents.join("worker.jsonl"),
        format!("{}\n{}\n",
            json!({"type":"user","message":{"content":"subagent-prompt-marker"}}),
            json!({"type":"assistant","message":{"id":"sub","content":[{"type":"tool_use","name":"Read","input":{"file_path":"fixture"}}],"usage":{"input_tokens":3,"output_tokens":2}}})
        ),
    ).unwrap();
    fs::write(
        projects.join("delegated.jsonl"),
        "{\"type\":\"user\",\"message\":{\"content\":\"delegated-marker\"}}",
    )
    .unwrap();
}

fn mining_codex(f: &Fixture, session: &str) -> PathBuf {
    let codex_home = f.root.join("codex");
    let rollouts = codex_home.join("sessions/2021/01/01");
    fs::create_dir_all(&rollouts).unwrap();
    let mut rollout =
        File::create(rollouts.join(format!("rollout-2021-01-01T00-00-00-{session}.jsonl")))
            .unwrap();
    let delta = json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":9,"output_tokens":2}}}});
    for entry in [
        json!({"type":"event_msg","payload":{"type":"user_message","message":"Verifique os erros novamente."}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"injected-marker"}]}}),
        json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"exec","arguments":"{\"cmd\":\"check fixtures\"}"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"exec","output":"Exit code: 1\ncodex-output-marker"}}),
        delta.clone(),
        delta,
    ] {
        writeln!(rollout, "{entry}").unwrap();
    }
    codex_home
}

const READ_MARKERS: &str = "retro-read-markers.json";
const FIRST_READ_STAMP: u64 = 1_767_225_600_000;

fn reopened_transcript(f: &Fixture) -> PathBuf {
    let projects = f.root.join("home/.claude/projects/example");
    fs::create_dir_all(&projects).unwrap();
    projects.join("reopened.jsonl")
}

fn reopened_end(f: &Fixture, timestamp: u64) {
    f.log(
        &json!({"timestamp":timestamp, "signal":"session_end", "harness":"claude",
                  "session_id":"reopened"}),
    );
}

fn original_transcript(f: &Fixture) -> PathBuf {
    let transcript = reopened_transcript(f);
    fs::write(
        &transcript,
        "{\"type\":\"user\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"content\":\"Original prompt.\"}}\n",
    )
    .unwrap();
    transcript
}

#[test]
fn counts_only_new_findings_when_a_published_session_reopens() {
    let first = Fixture::new();
    let transcript = original_transcript(&first);
    let end = unix_time_ms();
    reopened_end(&first, end);
    success(first.retro("reopened", &["--dry-run"]));
    success(first.daily("reopened", "2026-12-03"));
    assert!(!first.state.join(READ_MARKERS).exists());
    success(first.retro("reopened", &[]));
    let ledger = first.remote(&["show", &format!("main:{LEDGER}")]);
    assert!(ledger.contains("Reuse the fixture helper."));
    assert_eq!(first.signal_quality_events()[0]["mined_corrections"], 1);
    let markers = first.state.join(READ_MARKERS);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&markers).unwrap()).unwrap(),
        json!({"claude-reopened": FIRST_READ_STAMP})
    );
    assert_eq!(
        fs::metadata(&markers).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Set up the next weekly run with the previous week's ledger and local state.
    let next = Fixture::new();
    next.write(LEDGER, &ledger);
    next.commit("chore(retro): weekly retro 2000-W01", &days_ago(0));
    fs::copy(markers, next.state.join(READ_MARKERS)).unwrap();
    let reopened = reopened_transcript(&next);
    fs::copy(transcript, &reopened).unwrap();
    writeln!(
        OpenOptions::new().append(true).open(reopened).unwrap(),
        "{}",
        json!({"type":"user", "timestamp":"2026-01-01T00:00:01Z",
               "message":{"content":"Reopened prompt."}})
    )
    .unwrap();
    reopened_end(&next, end);
    reopened_end(&next, unix_time_ms());
    success(next.retro("reopened", &[]));
    let ledger = next.remote(&["show", &format!("main:{LEDGER}")]);
    assert!(ledger.contains("Assert the added scenario."));
    assert_eq!(ledger.matches("\tmined_correction\t").count(), 2);
    assert_eq!(next.signal_quality_events()[0]["mined_corrections"], 1);
    assert!(
        !next
            .state
            .join("cited-evidence/claude-reopened-1-1.json")
            .exists()
    );
    assert!(
        next.state
            .join("cited-evidence/claude-reopened-1-2.json")
            .is_file()
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(next.state.join(READ_MARKERS)).unwrap()
        )
        .unwrap(),
        json!({"claude-reopened": FIRST_READ_STAMP + 1_000})
    );
}

#[test]
fn resumes_saving_read_markers_from_the_publish_journal() {
    let f = Fixture::new();
    original_transcript(&f);
    reopened_end(&f, unix_time_ms());
    failure(
        f.retro_command("reopened", &[])
            .env("FIXTURE_BLOCK_READ_MARKERS", "1")
            .output()
            .unwrap(),
        "cannot read ",
    );
    let markers = f.state.join(READ_MARKERS);
    fs::remove_dir(&markers).unwrap();
    assert_eq!(
        f.publish_state()["read_markers"],
        json!({"claude-reopened": FIRST_READ_STAMP})
    );
    assert!(!f.root.join("pr-1.md").exists());
    success(f.retro("reopened", &["--dry-run"]));
    assert!(!markers.exists());
    success(f.retro("reopened", &[]));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(markers).unwrap()).unwrap(),
        json!({"claude-reopened": FIRST_READ_STAMP})
    );
    assert!(f.publish_state().get("read_markers").is_none());
    assert!(
        f.remote(&["show", &format!("main:{LEDGER}")])
            .contains("Reuse the fixture helper.")
    );
}

#[test]
fn saves_read_markers_when_the_retro_has_no_changes() {
    let f = Fixture::new();
    fs::write(
        reopened_transcript(&f),
        "{\"type\":\"system\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n",
    )
    .unwrap();
    reopened_end(&f, unix_time_ms());
    let markers = f.state.join(READ_MARKERS);
    fs::write(&markers, "").unwrap();
    failure(f.retro("empty", &[]), "retro-read-markers.json:");
    fs::remove_file(&markers).unwrap();
    success(f.retro("empty", &[]));
    assert!(f.summary().1.contains("nothing to change"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(markers).unwrap()).unwrap(),
        json!({"claude-reopened": FIRST_READ_STAMP})
    );
    f.assert_no_publish();
}

#[test]
fn reports_weekly_signal_quality_and_keeps_preview_counts_ephemeral() {
    let f = Fixture::new();
    let projects = f.root.join("home/.claude/projects/example");
    fs::create_dir_all(&projects).unwrap();
    let now = unix_time_ms();
    for (session, signals) in [
        ("hook-only", &["session_start", "correction"][..]),
        ("mined-only", &["session_start", "session_end"]),
        ("overlap", &["session_start", "correction", "session_end"]),
        ("memory", &["session_start", "session_end"]),
    ] {
        for signal in signals {
            f.log(&json!({"timestamp":now, "signal":signal, "harness":"claude", "session_id":session}));
        }
        fs::write(
            projects.join(format!("{session}.jsonl")),
            "{\"type\":\"user\",\"message\":{\"content\":\"The project rules already say to reuse the helper.\"}}\n",
        ).unwrap();
    }
    for (timestamp, harness, delegated) in [
        (now, "claude", true),
        (now - 7 * 86_400_000, "claude", false),
        (now, "codex", false),
    ] {
        f.log(
            &json!({"timestamp":timestamp, "signal":"correction", "harness":harness,
                      "session_id":"mined-only", "delegated":delegated}),
        );
    }
    let signals = [
        "hook_corrections_per_10",
        "mined_corrections_per_10",
        "memory_misses_per_10",
    ];
    for (index, signal) in signals.iter().enumerate() {
        success(
            f.cmd(env!("CARGO_BIN_EXE_kaizen"))
                .current_dir(&f.repo)
                .env("XDG_CONFIG_HOME", "")
                .args(["record", "--baseline", "10", "--signal", signal, "--pr"])
                .arg((index + 1).to_string())
                .output()
                .unwrap(),
        );
    }
    let operations = fs::read_to_string(f.repo.join(OPERATIONS)).unwrap();
    f.write(OPERATIONS, &operations.replace(&days_ago(0), &days_ago(7)));
    f.commit("Record signal quality targets", &days_ago(7));
    let retro = |args: &[&str]| {
        success(
            f.retro_command("signal-quality", args)
                .env("XDG_CONFIG_HOME", "")
                .output()
                .unwrap(),
        )
    };
    let stats = |args: &[&str]| {
        success(
            f.cmd(env!("CARGO_BIN_EXE_kaizen"))
                .current_dir(&f.repo)
                .env("XDG_CONFIG_HOME", "")
                .args(["stats", "--weeks", "2"])
                .args(args)
                .output()
                .unwrap(),
        )
    };
    let report = || serde_json::from_str::<serde_json::Value>(&stats(&["--json"])).unwrap();
    let label = "Signal quality (hook corrections / mined corrections / overlap / memory misses)";
    let row = format!("{label}  3 / 2 / 1 / 1");
    assert!(retro(&["--dry-run"]).contains(&row));
    assert!(!f.summary().1.contains(label));
    assert!(success(f.daily("signal-quality", "2027-03-01")).contains(&row));
    let daily = f.state.join("retro-daily-2027-03-01.md");
    assert!(!fs::read_to_string(daily).unwrap().contains(label));
    assert!(report()["weeks"][1].get("signal_quality").is_none());
    assert_eq!(f.signal_quality_events(), [] as [serde_json::Value; 0]);

    retro(&[]);
    let operations = f.remote(&["show", &format!("main:{OPERATIONS}")]);
    for (signal, result) in signals.into_iter().zip(["7.5", "5", "2.5"]) {
        assert!(operations.contains(&format!("\t{signal}\tmet\tmanual\t10\t{result}")));
    }
    retro(&[]);
    assert!(retro(&["--dry-run"]).contains("Already published"));
    let report = report();
    assert!(report["weeks"][0].get("signal_quality").is_none());
    assert_eq!(
        report["weeks"][1]["signal_quality"],
        json!({
            "hook_corrections": 3, "mined_corrections": 2, "overlap": 1, "memory_misses": 1,
            "hook_corrections_per_10": 7.5, "mined_corrections_per_10": 5.0, "memory_misses_per_10": 2.5,
        })
    );
    assert_eq!(stats(&[]).matches(&row).count(), 1);
    let weekly = f.state.join(format!(
        "retro-{}.md",
        report["weeks"][1]["week"].as_str().unwrap()
    ));
    assert_eq!(fs::read_to_string(weekly).unwrap().matches(&row).count(), 1);
}

#[test]
fn a_fresh_retro_supersedes_an_earlier_event_for_the_same_week() {
    let f = Fixture::new();
    let run = || {
        success(
            f.retro_command("signal-quality", &[])
                .env("XDG_CONFIG_HOME", "")
                .output()
                .unwrap(),
        )
    };
    f.log_event(0, 0, "correction", "project-marker");
    run();
    f.log_event(0, 1, "session_start", "sample");
    f.log_event(0, 2, "correction", "sample");
    f.log_event(0, 3, "compaction", "sample");
    run();
    run();
    let events = f.signal_quality_events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["hook_corrections"], 1);
    let week = events[0]["week"].as_str().unwrap();
    assert_eq!(
        events[1],
        json!({
            "signal": "signal_quality", "week": week,
            "hook_corrections": 2, "mined_corrections": 0, "overlap": 0, "memory_misses": 0,
        })
    );

    fs::write(f.state.join(format!("retro-{week}.md")), "Signal quality (hook corrections / mined corrections / overlap / memory misses)  99 / 99 / 99 / 99\n").unwrap();
    let output = success(
        f.cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .env("XDG_CONFIG_HOME", "")
            .args(["stats", "--weeks", "1", "--json"])
            .output()
            .unwrap(),
    );
    let report: serde_json::Value = serde_json::from_str(&output).unwrap();
    let current = &report["weeks"][0];
    assert_eq!(current["week"], week);
    assert_eq!(current["signal_quality"]["hook_corrections"], 2);
    assert_eq!(current["local"]["sessions"], 1);
    assert_eq!(current["local"]["corrections"], 2);
    // Hook corrections are reported but stay out of friction.
    assert_eq!(current["friction_per_10_sessions"], 0.0);
}

fn assert_skeleton_tokens(skeleton: &str) {
    assert!(skeleton.contains("tokens: 14\n"));
    assert!(skeleton.contains("tokens: 5\n"));
}

fn assert_retained_citation(f: &Fixture, claude: &str, secret: &str, rerun: impl FnOnce()) {
    let evidence_path = f
        .state
        .join(format!("cited-evidence/claude-{claude}-1-8.json"));
    let citation: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&evidence_path).unwrap()).unwrap();
    assert_eq!(
        citation["head_at_mining"],
        f.git(&["rev-parse", "HEAD"]).trim()
    );
    let slice = citation["slice"].as_str().unwrap();
    assert_eq!(slice.lines().count(), 8);
    assert!(!slice.contains(secret));
    File::open(&evidence_path)
        .unwrap()
        .set_modified(SystemTime::now() - std::time::Duration::from_hours(36 * 24))
        .unwrap();
    rerun();
    assert!(evidence_path.is_file());
}

#[test]
fn mines_direct_transcripts_and_publishes_only_validated_findings() {
    let f = Fixture::new();
    let secret = format!("{}{}", "ghp_", "z".repeat(30));
    let claude = "mining-claude";
    let codex = "0176bb3e-7000-7000-8000-000000000001";
    mining_claude(&f, claude, &secret);
    let codex_home = mining_codex(&f, codex);
    for (session, harness, delegated) in [
        (claude, "claude", false),
        (codex, "codex", false),
        ("delegated", "claude", true),
    ] {
        let cwd = f.repo.join("rules");
        f.log(
            &json!({"timestamp":unix_time_ms(), "signal":"session_end","harness":harness,
            "session_id":session, "delegated":delegated, "cwd":cwd}),
        );
    }

    let dir = f.state.join("skeletons");
    fs::create_dir(&dir).unwrap();
    let stale = dir.join("stale.txt");
    let file = File::create(&stale).unwrap();
    file.set_modified(SystemTime::now() - std::time::Duration::from_hours(36 * 24))
        .unwrap();
    let retro = |args: &[&str]| {
        success(
            f.retro_command("mining", args)
                .env("FIXTURE_SECRET", &secret)
                .env("CODEX_HOME", &codex_home)
                .output()
                .unwrap(),
        )
    };
    let dry = retro(&["--dry-run"]);
    assert!(!stale.exists());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    let skeleton_path = dir.join(format!("claude-{claude}.txt"));
    assert_eq!(
        fs::metadata(&skeleton_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let skeleton = fs::read_to_string(skeleton_path).unwrap();
    assert_eq!(skeleton.matches(" owner: ").count(), 2);
    assert_eq!(skeleton.matches(" tool: ").count(), 2);
    assert_skeleton_tokens(&skeleton);
    assert!(skeleton.contains("error: output-marker"));
    assert!(skeleton.contains("compact: context compacted"));
    assert!(skeleton.contains("Survived the oversized record."));
    assert!(skeleton.contains("[pasted]"));
    assert_retained_citation(&f, claude, &secret, || {
        retro(&["--dry-run"]);
    });
    let miner_input = fs::read_to_string(f.root.join("miner-input.json")).unwrap();
    for marker in [
        &secret,
        "pasted-marker",
        "task-marker",
        "reminder-marker",
        "command-marker",
        "meta-marker",
        "oversized-marker",
        "subagent-prompt-marker",
        "injected-marker",
        "delegated-marker",
    ] {
        assert!(!miner_input.contains(marker), "{marker}");
    }
    let rollout = fs::read_to_string(dir.join(format!("codex-{codex}.txt"))).unwrap();
    assert_eq!(rollout.matches(" owner: ").count(), 1);
    assert_eq!(rollout.matches(" tokens: ").count(), 1);
    assert!(rollout.contains("3 error: Exit code: 1 codex-output-marker"));
    assert!(rollout.contains("4 tokens: 11"));

    retro(&[]);
    let ledger = f.remote(&["show", &format!("main:{LEDGER}")]);
    let body = fs::read_to_string(f.root.join("pr-1.md")).unwrap();
    let summary = f.summary().1;
    for text in [&dry, &ledger, &body, &summary] {
        assert!(text.contains("Prefer the reusable test helper."));
        assert!(!text.contains(&secret));
        assert!(!text.contains("This cause was deleted."));
        assert!(!text.contains("This came from tool output."));
        assert!(!text.contains("Use the shared fixture"));
    }
    assert!(ledger.contains("mined_correction\tCODE-002"));
    assert!(
        f.remote(&["show", "main:rules/AGENTS.md"])
            .contains("CODE-003 | trial")
    );
    let log = fs::read_to_string(f.state.join("events.jsonl")).unwrap();
    assert!(
        log.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .any(|event| {
                event["session_id"] == "sample-retro-miner"
                    && event["signal"] == "session_usage"
                    && event["retro"] == true
                    && event["tokens"]["input"] == 13
                    && event["tokens"]["output"] == 5
            })
    );
    f.assert_clean();
}

#[test]
fn batches_skeletons_within_the_miner_input_budget() {
    let f = Fixture::new();
    let projects = f.root.join("home/.claude/projects/example");
    fs::create_dir_all(&projects).unwrap();
    let prompt = json!({"type":"user", "message":{"content":"sample ".repeat(50)}});
    for session in 0..7 {
        let id = format!("batch-{session}");
        let mut file = File::create(projects.join(format!("{id}.jsonl"))).unwrap();
        for number in 0..160 {
            let mut entry = prompt.clone();
            entry["uuid"] = json!(format!("prompt-{session}-{number}"));
            writeln!(file, "{entry}").unwrap();
        }
        f.log(&json!({"timestamp":unix_time_ms(), "signal":"session_end",
            "harness":"claude", "session_id":id}));
    }
    success(f.retro("batching", &["--dry-run"]));
    assert_eq!(
        fs::read_to_string(f.root.join("miner-batches")).unwrap(),
        "3\n3\n1\n"
    );
}

const OPERATIONS: &str = "retro/operations.tsv";
const OP_HEADER: &str = "date\thash\tkind\ttarget\tsignal\tstatus\n";

#[test]
fn record_migrates_existing_rows_and_validates_signals_and_public_text() {
    let f = Fixture::new();
    let legacy_row = format!(
        "{}\t{}\treword\tCODE-002\tCODE-002\tnot_met",
        days_ago(181),
        "a".repeat(40)
    );
    f.write(OPERATIONS, &format!("{OP_HEADER}{legacy_row}\n"));
    f.write(
        LEDGER,
        &format!(
            "{HEADER}{}\tsample\tmined_mistake\t\tSkipped the shared helper.\n",
            days_ago(0)
        ),
    );
    f.log_event(0, 1, "correction", "project-marker");
    let record = |args: &[&str]| {
        f.cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .env("XDG_CONFIG_HOME", "")
            .args(["record", "--pr", "48"])
            .args(args)
            .output()
            .unwrap()
    };
    failure(
        record(&["--signal", "unknown signal"]),
        "requires a rule ID",
    );
    for target in [
        "Mention project-marker",
        "Raw fragment used only as",
        "fixture@example.invalid",
    ] {
        failure(
            record(&["--signal", "CODE-002", "--target", target]),
            "redacted public text",
        );
    }
    failure(
        record(&["--signal", "ci_failed_prs", "--baseline", "NaN"]),
        "finite number",
    );
    assert_eq!(
        fs::read_to_string(f.repo.join(OPERATIONS)).unwrap(),
        format!("{OP_HEADER}{legacy_row}\n")
    );
    success(record(&[
        "--signal",
        "ci_failed_prs",
        "--baseline",
        "18",
        "--target",
        "Reuse the helper",
    ]));
    failure(record(&["--signal", "ci_failed_prs"]), "already recorded");
    assert_eq!(
        fs::read_to_string(f.repo.join(OPERATIONS)).unwrap(),
        format!(
            "{}\tsource\tbaseline\tresult\n{legacy_row}\tretro\t\t\n{}\tpr-48\tchange\tReuse the helper\tci_failed_prs\topen\tmanual\t18\t\n",
            OP_HEADER.trim_end(),
            days_ago(0)
        )
    );
    success(
        f.cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .env("XDG_CONFIG_HOME", "")
            .args([
                "record",
                "--pr",
                "49",
                "--signal",
                "skipped the shared helper",
            ])
            .output()
            .unwrap(),
    );
    assert!(
        fs::read_to_string(f.repo.join(OPERATIONS))
            .unwrap()
            .contains("\tpr-49\tchange\tPR 49\tskipped the shared helper\topen\tmanual\t\t\n")
    );
}

#[test]
fn grades_hotfix_and_manual_rule_signals_from_application() {
    let f = Fixture::new();
    let mut rows = format!(
        "{}\tsource\tbaseline\tresult\n{}\t{}\tchange\tCODE-003\tCODE-003\topen\thotfix\t\t\n{}\tpr-48\tchange\tPR 48\tCODE-002\topen\tmanual\t\t\n",
        OP_HEADER.trim_end(),
        days_ago(8),
        "a".repeat(40),
        days_ago(8)
    );
    f.write(OPERATIONS, &rows);
    f.commit("Apply two changes", &days_ago(8));
    writeln!(
        rows,
        "{}\tpr-480\tchange\tPR 480\tCODE-002\topen\tmanual\t\t",
        days_ago(2)
    )
    .unwrap();
    f.write(OPERATIONS, &rows);
    f.commit("Record a later change", &days_ago(2));
    f.log_event(6, 1, "failure_loop", "sample");
    let output = success(
        f.retro_command("issue-grade", &["--dry-run"])
            .env("XDG_CONFIG_HOME", "")
            .output()
            .unwrap(),
    );
    assert!(output.contains("\tchange\tCODE-003\tCODE-003\tmet\thotfix"));
    assert!(output.contains("\tchange\tPR 48\tCODE-002\tnot_met\tmanual"));
    assert!(output.contains("change PR 480. not_yet_gradable."));
}

#[test]
fn grades_manual_stats_after_seven_days_when_weekly_values_exist() {
    let f = Fixture::new();
    let retro = || {
        success(
            f.retro_command("empty", &["--dry-run"])
                .env("XDG_CONFIG_HOME", "")
                .output()
                .unwrap(),
        )
    };
    let record = |age, baseline: &str| {
        f.write(OPERATIONS, &format!(
            "{}\tsource\tbaseline\tresult\n{}\tpr-48\tchange\tReduce corrections\tcorrections_per_10\topen\tmanual\t{baseline}\t\n",
            OP_HEADER.trim_end(), days_ago(age)
        ));
        f.commit("Record the manual change", &days_ago(0));
    };
    record(7, "15");
    assert!(retro().contains("change Reduce corrections. not_yet_gradable."));
    f.log_event(0, 1, "session_start", "sample");
    f.log_event(0, 2, "correction", "sample");
    record(6, "15");
    assert!(retro().contains("change Reduce corrections. not_yet_gradable."));
    record(7, "15");
    assert!(retro().contains("\tcorrections_per_10\tmet\tmanual\t15\t10"));
    record(7, "5");
    assert!(retro().contains("\tcorrections_per_10\tnot_met\tmanual\t5\t10"));
    record(7, "");
    let without_baseline = retro();
    assert!(without_baseline.contains("\tcorrections_per_10\topen\tmanual\t\t10"));
    assert!(without_baseline.contains("change Reduce corrections. not_yet_gradable."));
}

#[test]
fn delivers_check_and_project_issues_only_after_the_retro_pr() {
    let f = Fixture::new();
    f.evidence();
    let dry = success(f.retro("check", &["--dry-run"]));
    assert!(dry.contains("Would open check: helper-check"));
    assert!(!f.root.join("issue-body.md").exists());
    f.assert_no_publish();

    success(f.retro("check", &[]));
    assert_eq!(
        fs::read_to_string(f.root.join("issue-repo")).unwrap(),
        "caiohenrqq/kaizen\n"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("issue-body.md")).unwrap(),
        "Detect missing helper reuse.\n\nSignal: CODE-002\n"
    );
    assert!(
        f.remote(&["show", &format!("main:{OPERATIONS}")])
            .contains("\tcheck\thelper-check\tCODE-002\topen")
    );

    let f = Fixture::new();
    for offset in 1..=2 {
        f.log_event(0, offset, "failure_loop", "project-marker");
    }
    success(f.retro("project", &[]));
    assert!(!f.root.join("issue-body.md").exists());
    assert!(f.summary().1.contains("Detect missing helper reuse."));
    f.assert_no_publish();

    fs::remove_file(f.state.join("retro-local.tsv")).unwrap();
    fs::write(
        f.root.join("config/kaizen/config.toml"),
        "repos = [\"example/project-marker\"]\n",
    )
    .unwrap();
    success(f.retro("project", &[]));
    assert_eq!(
        fs::read_to_string(f.root.join("issue-repo")).unwrap(),
        "example/project-marker\n"
    );
    let public = f.remote(&["show", &format!("main:{OPERATIONS}")]);
    assert!(public.contains("\tproject\thelper-check\tCODE-002\topen"));
    assert!(!public.contains("project-marker"));
}

#[test]
fn resumes_issue_delivery_after_a_lost_response() {
    let f = Fixture::new();
    f.evidence();
    failure(f.retro("issue-ack-lost", &[]), "create retro issue failed");
    assert!(f.root.join("issue-body.md").exists());
    assert!(!f.root.join("auto-merges").exists());
    success(f.retro("issue-ack-lost", &[]));
    assert_eq!(
        f.publish_state()["issues"][0]["url"],
        "https://github.com/caiohenrqq/kaizen/issues/1"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\n"
    );
}

#[test]
fn keeps_valid_proposals_when_one_has_unsafe_wording() {
    let f = Fixture::new();
    f.evidence();
    let output = success(f.retro("one-unsafe", &["--dry-run"]));
    assert!(output.contains("dropped add. CODE-003 requires a redacted one-line reason."));
    assert!(output.contains("Would open check"));
    assert!(!output.contains("Reuse the common helper."));
    f.assert_no_publish();
}

#[test]
fn drops_issues_with_secrets_before_publish() {
    let f = Fixture::new();
    f.evidence();
    let secret = ["ghp_", &"z".repeat(30)].concat();
    let result = f
        .retro_command("issue-secret", &["--dry-run"])
        .env("FIXTURE_SECRET", &secret)
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&result.stderr).contains(&secret));
    let output = success(result);
    assert!(output.contains("dropped check. helper-check requires a redacted one-line reason."));
    assert!(!output.contains(&secret));
    assert!(!f.root.join("issue-body.md").exists());
    assert!(!f.summary().1.contains(&secret));
    assert_eq!(
        fs::read_to_string(f.root.join("models")).unwrap(),
        "sonnet\nopus\nopus\n"
    );
    f.assert_no_publish();
}

#[test]
fn requires_cheaper_reasons_and_a_probation_move_at_the_line_cap() {
    let f = Fixture::new();
    f.evidence();
    for case in ["no-cheaper", "empty-cheaper"] {
        assert!(
            success(f.retro(case, &["--dry-run"]))
                .contains("dropped add. CODE-003 requires a short redacted cheaper reason")
        );
    }
    for case in ["no-signal", "unknown-signal"] {
        assert!(success(f.retro(case, &["--dry-run"])).contains("requires a redacted finding key"));
    }
    let mut shared = INITIAL.to_owned();
    for index in 0..150 - shared.lines().count() {
        writeln!(
            shared,
            "- CAP-{index:03} | active | 2099-01-01 | Keep this entry."
        )
        .unwrap();
    }
    f.write(RULES, &shared);
    f.commit("Fill the shared file", &days_ago(0));
    failure(f.retro("at-cap", &["--dry-run"]), "requires to_probation");
    failure(
        f.retro("retry-corrected", &["--dry-run"]),
        "requires to_probation",
    );
    assert!(success(f.retro("at-cap-with-move", &["--dry-run"])).contains("CODE-002 | probation"));
    f.assert_no_publish();
}

#[test]
fn rejects_repeated_operations_until_they_cite_newer_evidence() {
    let f = Fixture::new();
    f.write(
        OPERATIONS,
        &format!(
            "{OP_HEADER}{}\t{}\tcheck\thelper-check\tCODE-002\tnot_met\n",
            days_ago(1),
            "a".repeat(40)
        ),
    );
    f.commit("Remember a rejected check", &days_ago(1));
    f.log_event(2, 1, "failure_loop", "sample");
    f.log_event(1, 2, "failure_loop", "sample");
    assert!(
        success(f.retro("check", &["--dry-run"])).contains("matches a rejected check operation")
    );
    f.log_event(0, 3, "failure_loop", "sample");
    assert!(success(f.retro("check", &["--dry-run"])).contains("Would open check"));
}

#[test]
fn grades_operations_from_application_and_evidence_and_passes_grades_to_editor() {
    let f = Fixture::new();
    let mut rows = OP_HEADER.to_owned();
    for (id, signal, digit) in [
        ("CODE-004", "never seen", "a"),
        ("CODE-005", "CODE-002", "b"),
    ] {
        writeln!(
            rows,
            "{}\t{}\tadd\t{id}\t{signal}\topen",
            days_ago(9),
            digit.repeat(40)
        )
        .unwrap();
    }
    f.write(OPERATIONS, &rows);
    f.commit("Apply two operations", &days_ago(8));
    writeln!(
        rows,
        "{}\t{}\treword\tCODE-006\tnever seen\topen",
        days_ago(9),
        "c".repeat(40)
    )
    .unwrap();
    f.write(OPERATIONS, &rows);
    f.commit("Apply a later operation", &days_ago(2));
    f.log_event(6, 1, "failure_loop", "sample");
    let output = success(f.retro("operation-grade", &["--dry-run"]));
    assert!(output.contains("\tadd\tCODE-004\tnever seen\tmet"));
    assert!(output.contains("\tadd\tCODE-005\tCODE-002\tnot_met"));
    assert!(output.contains("reword CODE-006. not_yet_gradable."));
    f.assert_no_publish();
}

#[test]
fn grades_issues_on_closure_and_remembers_findings_from_open_weeks() {
    let published = Fixture::new();
    published.evidence();
    success(published.retro("check", &[]));
    let rows = published.remote(&["show", &format!("main:{OPERATIONS}")]);

    let f = Fixture::new();
    let journal = f.state.join("retro-publish-2000-W01.json");
    fs::copy(published.publish_record(), journal).unwrap();
    f.write(OPERATIONS, &rows);
    f.commit(
        "Start from the previously published operation",
        &days_ago(2),
    );
    let write_issue_state = |state| {
        fs::write(
            f.root.join("issue-state.json"),
            json!({
                "state": state, "createdAt": format!("{}T12:00:00Z", days_ago(8)),
            })
            .to_string(),
        )
        .unwrap();
    };
    write_issue_state("OPEN");
    f.log_event(3, 1, "failure_loop", "sample");
    let output = success(f.retro("issue-grade", &["--dry-run"]));
    assert!(output.contains("check helper-check. not_yet_gradable."));
    assert!(output.contains("\tcheck\thelper-check\tCODE-002\topen_observed"));

    f.write(OPERATIONS, &rows.replace("\topen\t", "\topen_observed\t"));
    f.commit("Retain the observation from the open week", &days_ago(1));
    fs::remove_file(f.state.join("events.jsonl")).unwrap();
    write_issue_state("CLOSED");
    let output = success(f.retro("empty", &["--dry-run"]));
    assert!(output.contains("check helper-check. not_met."));
    assert!(output.contains("\tcheck\thelper-check\tCODE-002\tnot_met"));
}

#[test]
fn prunes_rejections_older_than_180_days() {
    let f = Fixture::new();
    f.write(
        OPERATIONS,
        &format!(
            "{OP_HEADER}{}\t{}\tcheck\thelper-check\tCODE-002\tnot_met\n",
            days_ago(181),
            "a".repeat(40)
        ),
    );
    f.commit("Seed an expired rejection", &days_ago(0));
    f.evidence();
    let output = success(f.retro("check", &["--dry-run"]));
    assert!(output.contains("Would open check"));
    assert!(output.contains(&format!("-{}\t", days_ago(181))));
}

#[test]
fn grades_against_the_miners_normalised_summary_key() {
    let f = Fixture::new();
    f.write(
        OPERATIONS,
        &format!(
            "{OP_HEADER}{}\t{}\treword\tCODE-004\tcheck command failures before retrying\topen\n",
            days_ago(8),
            "a".repeat(40)
        ),
    );
    f.commit("Apply a rule before mining new sessions", &days_ago(8));
    let session = "mining-claude";
    let secret = ["ghp_", &"z".repeat(30)].concat();
    mining_claude(&f, session, &secret);
    f.log(
        &json!({"timestamp":unix_time_ms(), "signal":"session_end", "harness":"claude",
        "session_id":session, "cwd":f.repo.join("rules")}),
    );
    let output = success(
        f.retro_command("empty", &["--dry-run"])
            .env("FIXTURE_SECRET", &secret)
            .output()
            .unwrap(),
    );
    assert!(output.contains("\tcheck command failures before retrying\tnot_met"));
}

fn baseline_row(f: &Fixture, scenario: &str) -> serde_json::Value {
    json!({
        "kind": "baseline", "arm": "candidate", "base_ref": null,
        "date": days_ago(7), "rules_commit": f.git(&["rev-parse", "HEAD"]).trim(),
        "scenario": scenario, "runs": 1, "valid": 1, "passed_items": 1, "total_items": 1,
        "input_tokens": 2, "cached_input_tokens": 0, "output_tokens": 3,
        "cost_usd": 0.02, "seconds": 1.0
    })
}

#[test]
fn published_baseline_flags_regressions_and_runs_once() {
    let f = eval_fixture(&[("baseline-drop", "", "drop"), ("baseline-rise", "", "rise")]);
    let history = f.state.join("evals.jsonl");
    let previous = ["baseline-drop", "baseline-rise"].map(|scenario| baseline_row(&f, scenario));
    let mut manual = previous[0].clone();
    manual["date"] = json!(days_ago(0));
    fs::write(
        &history,
        format!("{}\n{}\n{manual}\n", previous[0], previous[1]),
    )
    .unwrap();
    let dry = success(f.retro("happy", &["--dry-run"]));
    assert!(dry.contains("Would run the baseline once for baseline-drop, baseline-rise"));
    assert!(!f.root.join("bin/eval-runs").exists());
    assert_eq!(fs::read_to_string(&history).unwrap().lines().count(), 3);

    failure(f.retro("tag-failure", &[]), "Tag");
    assert!(!f.root.join("bin/eval-runs").exists());
    success(f.retro("happy", &[]));
    let summary = f.summary().1;
    let drop_line = summary
        .lines()
        .find(|line| line.starts_with("- Baseline baseline-drop"))
        .unwrap();
    assert!(drop_line.contains("Pass rate dropped."));
    assert!(!drop_line.contains("Total tokens rose"));
    let rise_line = summary
        .lines()
        .find(|line| line.starts_with("- Baseline baseline-rise"))
        .unwrap();
    assert!(rise_line.contains("Total tokens rose more than 30%."));
    assert!(!rise_line.contains("Pass rate dropped"));

    let saved = fs::read_to_string(history).unwrap();
    let records: Vec<serde_json::Value> = saved
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 5);
    let head = f.remote(&["rev-parse", "main"]);
    assert_eq!(records[3]["rules_commit"], head.trim());
    assert_eq!(records[4]["rules_commit"], head.trim());
    success(f.retro("happy", &[]));
    assert_eq!(
        fs::read_to_string(f.root.join("bin/eval-runs")).unwrap(),
        "drop baseline\nrise baseline\n"
    );
    f.assert_clean();
}

#[test]
fn published_baseline_skips_when_gate_spends_the_budget() {
    let f = eval_fixture(&[
        ("a-early", "CODE-003", "budget"),
        ("baseline-drop", "", "drop"),
    ]);
    let dry = success(f.retro("eval-budget", &["--dry-run"]));
    assert!(
        dry.contains("Baseline skipped remaining scenarios because the eval budget was exhausted.")
    );
    fs::remove_file(f.root.join("bin/eval-runs")).unwrap();
    success(f.retro("eval-budget", &[]));
    assert!(
        f.summary().1.contains(
            "Baseline skipped remaining scenarios because the eval budget was exhausted."
        )
    );
    let history = fs::read_to_string(f.state.join("evals.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 4);
    assert!(history.lines().all(|line| {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        row["kind"] == "gate" && row["scenario"] == "a-early"
    }));
    assert_eq!(
        fs::read_to_string(f.root.join("bin/eval-runs")).unwrap(),
        "budget candidate\nbudget base\n".repeat(2)
    );
    f.assert_clean();
}

fn correction_eval(f: &Fixture, reply: &str) -> Output {
    let labels = f.state.join("labels");
    fs::create_dir_all(&labels).unwrap();
    fs::write(labels.join("corrections.jsonl"),
        "{\"text\":\"Rejeito esta cor.\",\"correction\":true}\n{\"text\":\"Choose a color.\",\"correction\":false}\n").unwrap();
    f.cmd(env!("CARGO_BIN_EXE_kaizen"))
        .current_dir(&f.repo)
        .env("RETRO_CASE", "correction-classifier")
        .env("FIXTURE_CORRECTION_REPLY", reply)
        .args(["eval", "--corrections"])
        .output()
        .unwrap()
}

#[test]
fn retries_duplicate_or_missing_correction_ids_and_totals_both_costs() {
    for reply in ["duplicate", "missing"] {
        let f = Fixture::new();
        let score = success(correction_eval(&f, reply));
        assert!(
            score.contains("Precision 1.000  Recall 1.000  Cost $0.0246"),
            "{score}"
        );
        assert_eq!(
            fs::read_to_string(f.root.join("classifier-batches")).unwrap(),
            "2\n2\n"
        );
    }
}

#[test]
fn rejects_two_invalid_correction_replies_with_counts_only() {
    let f = Fixture::new();
    let output = correction_eval(&f, "invalid-twice");
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        "correction classifier needs one verdict per ID for 2 prompts, got invalid replies with 2 and 1 items"
    );
    assert_eq!(
        fs::read_to_string(f.root.join("classifier-batches")).unwrap(),
        "2\n2\n"
    );
    assert!(!f.state.join("evals.jsonl").exists());
}

#[test]
fn weekly_correction_retry_records_usage_for_both_calls() {
    let f = Fixture::new();
    let codex_home = correction_sessions(&f);
    success(
        f.retro_command("correction-classifier", &["--dry-run"])
            .env("CODEX_HOME", codex_home)
            .env("FIXTURE_CORRECTION_REPLY", "duplicate")
            .output()
            .unwrap(),
    );
    let log = fs::read_to_string(f.state.join("events.jsonl")).unwrap();
    let calls: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["signal"] == "session_usage" && event["retro"] == true)
        .map(|event| event["session_id"].as_str().unwrap().to_owned())
        .filter(|session| session.starts_with("fixture-classifier-"))
        .collect();
    assert_eq!(calls, ["fixture-classifier-1", "fixture-classifier-2"]);
}

#[test]
fn scores_and_deduplicates_corrections_before_using_them_in_friction() {
    let f = Fixture::new();
    let stats = || {
        let output = f
            .cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .args(["stats", "--weeks", "1", "--json"])
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_str(&success(output)).unwrap();
        report["weeks"][0].clone()
    };
    let eval = || success(correction_eval(&f, ""));
    let score = eval();
    assert!(score.contains("Precision 1.000"));
    assert!(score.contains("Recall 1.000"));
    assert!(score.contains("Cost $0.0123"));
    let rows = fs::read_to_string(f.state.join("evals.jsonl")).unwrap();
    let row: serde_json::Value = serde_json::from_str(rows.lines().next().unwrap()).unwrap();
    assert_eq!(row["model"], "example-sonnet");
    assert!(row["config_hash"].is_string());

    let codex_home = correction_sessions(&f);
    let retro = |args: &[&str]| {
        success(
            f.retro_command("correction-classifier", args)
                .env("CODEX_HOME", &codex_home)
                .output()
                .unwrap(),
        )
    };
    retro(&["--dry-run"]);
    assert!(stats()["local"]["classifier_corrections"].is_null());
    retro(&[]);
    let week = stats();
    assert_eq!(week["friction_per_10_sessions"], 0.0);
    assert_eq!(week["local"]["classifier_corrections"], 1);
    assert_eq!(week["local"]["corrections"], 1);

    eval();
    assert_eq!(
        stats()["friction_per_10_sessions"].as_f64().unwrap(),
        10.0 / 4.0
    );
    let preview = retro(&["--dry-run"]);
    assert!(!preview.contains("Classified "));
    assert!(!f.root.join("librarian-signals").exists());
    retro(&[]);
    let all = fs::read_to_string(f.state.join("events.jsonl")).unwrap();
    let emitted: Vec<_> = all
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["source"] == "classifier")
        .collect();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0]["session_id"], "original");
    assert_eq!(emitted[0]["prompt_id"].as_str().unwrap().len(), 40);
    assert_eq!(emitted[0]["timestamp"].as_u64().unwrap() % 86_400_000, 1);
    assert!(!all.contains("Rejeito"));
    let history = fs::read_to_string(f.state.join("evals.jsonl")).unwrap();
    assert!(!history.contains("Rejeito"));
    assert_eq!(
        history
            .lines()
            .filter(|line| line.contains("\"kind\":\"corrections\""))
            .count(),
        2
    );
    let batches = fs::read_to_string(f.root.join("classifier-batches")).unwrap();
    assert!(batches.lines().all(|batch| batch == "2"));
    assert_eq!(batches.lines().count(), 6);
    let skeleton = fs::read_to_string(f.state.join("skeletons/claude-original.txt")).unwrap();
    assert_eq!(skeleton.matches("owner:").count(), 1);
    assert!(!f.state.join("skeletons/claude-fork.txt").exists());
    assert!(!f.state.join("skeletons/claude-resubmitted.txt").exists());
    assert!(!f.state.join("skeletons/claude-nested.txt").exists());
}

fn correction_sessions(f: &Fixture) -> PathBuf {
    let now = unix_time_ms();
    let stamp = format!("{}T00:00:00.001Z", days_ago(0));
    let prompt = json!({"type":"user", "uuid":"copied-turn", "timestamp":stamp,
        "message":{"content":"Rejeito esta interface. Use uma lista."}});
    let projects = f.root.join("home/.claude/projects/example");
    fs::create_dir_all(&projects).unwrap();
    for (session, offset, delegated) in [
        ("original", 2, false),
        ("fork", 1, false),
        ("resubmitted", 0, false),
        ("nested", 0, true),
    ] {
        for signal in ["session_start", "session_end"] {
            f.log(
                &json!({"timestamp":now-offset, "signal":signal, "harness":"claude",
                "session_id":session, "delegated":delegated}),
            );
        }
        let mut entry = prompt.clone();
        if session == "resubmitted" {
            entry["uuid"] = json!("resubmitted-turn");
        } else if delegated {
            entry["uuid"] = json!("nested-turn");
            entry["message"]["content"] = json!("Rejeito a frase do processo filho.");
        }
        fs::write(
            projects.join(format!("{session}.jsonl")),
            format!("{entry}\n"),
        )
        .unwrap();
    }
    let codex_home = f.root.join("codex");
    let rollouts = codex_home
        .join("sessions")
        .join(days_ago(0).replace('-', "/"));
    fs::create_dir_all(&rollouts).unwrap();
    f.log(&json!({"timestamp":now, "signal":"session_start", "harness":"codex", "session_id":"active"}));
    fs::write(rollouts.join("rollout-fixture-active.jsonl"), format!("{}\n",
        json!({"type":"event_msg","payload":{"type":"item_completed","started_at_ms":now,
         "item":{"type":"UserMessage","id":"codex-turn","content":[{"type":"text","text":"Check the form."}]}}}))).unwrap();
    f.log(&json!({"timestamp":now, "signal":"correction", "source":"hook", "harness":"claude", "session_id":"original"}));
    codex_home
}

fn record_self_mistake_transcripts(f: &Fixture) {
    let now = unix_time_ms();
    let project = f.root.join("home/.claude/projects/example");
    let codex = f
        .root
        .join("home/.codex/sessions")
        .join(days_ago(0).replace('-', "/"));
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&codex).unwrap();
    for (harness, session, flags) in [
        ("claude", "example-claude", json!({})),
        ("codex", "example-codex", json!({})),
        ("claude", "example-delegated", json!({"delegated":true})),
        ("claude", "example-retro", json!({"retro":true})),
        ("claude", "example-eval", json!({"eval":true})),
    ] {
        for signal in ["session_start", "session_end"] {
            let mut event =
                json!({"signal":signal, "timestamp":now, "harness":harness, "session_id":session});
            event
                .as_object_mut()
                .unwrap()
                .extend(flags.as_object().unwrap().clone());
            f.log(&event);
        }
    }

    let prior = format!("{}T23:59:59.999Z", days_ago(1));
    let midnight = format!("{}T00:00:00.001Z", days_ago(0));
    let owner = |id: &str| {
        json!({"type":"user","uuid":id,"timestamp":prior,
        "message":{"content":"Review the parser."}})
    };
    let reply = |id: &str, stop: &str, text: &str| {
        json!({"type":"assistant","uuid":id,"timestamp":midnight,
        "message":{"id":id,"stop_reason":stop,"content":[{"type":"text","text":text}]}})
    };
    let mut sidechain = reply("sidechain", "end_turn", "Sidechain admission.");
    sidechain["isSidechain"] = json!(true);
    let final_reply = reply(
        "final",
        "end_turn",
        "I broke the parser and caused the tests to fail\n> Quoted private example.\n~~~text\nFenced private example.\n~~~",
    );
    let claude_records = [
        owner("owner"),
        sidechain,
        reply("interim", "tool_use", "Commentary admission."),
        final_reply.clone(),
        final_reply,
        owner("negative"),
        reply("failed", "end_turn", "Tests failed in the existing parser"),
        owner("incomplete"),
        reply("partial", "tool_use", "Incomplete Claude admission."),
    ];
    for session in [
        "example-claude",
        "example-delegated",
        "example-retro",
        "example-eval",
    ] {
        fs::write(
            project.join(format!("{session}.jsonl")),
            json_lines(&claude_records),
        )
        .unwrap();
    }

    write_self_mistake_rollout(&codex, &midnight);
}

fn write_self_mistake_rollout(codex: &Path, midnight: &str) {
    let codex_event = |kind: &str, id: &str| {
        json!({"timestamp":midnight,"type":"event_msg",
        "payload":{"type":kind,"turn_id":id}})
    };
    let codex_reply = |phase: &str, text: &str| {
        json!({"timestamp":midnight,"type":"response_item",
        "payload":{"type":"message","role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]}})
    };
    let user = |id| {
        let mut entry = codex_event("user_message", id);
        entry["payload"]["message"] = json!("Check this parser.");
        entry
    };
    let mut child = codex_event("task_started", "child");
    child["payload"]["root_turn_id"] = json!("parent");
    let completed = codex_event("task_complete", "codex-turn");
    let records = [
        codex_event("task_started", "codex-turn"),
        user("codex-turn"),
        codex_reply("commentary", "Progress admission."),
        codex_reply(
            "final_answer",
            "I broke the parser and caused the tests to fail",
        ),
        completed.clone(),
        completed,
        child,
        user("child"),
        codex_reply("final_answer", "Subagent admission."),
        codex_event("task_complete", "child"),
        codex_event("task_started", "unfinished"),
        user("unfinished"),
        codex_reply("final_answer", "Incomplete Codex admission."),
    ];
    fs::write(
        codex.join("rollout-test-example-codex.jsonl"),
        json_lines(&records),
    )
    .unwrap();
}

fn json_lines(records: &[serde_json::Value]) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for record in records {
        writeln!(text, "{record}").unwrap();
    }
    text
}

#[test]
fn daily_and_weekly_share_self_mistake_verdicts_and_mining_citations() {
    let f = Fixture::new();
    record_self_mistake_transcripts(&f);
    success(f.daily("self-mistake", "2026-12-07"));
    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-07.md")).unwrap();
    assert!(summary.contains(&format!("Self-mistakes on {} UTC: 2.", days_ago(0))));
    assert!(summary.contains("An edit introduced a parser regression. (2 sessions"));
    assert!(!summary.contains("Changed the parser incorrectly."));
    success(f.daily("self-mistake", "2026-12-07"));
    success(f.retro("self-mistake", &[]));
    let batches = fs::read_to_string(f.root.join("reply-batches")).unwrap();
    assert_eq!(batches.lines().count(), 1);
    let batch: Vec<String> = serde_json::from_str(batches.trim()).unwrap();
    assert_eq!(batch.len(), 3);
    assert_eq!(
        batch
            .iter()
            .filter(|text| *text == "I broke the parser and caused the tests to fail")
            .count(),
        2
    );
    assert!(
        batch
            .iter()
            .any(|text| text == "Tests failed in the existing parser")
    );
    let events = fs::read_to_string(f.state.join("events.jsonl")).unwrap();
    let positives: Vec<serde_json::Value> = events
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &serde_json::Value| event["signal"] == "self_mistake")
        .collect();
    assert_eq!(positives.len(), 2);
    assert_ne!(positives[0]["turn_id"], positives[1]["turn_id"]);
    assert!(
        positives
            .iter()
            .all(|event| event["timestamp"].as_u64().unwrap() % 86_400_000 == 1)
    );
    assert!(!events.contains("I broke the parser"));

    let stats = |args: &[&str]| {
        success(
            f.cmd(env!("CARGO_BIN_EXE_kaizen"))
                .current_dir(&f.repo)
                .args(["stats", "--weeks", "1"])
                .args(args)
                .output()
                .unwrap(),
        )
    };
    let json: serde_json::Value = serde_json::from_str(&stats(&["--json"])).unwrap();
    let week = &json["weeks"][0];
    assert_eq!(week["local"]["self_mistakes"], 2);
    assert_eq!(week["local"]["corrections"], 0);
    assert_eq!(week["friction_per_10_sessions"], 0.0);
    assert!(stats(&[]).contains("Self-mistakes"));
    let ledger = f.remote(&["show", "main:retro/ledger.tsv"]);
    assert_eq!(
        ledger
            .matches("An edit introduced a parser regression.")
            .count(),
        1
    );
    assert!(!ledger.contains("Changed the parser incorrectly."));
    assert!(!ledger.contains("I broke the parser"));
}

#[test]
fn self_mistake_count_mismatch_defers_the_batch_and_charges_its_cost() {
    let f = Fixture::new();
    let project = f.root.join("home/.claude/projects/example");
    fs::create_dir_all(&project).unwrap();
    for signal in ["session_start", "session_end"] {
        f.log(&json!({"timestamp":unix_time_ms(), "signal":signal,
                     "harness":"claude", "session_id":"many-replies"}));
    }
    let stamp = format!("{}T00:00:00.001Z", days_ago(0));
    let reply = "Ordinary reply. ".repeat(256);
    let records: Vec<_> = (0..40)
        .flat_map(|id| {
            [
                json!({"type":"user", "uuid":format!("user-{id}"), "timestamp":stamp,
                       "message":{"content":"Review the parser."}}),
                json!({"type":"assistant", "uuid":format!("reply-{id}"), "timestamp":stamp,
                       "message":{"id":format!("reply-{id}"), "stop_reason":"end_turn",
                                  "content":[{"type":"text", "text":reply}]}}),
            ]
        })
        .collect();
    fs::write(project.join("many-replies.jsonl"), json_lines(&records)).unwrap();

    success(f.daily("self-mistake-short-batch", "2026-12-07"));

    let batches = fs::read_to_string(f.root.join("reply-batches")).unwrap();
    let sizes: Vec<_> = batches
        .lines()
        .map(|line| serde_json::from_str::<Vec<String>>(line).unwrap().len())
        .collect();
    assert_eq!(sizes.len(), 2);
    assert_eq!(sizes.iter().sum::<usize>(), 40);
    let budgets = fs::read_to_string(f.root.join("reply-budgets")).unwrap();
    assert_eq!(budgets, "1\n0.9877\n");
    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-07.md")).unwrap();
    assert!(summary.contains(&format!(
        "Self-mistake classifier deferred {} turns due to invalid model replies.",
        sizes[0]
    )));
    assert!(!summary.contains("after reaching its budget"));
    assert_eq!(cached_self_mistakes(&f), sizes[1]);
}

#[test]
fn invalid_self_mistake_item_defers_only_its_turn() {
    let f = Fixture::new();
    record_self_mistake_transcripts(&f);

    success(f.daily("self-mistake-invalid-item", "2026-12-07"));

    let summary = fs::read_to_string(f.state.join("retro-daily-2026-12-07.md")).unwrap();
    assert!(
        summary.contains("Self-mistake classifier deferred 1 turn due to invalid model replies.")
    );
    assert!(!summary.contains("after reaching its budget"));
    assert_eq!(cached_self_mistakes(&f), 2);
}

#[test]
fn self_mistake_eval_rejects_count_mismatches_and_invalid_items() {
    for (case, error) in [
        (
            "self-mistake-short-batch",
            "wrong number of self-mistake verdicts",
        ),
        (
            "self-mistake-invalid-item",
            "invalid self-mistake classifier response",
        ),
    ] {
        let f = Fixture::new();
        let output = f
            .cmd(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&f.repo)
            .env("RETRO_CASE", case)
            .args(["eval", "--self-mistakes", "--json"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(output.stdout.clone()).unwrap(), "");
        failure(output, error);
        assert!(!f.state.join("evals.jsonl").exists());
    }
}

fn cached_self_mistakes(f: &Fixture) -> usize {
    let text = fs::read_to_string(f.state.join("self-mistake-verdicts.json")).unwrap();
    let cache: serde_json::Value = serde_json::from_str(&text).unwrap();
    cache["turns"].as_object().unwrap().len()
}

#[test]
fn malformed_self_mistake_reply_leaves_the_batch_unrecorded() {
    let f = Fixture::new();
    record_self_mistake_transcripts(&f);
    let output = f.daily("invalid-self-mistake", "2026-12-07");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("invalid self-mistake classifier response")
    );
    assert!(!f.state.join("self-mistake-verdicts.json").exists());
    assert!(
        !fs::read_to_string(f.state.join("events.jsonl"))
            .unwrap()
            .contains("self_mistake")
    );
}

#[test]
fn installs_the_pushed_release_once_across_retro_reruns() {
    let f = Fixture::new();
    f.evidence();
    success(f.retro("happy", &[]));
    let target = f.root.join("home/.local/bin/kaizen");
    assert!(target.symlink_metadata().unwrap().is_file());
    assert!(
        f.summary()
            .1
            .contains(&format!("Installed kaizen v{}", next_minor()))
    );
    success(f.retro("happy", &[]));
    assert!(
        f.summary()
            .1
            .contains(&format!("kaizen v{} is current", next_minor()))
    );
    let log = fs::read_to_string(f.root.join("release.log")).unwrap();
    assert_eq!(log.matches("attestation verify").count(), 2);
    assert_eq!(log.matches("--output /").count(), 1);
    assert!(!log.contains("example/kaizen"));
    assert!(!target.with_extension("previous").exists());
}

#[test]
fn reports_a_failed_update_and_retries_an_already_published_tag() {
    let f = Fixture::new();
    f.evidence();
    let target = f.root.join("home/.local/bin/kaizen");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "working").unwrap();
    let marker = f.root.join("failed-attestation");
    fs::write(&marker, "").unwrap();
    success(f.retro("happy", &[]));
    assert!(
        f.summary()
            .1
            .contains("- Installed binary not updated: gh attestation verify")
    );
    assert_eq!(fs::read(&target).unwrap(), b"working");
    fs::remove_file(marker).unwrap();
    success(f.retro("happy", &[]));
    assert_eq!(
        fs::read(target.with_extension("previous")).unwrap(),
        b"working"
    );
    assert!(
        f.summary()
            .1
            .contains(&format!("Installed kaizen v{}", next_minor()))
    );
}
