use crate::{check, git, retro};
use check::{RULES, rule, rule_id, section};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

pub(crate) const PR_TEMPLATE: &str = include_str!("../.github/pull_request_template.md");
const USAGE: &str = "Usage: kaizen hotfix --rule <ID> --evidence \"<redacted one-line summary>\"";

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let (mut id, mut evidence) = (None, None);
    let mut args = args.peekable();
    if args.next_if(|arg| arg == "-h" || arg == "--help").is_some() {
        if args.peek().is_some() {
            return Err(USAGE.into());
        }
        println!("{USAGE}");
        return Ok(());
    }
    while let Some(flag) = args.next() {
        let slot = match flag.to_str() {
            Some("--rule") if id.is_none() => &mut id,
            Some("--evidence") if evidence.is_none() => &mut evidence,
            _ => return Err(USAGE.into()),
        };
        *slot = Some(
            args.next()
                .and_then(|arg| arg.into_string().ok())
                .ok_or(USAGE)?,
        );
    }
    let id = id
        .as_deref()
        .filter(|id| check::valid_id(id))
        .ok_or("--rule requires a valid rule ID (expected CATEGORY-000)")?;
    let evidence = evidence
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or("--evidence requires a redacted one-line summary")?;
    if evidence
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err("--evidence requires a redacted one-line summary".into());
    }
    submit(id, evidence.trim())
}

fn submit(id: &str, evidence: &str) -> Result<(), String> {
    if git::run(&["rev-parse", "--show-prefix"])? != "\n" {
        return Err("Run kaizen hotfix from the checkout root.".into());
    }
    let path = Path::new(RULES);
    let original = check::read(path)?;
    check::validate_file(path, &original)?;
    let head = git::run(&["rev-parse", "HEAD"])?;
    let previous = git::rules(head.trim())?;
    check::core_unchanged(&previous, &original)?;

    git::run(&["fetch", "origin"])?;
    let remote = git::run(&["ls-remote", "--symref", "origin", "HEAD"])?;
    let default = remote
        .lines()
        .find_map(|line| {
            line.strip_prefix("ref: refs/heads/")?
                .strip_suffix("\tHEAD")
        })
        .ok_or("origin does not advertise a default branch")?;
    let remote_ref = format!("refs/remotes/origin/{default}");
    let base = git::run(&["rev-parse", "--verify", &remote_ref])?;
    let base = base.trim();
    let fresh = git::rules(base)?;
    let updated = reconcile(id, &previous, &original, &fresh)?;
    require_review_beyond_window(id, &updated, crate::date::today()?)?;
    check::core_unchanged(&fresh, &updated)?;
    check::validate_file(path, &updated)?;
    if updated == fresh {
        return Err(format!("{id} is already up to date on {default}"));
    }

    ensure_edit_unchanged(&head, &original)?;
    let timestamp = crate::date::since_epoch()?.as_millis();
    let branch = format!("fix/hotfix-{}-{timestamp:x}", id.to_ascii_lowercase());
    let action = match (rule(&fresh, id), rule(&updated, id)) {
        (None, _) => "add",
        (_, None) => "remove",
        _ => "update",
    };
    let title = format!("fix(rules): {action} {id}");
    if title.len() > 72 {
        return Err(format!("{id} is too long for a hotfix commit title"));
    }
    let origin = git::run(&["remote", "get-url", "origin"])?;
    let commit = commit_hotfix(&branch, base, &updated, &title, evidence, id)?;
    ensure_edit_unchanged(&head, &original)?;
    println!("Saved {id} on {branch}.");

    let push_ref = format!("refs/heads/{branch}");
    // A timestamp collision must never replace a hotfix published by another checkout.
    git::run(&[
        "push",
        "--no-follow-tags",
        &format!("--force-with-lease={push_ref}:"),
        "origin",
        &format!("{push_ref}:{push_ref}"),
    ])?;
    let pr = create_pr(origin.trim_end(), default, &branch, &title, evidence)?;
    println!("Opened {pr}");
    enable_auto_merge(&pr, &commit)?;
    wait_for_merge(&pr)?;
    update_checkout(default, base, &head, &original)
        .map_err(|error| format!("Hotfix PR {pr} merged, but checkout update failed: {error}"))?;
    println!("Updated {default} after the hotfix merged.");
    if let Err(reason) = delete_merged_branch(default, &branch) {
        println!("Kept {branch}: {reason}");
    }
    Ok(())
}

fn delete_merged_branch(default: &str, branch: &str) -> Result<(), String> {
    if branch_in_use(branch)? {
        return Err("checked out in another worktree.".into());
    }
    // HEAD follows the updated default tip even when the local default is checked out elsewhere.
    let cherry = git::run(&["cherry", "HEAD", &format!("refs/heads/{branch}")])?;
    if cherry.lines().any(|line| !line.starts_with("- ")) {
        return Err(format!("some changes are missing from {default}."));
    }
    git::run(&["branch", "-D", "--", branch])?;
    Ok(())
}

fn update_checkout(default: &str, base: &str, head: &str, original: &str) -> Result<(), String> {
    ensure_edit_unchanged(head, original)?;
    let default_ref = format!("refs/heads/{default}");
    let current_ref = git::run(&["rev-parse", "--symbolic-full-name", "HEAD"])?;
    let default_in_use = current_ref.trim_end() != default_ref && branch_in_use(default)?;
    git::run(&["restore", "--worktree", "--", RULES])?;
    if default_in_use {
        // Advancing the shared branch would leave the other worktree's index behind.
        git::run(&["switch", "--no-overwrite-ignore", "--detach", base])?;
        println!("{default} is checked out elsewhere. This worktree will follow its tip detached.");
    } else {
        git::run(&["switch", "--no-overwrite-ignore", "--", default])?;
    }
    fast_forward(&mut Command::new("git"), default)
}

fn branch_in_use(branch: &str) -> Result<bool, String> {
    let worktree = git::run(&["branch", "--list", "--format=%(worktreepath)", "--", branch])?;
    Ok(!worktree.trim_end().is_empty())
}

fn ensure_edit_unchanged(head: &str, original: &str) -> Result<(), String> {
    if git::run(&["rev-parse", "HEAD"])? != head || check::read(Path::new(RULES))? != original {
        return Err(
            "HEAD or the rules file changed during hotfix. Review the edit before retrying.".into(),
        );
    }
    git::run(&["diff", "--cached", "--quiet", "--", RULES])
        .map_err(|error| format!("Keep the hotfix edit unstaged: {error}"))?;
    Ok(())
}

fn commit_hotfix(
    branch: &str,
    base: &str,
    contents: &str,
    title: &str,
    evidence: &str,
    id: &str,
) -> Result<String, String> {
    // Commit in a separate worktree so Git and hook failures leave the original edit intact.
    let worktree = std::env::temp_dir().join(format!(
        "kaizen-{}-{}",
        std::process::id(),
        branch.rsplit('/').next().ok_or("invalid hotfix branch")?
    ));
    git::output(
        Command::new("git")
            .args(["worktree", "add", "-b", branch])
            .arg(&worktree)
            .arg(base),
        "git worktree add",
    )?;
    let result = (|| {
        fs::write(worktree.join(RULES), contents)
            .map_err(|error| format!("cannot write {RULES}: {error}"))?;
        let operations = retro::record_hotfix(&worktree, id, branch)?;
        git::output(
            Command::new("git")
                .current_dir(&worktree)
                .args(["add", "--", retro::OPERATIONS]),
            "stage hotfix ledger",
        )?;
        git::output(
            Command::new("git").current_dir(&worktree).args([
                "commit",
                "--only",
                "-m",
                title,
                "-m",
                &format!("Evidence: {evidence}"),
                "--",
                RULES,
                retro::OPERATIONS,
            ]),
            "git commit",
        )?;
        let commit = git::output(
            Command::new("git")
                .current_dir(&worktree)
                .args(["rev-parse", "HEAD"]),
            "git rev-parse",
        )?;
        let files = git::run(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            commit.trim(),
        ])?;
        let saved = git::run(&["show", &format!("{}:{}", commit.trim(), retro::OPERATIONS)])?;
        if files != format!("{}\n{RULES}\n", retro::OPERATIONS)
            || git::rules(commit.trim())? != contents
            || saved != operations
        {
            return Err("the hotfix commit differs from the validated edit".into());
        }
        git::output(
            Command::new("git")
                .args(["worktree", "remove"])
                .arg(&worktree),
            "git worktree remove",
        )?;
        Ok::<_, String>(commit.trim().to_owned())
    })();
    result.map_err(|error| format!("{error}. Hotfix worktree: {}", worktree.display()))
}

/// A hotfix trial needs a review-by date past the retro's renewal window, or `check` rejects the
/// whole rules file once that date passes and every later hotfix stops.
fn require_review_beyond_window(id: &str, rules: &str, today: u64) -> Result<(), String> {
    let Some(edit) = rule(rules, id) else {
        return Ok(());
    };
    let (_, review) = check::check_rule(edit.line.trim_end(), false)?;
    let earliest = today + retro::REVIEW_WINDOW + 1;
    if review < earliest {
        return Err(format!(
            "{id} needs a review-by date on or after {}, beyond the {}-day retro window",
            crate::date::iso_date(earliest),
            retro::REVIEW_WINDOW
        ));
    }
    Ok(())
}

fn reconcile(id: &str, previous: &str, original: &str, fresh: &str) -> Result<String, String> {
    let old = rule(previous, id);
    let current = rule(fresh, id);
    let conflict =
        || format!("{id} changed on the default branch. Reapply the edit to the latest rules.");
    let only_rule = || format!("edit only the rule {id} before running hotfix");
    let Some(edit) = rule(original, id) else {
        let old = old.ok_or_else(|| format!("no added, changed or removed rule {id}"))?;
        if original != format!("{}{}", old.before, old.after) {
            return Err(only_rule());
        }
        return match current {
            None => Ok(fresh.to_owned()),
            Some(current)
                if old.line == current.line && section(old.before) == section(current.before) =>
            {
                Ok(format!("{}{}", current.before, current.after))
            }
            _ => Err(conflict()),
        };
    };
    let only_rule_changed = match &old {
        Some(old) => old.before == edit.before && old.after == edit.after && old.line != edit.line,
        None if edit.after.is_empty() => {
            previous == edit.before
                || (!previous.ends_with('\n')
                    && previous == edit.before.trim_end_matches(['\r', '\n']))
        }
        None => previous == format!("{}{}", edit.before, edit.after),
    };
    if !only_rule_changed {
        return Err(only_rule());
    }

    let (prefix, rest) = edit.line.split_once(" | ").ok_or("missing rule status")?;
    let (status, suffix) = rest.split_once(" | ").ok_or("missing rule date")?;
    let trial;
    let line = if status.trim() == "trial" {
        edit.line
    } else {
        println!("Set {id} to trial for the hotfix.");
        trial = format!("{prefix} | trial | {suffix}");
        &trial
    };
    if previous == fresh {
        return Ok(format!("{}{line}{}", edit.before, edit.after));
    }
    match (old, current) {
        (_, Some(current)) if current.line == line => Ok(fresh.to_owned()),
        (Some(old), Some(current))
            if old.line == current.line && section(old.before) == section(current.before) =>
        {
            Ok(format!("{}{line}{}", current.before, current.after))
        }
        (None, None) => insert_rule(fresh, edit.before, line),
        _ => Err(conflict()),
    }
}

fn insert_rule(fresh: &str, before: &str, line: &str) -> Result<String, String> {
    let changed =
        "the insertion point changed on the default branch. Reapply the edit to the latest rules.";
    let anchor = before
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .ok_or("missing section before new rule")?;
    let heading = section(before).ok_or(changed)?;
    // Match rule anchors by ID so upstream changes to their text do not block insertion.
    let anchor_id = rule_id(anchor);
    let mut offset = 0;
    let mut in_section = false;
    let mut matches = fresh.split_inclusive('\n').filter_map(|candidate| {
        offset += candidate.len();
        let candidate = candidate.trim_end();
        if candidate.starts_with("## ") {
            in_section = candidate == heading;
        }
        let same_anchor = anchor_id.map_or(candidate == anchor.trim_end(), |id| {
            rule_id(candidate) == Some(id)
        });
        (in_section && same_anchor).then_some(offset)
    });
    let offset = matches.next().ok_or(changed)?;
    if matches.next().is_some() {
        return Err(changed.into());
    }
    let (before, after) = fresh.split_at(offset);
    let ending = if before.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let separator = if before.ends_with('\n') { "" } else { ending };
    let line = line.trim_end_matches(['\r', '\n']);
    Ok(format!("{before}{separator}{line}{ending}{after}"))
}

fn create_pr(
    origin: &str,
    default: &str,
    branch: &str,
    title: &str,
    evidence: &str,
) -> Result<String, String> {
    let body = PR_TEMPLATE
        .replace(
            "List the exact commands you ran and their results.",
            "Rules validation, line cap and Core comparison passed locally.",
        )
        .replace(
            "List skipped checks, why you skipped them and what risk remains.",
            "GitHub CI and secret scanning run on this pull request.",
        )
        .replace("Describe any breaking changes or write `None`.", "None.")
        .replacen(
            "Closes #",
            &format!("Apply a rule hotfix.\n\nEvidence\n\n    {evidence}"),
            1,
        );
    open_pr(origin, default, branch, title, &body)
}

pub(crate) fn open_pr(
    origin: &str,
    default: &str,
    branch: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    let mut command = git::gh();
    command.args([
        "pr",
        "create",
        "--base",
        default,
        "--head",
        branch,
        "--title",
        title,
        "--body-file",
        "-",
        "--repo",
        origin,
    ]);
    let output = git::input(&mut command, "gh pr create", body.as_bytes())?;
    git::ensure_success(&command, "gh pr create", &output)?;
    let url =
        String::from_utf8(output.stdout).map_err(|error| format!("invalid PR URL: {error}"))?;
    let url = url.trim();
    if url.is_empty() {
        return Err("gh pr create did not return a PR URL".into());
    }
    Ok(url.to_owned())
}

pub(crate) fn enable_auto_merge(pr: &str, commit: &str) -> Result<(), String> {
    git::output(
        git::gh().args([
            "pr",
            "merge",
            pr,
            "--auto",
            "--rebase",
            "--match-head-commit",
            commit,
        ]),
        "gh pr merge",
    )?;
    Ok(())
}

pub(crate) fn fast_forward(command: &mut Command, default: &str) -> Result<(), String> {
    git::output(
        command.args(["pull", "--ff-only", "origin", default]),
        "git pull",
    )?;
    Ok(())
}

pub(crate) fn wait_for_merge(pr: &str) -> Result<(), String> {
    wait_for_merge_with(pr, || Ok(()))
}

pub(crate) fn wait_for_merge_with(
    pr: &str,
    before_update: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    wait_for(
        pr,
        "state,mergeStateStatus,statusCheckRollup",
        "if .state != \"OPEN\" then .state elif .mergeStateStatus == \"DIRTY\" then \"CONFLICT\" elif .mergeStateStatus == \"BEHIND\" then \"BEHIND\" elif any(.statusCheckRollup[]?; .conclusion == \"FAILURE\" or .state == \"FAILURE\") then \"FAILED\" else \"OPEN\" end",
        "MERGED",
        before_update,
    ).map(|_| ())
}

pub(crate) fn wait_for_retro_checks(
    pr: &str,
    before_update: impl FnMut() -> Result<(), String>,
) -> Result<String, String> {
    let filter = r#"
        if .state == "CLOSED" then .state
        elif .state == "OPEN" and .mergeStateStatus == "DIRTY" then "CONFLICT"
        elif .state == "OPEN" and .mergeStateStatus == "BEHIND" then "BEHIND"
        elif any(.statusCheckRollup[]?; .conclusion == "FAILURE" or .state == "FAILURE") then "FAILED"
        elif any(.statusCheckRollup[]?; (.name == "rust" or .name == "secrets") and .status == "COMPLETED" and .conclusion != "SUCCESS") then "CHECK_FAILED"
        elif any(.statusCheckRollup[]?; .name == "secrets" and .conclusion == "SUCCESS")
            and any(.statusCheckRollup[]?; .name == "rust" and .conclusion == "SUCCESS") then "SCANNED:" + .headRefOid
        elif .state == "MERGED" then "UNVERIFIED_MERGE"
        else "OPEN" end
    "#;
    let result = wait_for(
        pr,
        "state,headRefOid,mergeStateStatus,statusCheckRollup",
        filter,
        "SCANNED",
        before_update,
    )?;
    result
        .strip_prefix("SCANNED:")
        .map(str::to_owned)
        .ok_or_else(|| "missing tested PR head".into())
}

fn wait_for(
    pr: &str,
    fields: &str,
    filter: &str,
    desired: &str,
    mut before_update: impl FnMut() -> Result<(), String>,
) -> Result<String, String> {
    let mut updating = false;
    for _ in 0..360 {
        let result = match git::output(
            git::gh().args(["pr", "view", pr, "--json", fields, "--jq", filter]),
            "gh pr view",
        ) {
            // One dropped poll must not abandon a PR whose CI is still running.
            Err(error) if git::network_lost(&error) => {
                eprintln!("{error}. Retrying in 5s.");
                thread::sleep(Duration::from_secs(5));
                continue;
            }
            result => result?,
        };
        match result.trim() {
            state if state.split(':').next() == Some(desired) => return Ok(state.into()),
            "BEHIND" if !updating => {
                before_update()?;
                git::output(
                    git::gh().args(["pr", "update-branch", pr, "--rebase"]),
                    "gh pr update-branch",
                )?;
                updating = true;
            }
            "BEHIND" => thread::sleep(Duration::from_secs(5)),
            "OPEN" => {
                updating = false;
                thread::sleep(Duration::from_secs(5));
            }
            state => return Err(format!("PR {pr} could not merge ({state}).")),
        }
    }
    Err(format!(
        "PR {pr} did not reach {desired} within 30 minutes."
    ))
}
