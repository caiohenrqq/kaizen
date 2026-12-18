use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const RULES: &str = "rules/AGENTS.md";
const INITIAL: &str = "\
## Core
> Only the owner changes this section.

## Profile

## Rules
- CODE-001 | active | 2099-01-01 | Use the original helper.
- CODE-002 | active | 2099-01-01 | Keep the original test.
";
const EVIDENCE: &str = "Three reviews requested the shared helper.";

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    remote: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let dir = std::env::temp_dir().join(format!(
                "kaizen-hotfix-test-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => break dir.canonicalize().unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        };
        let fixture = Self {
            remote: root.join("remote.git"),
            repo: root.join("checkout"),
            root,
        };
        let bin = fixture.root.join("bin");
        fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        fs::write(
            &gh,
            r#"#!/bin/sh
set -eu
printf '%s\n' "$@" >> "$FIXTURE_ROOT/gh-args"
case "$2" in
    create|view)
        printf '%s\n' 'hint: use an event subscription' \
            '    gh event listen --resource https://example.invalid/pull/1' \
            '  - Event notification guidance.' >&2
        if [ -f "$FIXTURE_ROOT/fail-$2" ]; then
            printf '%s\n' 'gh: request failed' '    Server refused the operation.' >&2
            exit 1
        fi
        ;;
esac
case "$2" in
    create)
        printf '%s\n' "$4" > "$FIXTURE_ROOT/base"
        printf '%s\n' "$6" > "$FIXTURE_ROOT/head"
        cat > "$FIXTURE_ROOT/pr-body"
        echo https://example.invalid/pull/1
        ;;
    merge) ;;
    update-branch)
        [ "$4" = --rebase ]
        : > "$FIXTURE_ROOT/rebased"
        ;;
    view)
        if [ -f "$FIXTURE_ROOT/drop-view" ]; then
            rm "$FIXTURE_ROOT/drop-view"
            echo 'Post "https://api.github.com/graphql": net/http: TLS handshake timeout' >&2
            exit 1
        fi
        if [ -f "$FIXTURE_ROOT/behind" ] && [ ! -f "$FIXTURE_ROOT/rebased" ]; then
            case "$7" in *BEHIND*) echo BEHIND ;; *) exit 98 ;; esac
            exit
        fi
        if [ -f "$FIXTURE_ROOT/failed-check" ]; then
            echo FAILED
            exit
        fi
        base=$(cat "$FIXTURE_ROOT/base")
        head=$(cat "$FIXTURE_ROOT/head")
        if [ -f "$FIXTURE_ROOT/checkout-hotfix" ]; then
            git worktree add --quiet "$FIXTURE_ROOT/hotfix" "$head"
        fi
        if [ ! -f "$FIXTURE_ROOT/missing-patch" ]; then
            cd "$FIXTURE_ROOT/remote.git"
            rebased=$(git commit-tree "$head^{tree}" -p "$base" -m "Rebased hotfix")
            git update-ref "refs/heads/$base" "$rebased"
        fi
        echo MERGED
        ;;
    *) exit 99 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        fixture.git(
            &fixture.root,
            &["init", "--bare", "--initial-branch=trunk", "remote.git"],
        );
        fixture.git(&fixture.root, &["clone", "remote.git", "checkout"]);
        fs::create_dir(fixture.repo.join("rules")).unwrap();
        fixture.write(INITIAL);
        fixture.git(&fixture.repo, &["add", "."]);
        fixture.git(&fixture.repo, &["commit", "-m", "Seed rules"]);
        fixture.git(&fixture.repo, &["push", "-u", "origin", "trunk"]);
        fixture
    }

    fn command(&self, program: &str) -> Command {
        let mut path = vec![self.root.join("bin")];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let mut command = Command::new(program);
        command
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("FIXTURE_ROOT", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        command
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        success(
            self.command("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap(),
        )
    }

    fn kaizen(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_kaizen"))
            .current_dir(&self.repo)
            .args(args)
            .output()
            .unwrap()
    }

    fn hotfix(&self, id: &str) -> Output {
        self.kaizen(&["hotfix", "--rule", id, "--evidence", EVIDENCE])
    }

    fn write(&self, rules: &str) {
        fs::write(self.repo.join(RULES), rules).unwrap();
    }

    fn published_branch(&self) -> String {
        fs::read_to_string(self.root.join("head"))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn assert_title(&self, title: &str) {
        let branch = self.published_branch();
        let args = fs::read_to_string(self.root.join("gh-args")).unwrap();
        assert!(args.contains(&format!(
            "pr\ncreate\n--base\ntrunk\n--head\n{branch}\n--title\n{title}\n--body-file\n-\n"
        )));
        assert_eq!(
            self.git(&self.remote, &["show", "-s", "--format=%B", &branch]),
            format!("{title}\n\nEvidence: {EVIDENCE}\n\n")
        );
    }

    fn assert_no_pr(&self) {
        assert!(!self.root.join("gh-args").exists());
        assert_eq!(
            self.git(&self.remote, &["branch", "--format=%(refname:short)"]),
            "trunk\n"
        );
    }

    fn advance_default(&self, from: &str, to: &str) -> String {
        self.git(&self.root, &["clone", "remote.git", "other"]);
        let other = self.root.join("other");
        let rules = fs::read_to_string(other.join(RULES)).unwrap();
        fs::write(other.join(RULES), rules.replace(from, to)).unwrap();
        self.git(&other, &["commit", "-am", "Advance default"]);
        self.git(&other, &["push", "origin", "trunk"]);
        self.git(&other, &["rev-parse", "HEAD"])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn opens_an_auto_rebase_pr_and_updates_default_after_merge() {
    let fixture = Fixture::new();
    fixture.git(&fixture.repo, &["switch", "-c", "topic"]);
    fixture.write(&INITIAL.replace("original helper", "shared helper"));

    let result = fixture.hotfix("CODE-001");
    assert_eq!(result.stderr, [] as [u8; 0]);
    let output = success(result);
    assert!(!output.contains("gh event listen"));
    assert!(output.contains("Set CODE-001 to trial"));
    let branch = fixture.published_branch();
    assert!(branch.starts_with("fix/hotfix-code-001-"));
    fixture.assert_title("fix(rules): update CODE-001");
    let args = fs::read_to_string(fixture.root.join("gh-args")).unwrap();
    assert!(args.contains("pr\nmerge\nhttps://example.invalid/pull/1\n--auto\n--rebase\n"));
    assert!(args.contains("--repo\n"));
    let body = fs::read_to_string(fixture.root.join("pr-body")).unwrap();
    for heading in [
        "Summary",
        "Verification",
        "Skipped checks and risk",
        "Breaking changes",
    ] {
        assert!(body.contains(&format!("## {heading}\n")));
    }
    assert!(body.contains(EVIDENCE));
    assert_eq!(
        fs::read_to_string(fixture.repo.join(RULES)).unwrap(),
        INITIAL
            .replace("CODE-001 | active", "CODE-001 | trial")
            .replace("original helper", "shared helper")
    );
    assert_eq!(
        fixture.git(&fixture.repo, &["branch", "--show-current"]),
        "trunk\n"
    );
    assert_ne!(
        fixture.git(&fixture.remote, &["rev-parse", &branch]),
        fixture.git(&fixture.remote, &["rev-parse", "trunk"])
    );
    assert_eq!(
        fixture.git(&fixture.repo, &["branch", "--list", &branch]),
        ""
    );
    assert_eq!(fixture.git(&fixture.repo, &["status", "--porcelain"]), "");
    assert_eq!(fixture.git(&fixture.remote, &["tag"]), "");
    assert!(
        fs::read_to_string(fixture.repo.join("retro/operations.tsv"))
            .unwrap()
            .contains("\tchange\tCODE-001\tCODE-001\topen\thotfix\t\t\n")
    );
}

#[test]
fn keeps_a_hotfix_branch_with_an_unmerged_patch() {
    let fixture = Fixture::new();
    fixture.write(&INITIAL.replace("original helper", "shared helper"));
    fs::write(fixture.root.join("missing-patch"), "").unwrap();

    let output = success(fixture.hotfix("CODE-001"));
    let branch = fixture.published_branch();
    assert!(output.contains(&format!(
        "Kept {branch}: some changes are missing from trunk."
    )));
    assert_eq!(
        fixture.git(&fixture.repo, &["rev-parse", &branch]),
        fixture.git(&fixture.remote, &["rev-parse", &branch])
    );
}

#[test]
fn keeps_a_merged_hotfix_branch_checked_out_in_another_worktree() {
    let fixture = Fixture::new();
    fixture.write(&INITIAL.replace("original helper", "shared helper"));
    fs::write(fixture.root.join("checkout-hotfix"), "").unwrap();

    let output = success(fixture.hotfix("CODE-001"));
    let branch = fixture.published_branch();
    assert!(output.contains(&format!("Kept {branch}: checked out in another worktree.")));
    assert_eq!(
        fixture.git(&fixture.root.join("hotfix"), &["branch", "--show-current"]),
        format!("{branch}\n")
    );
}

#[test]
fn rejects_core_in_hotfix_and_ci_without_mutation() {
    let fixture = Fixture::new();
    let edited = INITIAL.replace("Only the owner changes", "An agent changes");
    fixture.write(&edited);
    for output in [
        fixture.hotfix("CODE-001"),
        fixture.kaizen(&["check", "--core-unchanged", "HEAD"]),
    ] {
        assert!(failure(output).contains("only the owner may change Core"));
    }
    assert_eq!(
        fs::read_to_string(fixture.repo.join(RULES)).unwrap(),
        edited
    );
    fixture.assert_no_pr();
}

#[test]
fn rejects_missing_empty_or_multiline_evidence() {
    let fixture = Fixture::new();
    fixture.write(&INITIAL.replace("original helper", "shared helper"));
    for args in [
        &["hotfix", "--rule", "CODE-001"][..],
        &["hotfix", "--rule", "CODE-001", "--evidence", " "],
        &["hotfix", "--rule", "CODE-001", "--evidence", "one\ntwo"],
    ] {
        assert!(failure(fixture.kaizen(args)).contains("--evidence"));
    }
    fixture.assert_no_pr();
}

#[test]
fn fetches_a_fresh_base_and_keeps_an_adjacent_upstream_edit() {
    let fixture = Fixture::new();
    let fresh = fixture.advance_default("original test", "expanded test");
    fixture.write(&INITIAL.replace("original helper", "shared helper"));

    success(fixture.hotfix("CODE-001"));
    let branch = fixture.published_branch();
    assert_eq!(
        fixture.git(&fixture.remote, &["rev-parse", &format!("{branch}^")]),
        fresh
    );
    let rules = fs::read_to_string(fixture.repo.join(RULES)).unwrap();
    assert!(rules.contains("Keep the expanded test."));
    assert!(rules.contains("Use the shared helper."));
}

#[test]
fn updates_a_linked_worktree_without_moving_default_in_another_checkout() {
    let fixture = Fixture::new();
    fixture.git(&fixture.repo, &["switch", "-c", "topic"]);
    fixture.git(&fixture.repo, &["worktree", "add", "../default", "trunk"]);
    let default = fixture.root.join("default");
    let before = fixture.git(&default, &["rev-parse", "HEAD"]);
    fixture.write(&INITIAL.replace("original helper", "shared helper"));

    success(fixture.hotfix("CODE-001"));
    assert_eq!(
        fixture.git(&fixture.repo, &["branch", "--show-current"]),
        ""
    );
    assert_eq!(
        fixture.git(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.git(&fixture.remote, &["rev-parse", "trunk"])
    );
    assert_eq!(fixture.git(&default, &["rev-parse", "HEAD"]), before);
    assert_eq!(fixture.git(&default, &["status", "--porcelain"]), "");
    let branch = fixture.published_branch();
    assert_eq!(
        fixture.git(&fixture.repo, &["branch", "--list", &branch]),
        ""
    );
}

#[test]
fn inserts_a_new_rule_on_the_fresh_base_as_a_trial() {
    let fixture = Fixture::new();
    fixture.advance_default("original test", "expanded test");
    fixture.write(&format!(
        "{INITIAL}- CODE-003 | active | 2099-01-01 | Keep tests local.\n"
    ));

    success(fixture.hotfix("CODE-003"));
    fixture.assert_title("fix(rules): add CODE-003");
    let rules = fs::read_to_string(fixture.repo.join(RULES)).unwrap();
    assert!(rules.contains("Keep the expanded test."));
    assert!(rules.ends_with("- CODE-003 | trial | 2099-01-01 | Keep tests local.\n"));
}

#[test]
fn refuses_a_review_date_inside_the_retro_window() {
    let fixture = Fixture::new();
    let today = Command::new("date")
        .args(["-u", "+%Y-%m-%d"])
        .output()
        .unwrap();
    let today = String::from_utf8(today.stdout).unwrap();
    fixture.write(&format!(
        "{INITIAL}- CODE-003 | trial | {} | Keep tests local.\n",
        today.trim()
    ));

    let error = failure(fixture.hotfix("CODE-003"));
    assert!(
        error.contains("CODE-003 needs a review-by date on or after"),
        "{error}"
    );
    assert!(error.contains("beyond the 14-day retro window"), "{error}");
    assert!(!fixture.root.join("gh-args").exists());
}

#[test]
fn removes_a_rule_and_keeps_an_adjacent_upstream_edit() {
    let fixture = Fixture::new();
    fixture.advance_default("original test", "expanded test");
    let edited = INITIAL.replace(
        "- CODE-001 | active | 2099-01-01 | Use the original helper.\n",
        "",
    );
    fixture.write(&edited);

    success(fixture.hotfix("CODE-001"));
    fixture.assert_title("fix(rules): remove CODE-001");
    assert_eq!(
        fs::read_to_string(fixture.repo.join(RULES)).unwrap(),
        edited.replace("original test", "expanded test")
    );
}

#[test]
fn refuses_conflicting_upstream_edits_without_losing_the_local_edit() {
    let fixture = Fixture::new();
    fixture.advance_default("original helper", "upstream helper");
    let edited = INITIAL.replace("original helper", "shared helper");
    fixture.write(&edited);

    assert!(failure(fixture.hotfix("CODE-001")).contains("changed on the default branch"));
    assert_eq!(
        fs::read_to_string(fixture.repo.join(RULES)).unwrap(),
        edited
    );
    fixture.assert_no_pr();
}

#[test]
fn preserves_the_original_edit_and_published_topic_on_failed_ci() {
    let fixture = Fixture::new();
    let edited = INITIAL.replace("original helper", "shared helper");
    fixture.write(&edited);
    fs::write(fixture.root.join("failed-check"), "").unwrap();

    assert!(failure(fixture.hotfix("CODE-001")).contains("could not merge (FAILED)"));
    assert_eq!(
        fixture.git(&fixture.repo, &["branch", "--show-current"]),
        "trunk\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.repo.join(RULES)).unwrap(),
        edited
    );
    let branch = fixture.published_branch();
    let saved = fixture.git(&fixture.remote, &["show", &format!("{branch}:{RULES}")]);
    assert!(saved.contains("Use the shared helper."));
}

#[test]
fn hides_gh_hints_and_reports_errors_on_create_and_view() {
    for operation in ["create", "view"] {
        let fixture = Fixture::new();
        fixture.write(&INITIAL.replace("original helper", "shared helper"));
        fs::write(fixture.root.join(format!("fail-{operation}")), "").unwrap();

        let output = fixture.hotfix("CODE-001");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("gh event listen"));
        let error = failure(output);
        assert_eq!(
            error,
            format!(
                "gh pr {operation} failed (exit status: 1): gh: request failed\n    Server refused the operation.\n"
            )
        );
    }
}

#[test]
fn retries_a_poll_that_lost_the_network() {
    let fixture = Fixture::new();
    fixture.write(&INITIAL.replace("original helper", "shared helper"));
    fs::write(fixture.root.join("drop-view"), "").unwrap();

    let output = fixture.hotfix("CODE-001");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("TLS handshake timeout. Retrying in 5s.")
    );
    success(output);
    assert!(!fixture.root.join("drop-view").exists());
}

#[test]
fn rebases_a_behind_pull_request_and_waits_for_merge() {
    let fixture = Fixture::new();
    fixture.write(&INITIAL.replace("original helper", "shared helper"));
    fs::write(fixture.root.join("behind"), "").unwrap();
    success(fixture.hotfix("CODE-001"));
    assert!(fixture.root.join("rebased").is_file());
    assert!(
        fs::read_to_string(fixture.repo.join(RULES))
            .unwrap()
            .contains("Use the shared helper.")
    );
}
