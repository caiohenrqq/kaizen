mod baseline;
mod eval_gate;
mod evidence;
mod mining;
mod model;
mod operations;
mod publish;
mod rules;
mod trial;
mod upstream;

use crate::stats::SignalQuality;
use crate::{check, check::RULES, date, git, install, ledger, local, release_binary};
use evidence::Evidence;
pub(crate) use evidence::hash;
pub(crate) use model::{
    enclosed_json, list_schema, one_line, structured_claude, structured_claude_budgeted,
};
use operations::{Operations, Status};
pub(crate) use operations::{PATH as OPERATIONS, hotfix as record_hotfix, record};
use publish::{Checkout, Issue, git_at};
use rules::{Edit, PROBATION, Rules};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

pub(crate) const REVIEW_WINDOW: u64 = 14;
const PRIVATE_LEDGER: &str = "retro-local.tsv";
const PROGRAM: &str = "retro/program.md";
const DAILY_PREFIX: &str = "retro-daily-";
const DAILY_KEEP: usize = 7;
const MAX_EDITOR_CHANGES: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Publish,
    DryRun,
    Daily,
}

pub(crate) fn run(mode: Mode) -> Result<(), String> {
    let result = run_with_summary(mode);
    if mode == Mode::Daily
        && let Err(error) = &result
    {
        notify(Path::new("."), &format!("Failed: {error}"), &[], true);
    }
    result
}

fn run_with_summary(mode: Mode) -> Result<(), String> {
    let daily_day = if mode == Mode::Daily {
        // The systemd calendar uses local time. Keep evidence on its existing UTC calendar.
        let day = git::output(Command::new("date").arg("+%F"), "read local retro date")?;
        let day = date::parse_day(day.trim()).ok_or("invalid local retro date")?;
        if day == date::monday(day) + 4 {
            return Ok(());
        }
        Some(date::iso_date(day))
    } else {
        None
    };
    let today = date::today()?;
    let mut week = date::iso_week(today);
    let root = std::env::current_dir().map_err(|error| format!("cannot find checkout: {error}"))?;
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate retro state")?;
    let mut summary = Summary::default();
    if daily_day.is_some() {
        summary
            .local
            .push("Daily preview skipped eval scenarios.".into());
    }
    let lock = match lock(&state) {
        Ok(lock) => lock,
        Err(error) => {
            if mode != Mode::Daily {
                notify(&root, &error, &[], true);
            }
            return Err(error);
        }
    };
    let result = (|| {
        mining::prune(&state)?;
        if mode != Mode::Daily {
            week = publish::pending_week(&state, &week)?;
        }
        let mut checkout = Checkout::prepare(
            &root,
            &state,
            (mode != Mode::Daily).then_some(week.as_str()),
        )?;
        let result = execute(&mut checkout, &state, today, &week, mode, &mut summary);
        let clean = checkout.clean();
        match (result, clean) {
            (Err(error), Err(cleanup)) => Err(format!("{error}. Cleanup failed: {cleanup}")),
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(status), Ok(())) => Ok(status),
        }
    })();
    let short = result
        .as_deref()
        .map_or_else(|error| format!("Failed: {error}"), str::to_owned);
    let label = daily_day.as_deref().unwrap_or(&week);
    let full = summary.render(label, &short, true, mode == Mode::Publish);
    let saved = if let Some(day) = &daily_day {
        let path = state.join(format!("{DAILY_PREFIX}{day}.md"));
        private_write(&path, &full).and_then(|()| prune_daily(&state))
    } else {
        save_summary(&state.join(format!("retro-{week}.md")), &full)
    };
    if mode != Mode::Publish {
        print!("{}", summary.render(label, &short, false, true));
    }
    if mode != Mode::Daily {
        notify(
            &root,
            &saved
                .as_ref()
                .err()
                .map_or(short, |error| format!("Summary write failed: {error}")),
            &summary.core_due,
            result.is_err() || saved.is_err(),
        );
    }
    drop(lock);
    match (result, saved) {
        (Err(error), Err(save)) => Err(format!("{error}. Summary write failed: {save}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
}

fn prune_daily(state: &Path) -> Result<(), String> {
    let error = |error| {
        format!(
            "cannot prune daily retro summaries in {}: {error}",
            state.display()
        )
    };
    let mut files = Vec::new();
    for entry in fs::read_dir(state).map_err(error)? {
        let entry = entry.map_err(error)?;
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.strip_prefix(DAILY_PREFIX))
            .and_then(|name| name.strip_suffix(".md"))
            .and_then(date::parse_day)
            .is_some()
            && entry.file_type().map_err(error)?.is_file()
        {
            files.push(entry.path());
        }
    }
    files.sort_unstable();
    for path in files.iter().rev().skip(DAILY_KEEP) {
        fs::remove_file(path).map_err(error)?;
    }
    Ok(())
}

fn lock(state: &Path) -> Result<fs::File, String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)
        .map_err(|error| format!("cannot create retro state: {error}"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(state.join("retro.lock"))
        .map_err(|error| format!("cannot open retro lock: {error}"))?;
    let failed = |error: &std::io::Error| format!("cannot lock retro state: {error}");
    // Keep the lock file in place so every process locks the same inode.
    match file.try_lock() {
        Ok(()) => return Ok(file),
        Err(TryLockError::WouldBlock) => eprintln!("Waiting for another retro to finish."),
        Err(TryLockError::Error(error)) => return Err(failed(&error)),
    }
    file.lock().map_err(|error| failed(&error))?;
    Ok(file)
}

fn notify(root: &Path, text: &str, core_due: &[String], failed: bool) {
    let mut short: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    if !core_due.is_empty() {
        short.push_str("\nCore rules due for review: ");
        short.push_str(&core_due.join(", "));
    }
    let mut notification = command("notify-send", root);
    if failed {
        notification.args(["-u", "critical"]);
    }
    notification.args(["--", "kaizen retro", &short]);
    // At boot the notification service can start after the retro fails.
    let delays: &[u64] = if failed { &[1, 2, 4, 8, 15, 30] } else { &[] };
    let mut delays = delays.iter();
    loop {
        match notification.output() {
            Ok(output) if output.status.success() => return,
            Ok(output) => eprintln!("notify-send failed ({})", output.status),
            Err(error) => return eprintln!("notify-send: {error}"),
        }
        let Some(&seconds) = delays.next() else {
            return;
        };
        thread::sleep(Duration::from_secs(seconds));
    }
}

fn save_summary(path: &Path, latest: &str) -> Result<(), String> {
    let previous = optional(path)?;
    let contents = if previous.is_empty() {
        latest.to_owned()
    } else {
        format!("{latest}\n---\n\n{previous}")
    };
    private_write(path, &contents)
}

pub(crate) fn private_write(path: &Path, text: &str) -> Result<(), String> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|error| format!("cannot create private retro file: {error}"))?;
    if let Err(error) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temp, path))
    {
        let cleanup = fs::remove_file(&temp);
        return Err(format!(
            "cannot save private retro file: {error}. Cleanup: {cleanup:?}"
        ));
    }
    fs::File::open(path.parent().ok_or("private retro file has no parent")?)
        .and_then(|parent| parent.sync_all())
        .map_err(|error| format!("cannot sync private retro directory: {error}"))
}

pub(super) fn command(program: &str, cwd: &Path) -> Command {
    let mut command = if program == "gh" {
        git::gh()
    } else {
        Command::new(program)
    };
    command
        .current_dir(cwd)
        .env("KAIZEN_RETRO", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

pub(super) fn optional(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

struct Plan {
    before: Rules,
    rules: Rules,
    public_before: String,
    public_ledger: String,
    private_before: String,
    private_ledger: String,
    read_markers: mining::ReadMarkers,
    operations_before: String,
    operations_after: String,
    issues: Vec<Issue>,
    eval_budget: f64,
}

struct PrivateUpdates {
    ledger: Option<String>,
    read_markers: mining::ReadMarkers,
}

fn save_private_evidence(
    state: &Path,
    ledger: Option<&str>,
    read_markers: &mining::ReadMarkers,
) -> Result<(), String> {
    if let Some(contents) = ledger {
        private_write(&state.join(PRIVATE_LEDGER), contents)?;
    }
    mining::save_markers(state, read_markers)
}

#[derive(Default)]
struct CheckedBatch<'a> {
    previews: Vec<(&'a model::Proposal, String)>,
    destinations: Vec<(&'a model::Proposal, Option<String>)>,
    dropped: BTreeMap<usize, String>,
}

impl CheckedBatch<'_> {
    fn changes(&self) -> usize {
        change_count(
            self.previews
                .iter()
                .map(|(proposal, _)| *proposal)
                .chain(self.destinations.iter().map(|(proposal, _)| *proposal)),
        )
    }

    fn accept_corrections(
        &mut self,
        proposals: &[model::Proposal],
        corrections: &Corrections,
        retry: Self,
        summary: &mut Summary,
    ) {
        if self.changes() + retry.changes() > MAX_EDITOR_CHANGES {
            summary.local.push(format!(
                "- Editor: correction reply would exceed {MAX_EDITOR_CHANGES} changes."
            ));
            summary.corrections(
                proposals,
                &self.dropped,
                &Corrections::default(),
                &BTreeMap::new(),
            );
            return;
        }
        summary.corrections(proposals, &self.dropped, corrections, &retry.dropped);
        self.previews.extend(retry.previews);
        self.destinations.extend(retry.destinations);
    }
}

impl Plan {
    fn apply(
        &mut self,
        checkout: &Checkout<'_>,
        input: &EditorInput<'_>,
        editor: Option<&model::Editor<'_>>,
        operations: &mut Operations,
        summary: &mut Summary,
        mode: Mode,
    ) -> Result<(), String> {
        let cwd = &checkout.path;
        let today = input.today;
        let (project_lessons, dates) = lesson_sources(input);
        let edit = Edit::new(&self.rules, input.due, today);
        let proposals = editor.map_or_else(|| Ok(Vec::new()), |editor| editor.propose(cwd))?;
        reject_core(proposals.iter(), &self.rules, input.evidence)?;
        if change_count(proposals.iter()) > MAX_EDITOR_CHANGES {
            return Err(format!(
                "editor proposed more than {MAX_EDITOR_CHANGES} changes"
            ));
        }
        let corrections;
        let mut used = BTreeSet::new();
        let mut validate = |batch| {
            let proposals: &[model::Proposal] = batch;
            let past_ids = rules::past_ids(cwd, &checkout.base, proposals)?;
            let mut checked_batch = CheckedBatch::default();
            for (index, proposal) in proposals.iter().enumerate() {
                let id = &proposal.id;
                let checked =
                    validate_operation(proposal, operations, &dates, &project_lessons, input)
                        .and_then(|repo| {
                            if used.contains(id) {
                                return Err(format!("{id} is repeated"));
                            }
                            if proposal.op.issue() {
                                checked_batch.destinations.push((proposal, repo));
                                return Ok(());
                            }
                            if proposal.op == model::Kind::Add && past_ids.contains(id) {
                                return Err(format!(
                                    "{id} already appears in rule history. Use an unused ID"
                                ));
                            }
                            checked_batch.previews.push((
                                proposal,
                                self.rules.preview(proposal, input.judges, &edit)?,
                            ));
                            Ok(())
                        });
                if let Err(error) = checked {
                    checked_batch.dropped.insert(index, error);
                    continue;
                }
                used.insert(id);
            }
            Ok::<_, String>(checked_batch)
        };
        let mut checked = validate(&proposals[..])?;
        if let Some(editor) = editor
            && !checked.dropped.is_empty()
        {
            let requested = correction_request(&proposals, &checked.dropped);
            corrections =
                correction_reply(editor, cwd, requested, &self.rules, input.evidence, summary)?;
            let retry = validate(&corrections.operations[..])?;
            checked.accept_corrections(&proposals, &corrections, retry, summary);
        }
        let CheckedBatch {
            previews,
            destinations,
            ..
        } = checked;
        line_cap(&self.before, previews.iter().map(|(proposal, _)| *proposal))?;
        let mut accepted = if mode == Mode::Daily {
            previews.into_iter().map(|(proposal, _)| proposal).collect()
        } else {
            let (accepted, budget) = eval_gate::filter(
                cwd,
                &self.rules.shared,
                previews,
                today,
                &mut self.public_ledger,
                summary,
                operations,
            )?;
            self.eval_budget = budget.remaining();
            accepted
        };
        line_cap(&self.before, accepted.iter().copied())?;
        let renewed = self.rules.edit(&accepted, &edit)?;
        for proposal in accepted
            .iter()
            .filter(|proposal| proposal.op != model::Kind::Renew)
        {
            operations.add(cwd, today, proposal, Status::Open)?;
        }
        accepted.extend(self.stage_issues(
            cwd,
            today,
            destinations,
            &project_lessons,
            summary,
            operations,
        )?);
        summary.rules(accepted.len(), &renewed, input.judges);
        summary.proposals(&accepted);
        self.operations_after = operations.render(!self.operations_before.is_empty());
        Ok(())
    }

    fn stage_issues<'a>(
        &mut self,
        cwd: &Path,
        today: u64,
        destinations: Vec<(&'a model::Proposal, Option<String>)>,
        project_lessons: &ProjectLessons<'_>,
        summary: &mut Summary,
        operations: &mut Operations,
    ) -> Result<Vec<&'a model::Proposal>, String> {
        let mut accepted = Vec::new();
        for (proposal, repo) in destinations {
            let Some(repo) = repo else {
                let project = project_lessons[proposal.evidence[0].as_str()];
                summary
                    .projects
                    .entry(project.into())
                    .or_default()
                    .push(proposal.reason.clone());
                continue;
            };
            let hash = operations.add(cwd, today, proposal, Status::Open)?;
            let title = format!("{}: {} ({})", proposal.op.label(), proposal.id, &hash[..12]);
            if proposal.op == model::Kind::Project {
                summary
                    .model_notes
                    .push(format!("- Project issue {title} in {repo}."));
            }
            self.issues.push(Issue {
                hash,
                repo,
                title,
                body: format!(
                    "{}\n\nSignal: {}\n",
                    proposal.reason,
                    proposal.signal.as_deref().ok_or("missing issue signal")?
                ),
                kaizen: proposal.op != model::Kind::Project,
                url: None,
            });
            accepted.push(proposal);
        }
        Ok(accepted)
    }

    fn changes(&self) -> Vec<(&str, &str)> {
        [
            (RULES, &self.before.shared, &self.rules.shared),
            (PROBATION, &self.before.probation, &self.rules.probation),
            (ledger::PATH, &self.public_before, &self.public_ledger),
            (
                operations::PATH,
                &self.operations_before,
                &self.operations_after,
            ),
        ]
        .into_iter()
        .filter_map(|(name, before, after)| (before != after).then_some((name, after.as_str())))
        .collect()
    }
}

fn execute(
    checkout: &mut Checkout<'_>,
    state: &Path,
    today: u64,
    week: &str,
    mode: Mode,
    summary: &mut Summary,
) -> Result<String, String> {
    let cwd = &checkout.path;
    if !git_at(cwd, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err("the retro worktree has unexpected local changes".into());
    }
    let before = Rules {
        shared: crate::check::read(&cwd.join(RULES))?,
        probation: optional(&cwd.join(PROBATION))?,
    };
    summary.core_due = before.due(today)?.1;
    if mode != Mode::Daily
        && let Some(status) = checkout.resume(week, mode == Mode::DryRun)?
    {
        if mode == Mode::DryRun {
            if let Some(budget) = checkout.baseline_budget() {
                baseline::preview(&checkout.path, state, today, budget, summary)?;
            }
        } else {
            after_publish(checkout, state, summary);
        }
        return Ok(status);
    }
    let cwd = &checkout.path;
    let mut plan = plan(checkout, state, today, before, summary, mode)?;
    // Upstream changes only inform the report, so a failed lookup must not stop the retro.
    summary.upstream = upstream::changes(cwd)
        .unwrap_or_else(|error| vec![format!("Upstream check failed: {error}")]);
    if mode == Mode::Publish
        && let Some(quality) = summary.signal_quality
    {
        quality.record(state, week)?;
    }
    let issues = std::mem::take(&mut plan.issues);
    let private = PrivateUpdates {
        ledger: (plan.private_before != plan.private_ledger)
            .then(|| std::mem::take(&mut plan.private_ledger)),
        read_markers: std::mem::take(&mut plan.read_markers),
    };
    let changes = plan.changes();
    for &(path, contents) in &changes {
        if mode != Mode::Daily || matches!(path, RULES | PROBATION) {
            publish::stage(cwd, path, contents)?;
        }
    }
    if changes.is_empty() {
        if mode == Mode::Publish {
            save_private_evidence(state, private.ledger.as_deref(), &private.read_markers)?;
        }
        return Ok("nothing to change".into());
    }
    if mode != Mode::Publish {
        if mode == Mode::DryRun {
            baseline::preview(cwd, state, today, plan.eval_budget, summary)?;
        }
        for issue in issues {
            println!(
                "Would open {} in {}.",
                issue.title,
                if issue.kaizen {
                    "kaizen"
                } else {
                    "the configured project repository"
                }
            );
        }
        print!("{}", checkout.diff()?);
        return Ok(format!("Dry run. {}", summary.short()));
    }
    let tag = checkout.publish(week, summary, &changes, issues, private, plan.eval_budget)?;
    after_publish(checkout, state, summary);
    Ok(format!("Published {tag}. {}", summary.short()))
}

fn after_publish(checkout: &mut Checkout<'_>, state: &Path, summary: &mut Summary) {
    let update = checkout
        .release_tag()
        .and_then(|tag| release_binary::published(&tag));
    summary.local.push(release_binary::summary(update));
    baseline::after_publish(checkout, state, summary);
}

fn trial_history(
    state: &Path,
    cwd: &Path,
    production: &trial::Production,
) -> Result<crate::eval::TrialHistory, String> {
    let mut evals = crate::eval::TrialHistory::read(state, cwd)?;
    for (harness, (timestamp, models)) in &production.models {
        let current = evals.models.entry(harness.clone()).or_default();
        if *timestamp > current.0 {
            *current = (*timestamp, models.clone());
        }
    }
    Ok(evals)
}

#[expect(
    clippy::too_many_lines,
    reason = "plans one transactional retro with a fixed sequence of evidence and edits"
)]
fn plan(
    checkout: &Checkout<'_>,
    state: &Path,
    today: u64,
    before: Rules,
    summary: &mut Summary,
    mode: Mode,
) -> Result<Plan, String> {
    let cwd = &checkout.path;
    let base = &checkout.base;
    let mut rules = before.clone();
    let operations_before = optional(&cwd.join(operations::PATH))?;
    let mut operations = Operations::parse(&operations_before, today)?;
    operations.prune(today);
    let public_before = optional(&cwd.join(ledger::PATH))?;
    let private_before = optional(&state.join(PRIVATE_LEDGER))?;
    let mut rows = evidence::rows(&public_before)?;
    rows.extend(evidence::rows(&private_before)?);
    let seen = seen_hashes(&rows)?;
    let now =
        u64::try_from(date::since_epoch()?.as_millis()).map_err(|_| "retro timestamp overflow")?;
    let trials = rules::trials(cwd, base, &before.shared)?;
    let mut evidence = Evidence::collect(
        cwd,
        state,
        today,
        since(cwd, base, today)?,
        rules::earliest(&trials, now),
        &seen,
        mode,
    )?;
    summary.trend(&evidence.trend);
    if mode == Mode::Daily {
        summary.local.push(format!(
            "- Self-mistakes on {} UTC: {}.",
            date::iso_date(today),
            evidence.self_mistakes_today
        ));
    }
    if evidence.deferred_turns.budget > 0 {
        summary.local.push(format!(
            "- Self-mistake classifier deferred {} turns after reaching its budget.",
            evidence.deferred_turns.budget
        ));
    }
    let invalid_replies = evidence.deferred_turns.response;
    if invalid_replies > 0 {
        let turns = if invalid_replies == 1 {
            "turn"
        } else {
            "turns"
        };
        summary.local.push(format!(
            "- Self-mistake classifier deferred {invalid_replies} {turns} due to invalid model replies."
        ));
    }
    let program = fs::read_to_string(cwd.join(PROGRAM))
        .map_err(|error| format!("cannot read retro program: {error}"))?;
    let (librarian, mining_program, editor) = program_sections(&program)?;
    let mut public_ledger = public_before.clone();
    let mut private_ledger = private_before.clone();
    let classified = classify(cwd, librarian, &rules, &evidence, summary)?;
    let mining::Mined {
        findings: mined,
        quality,
        read_markers,
    } = mining::mine(cwd, state, mining_program, &rules, &mut evidence, &seen)?;
    summary.signal_quality = Some(evidence.add_signal_quality(quality)?);
    summary.mined(&mined, today, &mut public_ledger)?;
    record_classifications(
        &classified,
        &evidence,
        &mut rows,
        &mut public_ledger,
        &mut private_ledger,
        summary,
    )?;
    let evals = trial_history(state, cwd, &evidence.production)?;
    let (judges, progress) = rules::judge(
        cwd,
        trials,
        &mut rules,
        now,
        &evidence.production,
        &evals,
        &rows,
    )?;
    summary.local.extend(progress);
    let stale_rules = rules::stale(&rules, &evals, &rows);
    summary.local.extend(
        stale_rules
            .iter()
            .map(|id| format!("- {id} has stale eval evidence.")),
    );
    for judge in judges
        .iter()
        .filter(|judge| judge.verdict == rules::Verdict::Reverted)
    {
        operations.revert(cwd, today, judge)?;
    }
    let findings = operations::observations(&evidence, &classified, &rows, &mined);
    operations.grade(cwd, state, base, now, &findings, &evidence.trend)?;
    summary.grade_operations(&operations.grades);
    let (due, _) = rules.due(today)?;
    let lessons: Vec<_> = classified
        .iter()
        .filter(|entry| entry.verdict == model::Verdict::NewLesson)
        .collect();
    let input = EditorInput {
        due: &due,
        judges: &judges,
        stale: &stale_rules,
        lessons: &lessons,
        mined: &mined,
        today,
        evidence: &evidence,
        classified: &classified,
        findings: &findings,
    };
    let editor = if classified.is_empty()
        && mined.is_empty()
        && due.is_empty()
        && stale_rules.is_empty()
        && operations.grades.is_empty()
        && judges.iter().all(rules::Judgment::pending)
    {
        None
    } else {
        Some(model::Editor {
            program: editor,
            rules: format!("{}\n## Probation\n{}", rules.shared, rules.probation),
            input: editor_input(cwd, &input, &operations)?,
        })
    };
    let mut plan = Plan {
        before,
        rules,
        public_before,
        public_ledger,
        private_before,
        private_ledger,
        read_markers,
        operations_before,
        operations_after: String::new(),
        issues: Vec::new(),
        eval_budget: 0.0,
    };
    plan.apply(
        checkout,
        &input,
        editor.as_ref(),
        &mut operations,
        summary,
        mode,
    )?;
    let has_other_work = plan.public_ledger != plan.public_before
        || plan.rules.shared != plan.before.shared
        || plan.rules.probation != plan.before.probation
        || plan.operations_before != plan.operations_after;
    let judge_ledger = if has_other_work {
        &mut plan.public_ledger
    } else {
        &mut plan.private_ledger
    };
    append_judgments(judge_ledger, &judges, today)?;
    let base_rules = git_at(cwd, &["show", &format!("{base}:{RULES}")])?;
    plan.rules.validate(cwd, &base_rules)?;
    Ok(plan)
}

fn line_cap<'a>(
    before: &Rules,
    proposals: impl Iterator<Item = &'a model::Proposal>,
) -> Result<(), String> {
    use model::Kind;
    if before.shared.lines().count() >= check::MAX_LINES {
        let (mut adds, mut moves) = (false, false);
        for proposal in proposals {
            adds |= proposal.op == Kind::Add;
            moves |= proposal.op == Kind::ToProbation;
        }
        if adds && !moves {
            return Err(format!(
                "an add at the {}-line cap requires to_probation",
                check::MAX_LINES
            ));
        }
    }
    Ok(())
}

type ProjectLessons<'a> = BTreeMap<&'a str, &'a str>;
type EvidenceDays<'a> = BTreeMap<&'a str, u64>;

/// Maps citable evidence hashes to their project, for project lessons, and to their day.
fn lesson_sources<'a>(input: &EditorInput<'a>) -> (ProjectLessons<'a>, EvidenceDays<'a>) {
    let evidence = input.evidence;
    let project_lessons: BTreeMap<_, _> = input
        .classified
        .iter()
        .filter_map(|entry| {
            entry
                .project
                .as_deref()
                .map(|project| (entry.hash.as_str(), project))
        })
        .collect();
    let mut dates: BTreeMap<_, _> = input
        .lessons
        .iter()
        .map(|entry| (entry.hash.as_str(), evidence.events[&entry.hash].day))
        .collect();
    dates.extend(input.mined.iter().filter_map(|item| {
        item.keys
            .values()
            .max()
            .map(|&stamp| (item.hash.as_str(), date::day_from_millis(stamp)))
    }));
    dates.extend(
        project_lessons
            .keys()
            .map(|&hash| (hash, evidence.events[hash].day)),
    );
    (project_lessons, dates)
}

fn change_count<'a>(proposals: impl Iterator<Item = &'a model::Proposal>) -> usize {
    proposals
        .filter(|proposal| proposal.op != model::Kind::Renew)
        .count()
}

fn reject_core<'a>(
    proposals: impl Iterator<Item = &'a model::Proposal>,
    rules: &Rules,
    evidence: &Evidence,
) -> Result<(), String> {
    proposals
        .filter(|proposal| !proposal.op.issue())
        .try_for_each(|proposal| {
            rules.reject_core(&proposal.id).map_err(|error| {
                if operations::validate_target(proposal, evidence).is_ok() {
                    error
                } else {
                    "only the owner may change Core".into()
                }
            })
        })
}

fn correction_request(
    proposals: &[model::Proposal],
    dropped: &BTreeMap<usize, String>,
) -> Vec<Value> {
    dropped.iter().enumerate().map(|(position, (&index, reason))| {
        json!({"correction": position + 1, "proposal": proposals[index], "reason": reason})
    }).collect()
}

#[derive(Default)]
struct Corrections {
    operations: Vec<model::Proposal>,
    by_number: BTreeMap<usize, usize>,
}

fn correction_reply(
    editor: &model::Editor<'_>,
    cwd: &Path,
    requested: Vec<Value>,
    rules: &Rules,
    evidence: &Evidence,
    summary: &mut Summary,
) -> Result<Corrections, String> {
    let count = requested.len();
    match editor.correct(cwd, &Value::Array(requested)) {
        Ok(reply) => {
            reject_core(reply.iter().map(|fix| &fix.proposal), rules, evidence)?;
            if reply.len() <= count {
                return Ok(numbered_corrections(reply, count, summary));
            }
            summary.local.push(format!(
                "- Editor: correction reply returned {} operations for {count} dropped.",
                reply.len(),
            ));
        }
        Err(error) => summary
            .local
            .push(format!("- Editor: correction request failed. {error}.")),
    }
    Ok(Corrections::default())
}

fn numbered_corrections(
    reply: Vec<model::Correction>,
    count: usize,
    summary: &mut Summary,
) -> Corrections {
    let mut seen = BTreeSet::new();
    let repeated: BTreeSet<_> = reply
        .iter()
        .filter_map(|fix| fix.number)
        .filter(|&number| !seen.insert(number))
        .collect();
    let mut corrections = Corrections::default();
    for fix in reply {
        let op = fix.proposal.op.label();
        let reason = match fix.number {
            None => "without a valid correction number",
            Some(number) if repeated.contains(&number) => "with a repeated correction number",
            Some(number) => match usize::try_from(number) {
                Ok(number) if (1..=count).contains(&number) => {
                    corrections
                        .by_number
                        .insert(number, corrections.operations.len());
                    corrections.operations.push(fix.proposal);
                    continue;
                }
                _ => "with an unknown correction number",
            },
        };
        summary
            .local
            .push(format!("- Editor: ignored {op} {reason}."));
    }
    corrections
}

/// Checks one proposal and returns the repository for an issue operation.
/// Errors reach the summary, so they name the ID only after it passes redaction.
fn validate_operation(
    proposal: &model::Proposal,
    operations: &Operations,
    dates: &EvidenceDays<'_>,
    project_lessons: &ProjectLessons<'_>,
    input: &EditorInput<'_>,
) -> Result<Option<String>, String> {
    use model::Kind;
    let evidence = input.evidence;
    let id = &proposal.id;
    operations::validate_target(proposal, evidence)?;
    let hashes: BTreeSet<_> = proposal.evidence.iter().map(String::as_str).collect();
    let repo = if proposal.op == Kind::Project {
        let Some(project) = hashes.first().and_then(|hash| project_lessons.get(hash)) else {
            return Err("project operation requires project-specific evidence".into());
        };
        if !hashes
            .iter()
            .all(|hash| project_lessons.get(hash) == Some(project))
        {
            return Err("project operation requires evidence from one project".into());
        }
        let mut matches = evidence
            .repos
            .iter()
            .filter(|(_, name)| name.eq_ignore_ascii_case(project));
        let repo = matches.next();
        if matches.next().is_some() {
            None
        } else {
            repo.map(|(owner, name)| format!("{owner}/{name}"))
        }
    } else if proposal.op.issue() {
        Some(git::package_repository()?.to_owned())
    } else {
        None
    };
    if hashes.len() < 2
        || !hashes.iter().all(|hash| {
            dates.contains_key(hash)
                && project_lessons.contains_key(hash) == (proposal.op == Kind::Project)
        })
    {
        return Err(format!(
            "{id} requires at least 2 distinct new lesson hashes or mined evidence hashes"
        ));
    }
    if !evidence.public_text(&proposal.reason, model::REASON_LIMIT) {
        return Err(format!("{id} requires a redacted one-line reason"));
    }
    if proposal
        .text
        .as_deref()
        .is_some_and(|text| !evidence.public_text(text, model::TEXT_LIMIT))
    {
        return Err(format!("{id} requires a redacted one-line instruction"));
    }
    operations.validate(proposal, dates, evidence, input.findings)?;
    if proposal.op.issue() && (proposal.text.is_some() || proposal.review_by.is_some()) {
        return Err(format!("{id} has unexpected issue fields"));
    }
    Ok(repo)
}

fn record_classifications<'a>(
    classified: &'a [model::Classification],
    evidence: &Evidence,
    rows: &mut Vec<ledger::Row<'a>>,
    public_ledger: &mut String,
    private_ledger: &mut String,
    summary: &mut Summary,
) -> Result<(), String> {
    for entry in classified {
        let event = &evidence.events[&entry.hash];
        let row = ledger::Row {
            day: event.day,
            hash: &entry.hash,
            verdict: entry.verdict.label(),
            rule: entry.rule_id.as_deref().unwrap_or_default(),
            summary: entry.verdict.label(),
        };
        if let Some(project) = &entry.project {
            summary
                .projects
                .entry(project.clone())
                .or_default()
                .push(entry.summary.clone());
            row.append(private_ledger)?;
            continue;
        }
        summary.count(entry);
        row.append(public_ledger)?;
        rows.push(row);
    }
    Ok(())
}

fn program_sections(program: &str) -> Result<(&str, &str, &str), String> {
    let (librarian, other) = program
        .split_once("## Miner\n")
        .ok_or("retro program needs a Miner part")?;
    let (miner, editor) = other
        .split_once("## Editor\n")
        .ok_or("retro program needs an Editor part")?;
    Ok((librarian, miner, editor))
}

fn seen_hashes<'a>(rows: &[ledger::Row<'a>]) -> Result<BTreeSet<&'a str>, String> {
    let mut seen = BTreeSet::new();
    if rows.iter().any(|row| !seen.insert(row.hash)) {
        return Err("duplicate evidence hash in the retro ledgers".into());
    }
    Ok(seen)
}

fn append_judgments(
    ledger: &mut String,
    judges: &[rules::Judgment],
    today: u64,
) -> Result<(), String> {
    for judge in judges {
        ledger::Row {
            day: today,
            hash: &judge.hash,
            verdict: judge.verdict.label(),
            rule: &judge.id,
            summary: &judge.summary,
        }
        .append(ledger)?;
        if judge.expired {
            ledger::Row {
                day: today,
                hash: &format!("{}:expiry", judge.hash),
                verdict: "expired",
                rule: &judge.id,
                summary: "Trial expired at day 42.",
            }
            .append(ledger)?;
        }
    }
    Ok(())
}

struct EditorInput<'a> {
    due: &'a [String],
    judges: &'a [rules::Judgment],
    stale: &'a [String],
    lessons: &'a [&'a model::Classification],
    mined: &'a [mining::Combined],
    today: u64,
    evidence: &'a Evidence,
    classified: &'a [model::Classification],
    findings: &'a BTreeMap<String, u64>,
}

fn editor_input(
    cwd: &Path,
    input: &EditorInput<'_>,
    operations: &Operations,
) -> Result<Value, String> {
    let evidence = input.evidence;
    let key = |entry: &model::Classification| {
        evidence
            .public_text(&entry.summary, 120)
            .then(|| mining::summary_key(&entry.summary))
    };
    let lessons: Vec<_> = input
        .lessons
        .iter()
        .map(|entry| {
            let event = &evidence.events[&entry.hash];
            json!({"hash": entry.hash, "rule_id": entry.rule_id, "signal": event.signal,
            "finding_key": key(entry), "snippet": event.snippet})
        })
        .collect();
    let project_lessons: Vec<_> = input
        .classified
        .iter()
        .filter(|entry| entry.project.is_some())
        .map(|entry| {
            json!({"hash": entry.hash, "project": entry.project, "summary": entry.summary,
            "finding_key": key(entry)})
        })
        .collect();
    let dir = cwd.join(install::SKILLS);
    let mut names = install::local_skills(&dir)?;
    names.sort();
    let mut skills = Vec::with_capacity(names.len());
    for directory in names {
        let path = dir.join(directory).join("SKILL.md");
        let contents = check::skills::read(&path)?;
        let (name, description, _) = check::skills::frontmatter(&contents)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        skills.push(json!({"name": name, "description": description}));
    }
    Ok(json!({
        "new_lessons": lessons, "mined": input.mined, "project_lessons": project_lessons,
        "verdicts": input.judges.iter().map(rules::Judgment::json).collect::<Vec<_>>(),
        "due": input.due, "stale": input.stale, "today": date::iso_date(input.today), "skills": skills,
        "operation_grades": operations.grades, "rejected_operations": operations.rejected()
    }))
}

fn classify(
    cwd: &Path,
    program: &str,
    rules: &Rules,
    evidence: &Evidence,
    summary: &mut Summary,
) -> Result<Vec<model::Classification>, String> {
    use model::Verdict::{Covered, ProjectSpecific};
    if evidence.events.is_empty() {
        return Ok(Vec::new());
    }
    let reply = model::librarian(cwd, program, &rules.shared, evidence)?;
    let mut reported = BTreeSet::new();
    let ids: BTreeSet<_> = rules.ids().collect();
    let mut validate = |item: Value| {
        let invalid = "librarian returned an invalid classification item";
        let hash = item["hash"].as_str().ok_or(invalid)?;
        let (hash, event) = evidence
            .events
            .get_key_value(hash)
            .ok_or("librarian returned an unknown evidence hash")?;
        if !reported.insert(hash) {
            return Err("librarian classified an event twice");
        }
        let entry: model::Classification = serde_json::from_value(item).map_err(|_| invalid)?;
        if entry.verdict == ProjectSpecific {
            if entry.project.is_none()
                || entry.project != event.project
                || entry.rule_id.is_some()
                || !model::one_line(&entry.summary, 120)
            {
                return Err("invalid project-specific classification");
            }
        } else if entry.project.is_some()
            || entry.rule_id.as_deref().is_some_and(|id| !ids.contains(id))
            || (entry.verdict == Covered && entry.rule_id.is_none())
            || !model::one_line(&entry.summary, 120)
        {
            return Err("librarian returned an invalid rule ID or summary");
        }
        Ok(entry)
    };
    let mut classified = Vec::new();
    let mut reasons = BTreeMap::new();
    for item in reply {
        match validate(item) {
            Ok(entry) => classified.push(entry),
            Err(reason) => *reasons.entry(reason).or_insert(0) += 1,
        }
    }
    let dropped: usize = reasons.values().sum();
    let omitted = evidence.events.len() - reported.len();
    if dropped > 0 || omitted > 0 {
        let items = if dropped == 1 { "item" } else { "items" };
        let events = if omitted == 1 { "event" } else { "events" };
        summary.model_notes.push(format!(
            "- Librarian: {dropped} invalid {items} dropped, {omitted} {events} omitted."
        ));
        summary.model_notes.extend(
            reasons
                .into_iter()
                .map(|(reason, count)| format!("  - {count}: {reason}.")),
        );
    }
    Ok(classified)
}

fn since(cwd: &Path, base: &str, today: u64) -> Result<u64, String> {
    let last = git_at(
        cwd,
        &[
            "log",
            "--first-parent",
            "-1",
            "--format=%at",
            &format!("--grep={}", publish::RETRO_TITLE),
            "--fixed-strings",
            base,
        ],
    )?;
    if last.is_empty() {
        return Ok(date::monday(today) - 21);
    }
    let stamp = last
        .trim()
        .parse::<u64>()
        .map_err(|_| "invalid last retro timestamp")?
        .checked_mul(1000)
        .ok_or("last retro timestamp overflow")?;
    // Include the prior run's UTC day so later events on that day remain eligible.
    Ok(date::day_from_millis(stamp).min(today))
}

#[derive(Default)]
struct Summary {
    signal_quality: Option<SignalQuality>,
    public: Vec<String>,
    local: Vec<String>,
    projects: BTreeMap<String, Vec<String>>,
    upstream: Vec<String>,
    counts: BTreeMap<model::Verdict, usize>,
    model_notes: Vec<String>,
    core_due: Vec<String>,
    edits: usize,
    defaults: usize,
}

impl Summary {
    fn mined(
        &mut self,
        mined: &[mining::Combined],
        today: u64,
        public_ledger: &mut String,
    ) -> Result<(), String> {
        for item in mined {
            ledger::Row {
                day: today,
                hash: &item.hash,
                verdict: item.kind.ledger_label(),
                rule: item.rule_id.as_deref().unwrap_or_default(),
                summary: &item.summary,
            }
            .append(public_ledger)?;
            let count = item.sessions;
            let tool_calls = item.tool_calls;
            let tokens = item.tokens;
            self.public.push(format!(
                "- {} ({count} sessions, {tool_calls} tool calls, {tokens} tokens)",
                item.summary
            ));
        }
        Ok(())
    }

    fn count(&mut self, entry: &model::Classification) {
        *self.counts.entry(entry.verdict).or_default() += 1;
        if entry.verdict != model::Verdict::Noise {
            self.model_notes
                .push(format!("- {}. {}", entry.verdict.label(), entry.summary));
        }
    }

    fn grade_operations(&mut self, grades: &[operations::Grade]) {
        self.local.extend(
            grades
                .iter()
                .map(|grade| format!("- {} {}. {}.", grade.kind, grade.target, grade.outcome)),
        );
    }

    fn proposals(&mut self, proposals: &[&model::Proposal]) {
        for proposal in proposals {
            self.public
                .push(format!("- {} {}.", proposal.op.label(), proposal.id));
            self.model_notes
                .push(format!("- {}. {}", proposal.id, proposal.reason));
        }
    }

    fn corrections(
        &mut self,
        proposals: &[model::Proposal],
        dropped: &BTreeMap<usize, String>,
        corrections: &Corrections,
        still_dropped: &BTreeMap<usize, String>,
    ) {
        for (position, (&index, reason)) in dropped.iter().enumerate() {
            let proposal = &proposals[index];
            let op = proposal.op.label();
            let correction = corrections.by_number.get(&(position + 1));
            let note = match correction
                .map(|&index| (&corrections.operations[index], still_dropped.get(&index)))
            {
                Some((fix, None)) => format!(
                    "- Editor: corrected {} {}. {reason}.",
                    fix.op.label(),
                    fix.id
                ),
                Some((fix, Some(error))) if fix.op != proposal.op || error != reason => format!(
                    "- Editor: dropped {op}. {reason}. Correction rejected ({}). {error}.",
                    fix.op.label()
                ),
                _ => format!("- Editor: dropped {op}. {reason}."),
            };
            self.local.push(note);
        }
    }

    fn trend(&mut self, trend: &Value) {
        if let Some(weeks) = trend["weeks"].as_array() {
            for week in weeks {
                let name = week["week"].as_str().unwrap_or_default();
                let count = week["local"]["sessions"].as_u64().unwrap_or_default();
                let rate = week["friction_per_10_sessions"]
                    .as_f64()
                    .map_or_else(|| "unavailable".into(), |rate| format!("{rate:.1}"));
                self.local.push(format!(
                    "- {name}. {count} sessions. Friction per 10 sessions {rate}."
                ));
            }
        }
    }

    fn rules(&mut self, edited: usize, renewed: &[String], judges: &[rules::Judgment]) {
        self.edits = edited;
        self.defaults = renewed.len();
        let total: usize = self.counts.values().sum();
        let counts = self
            .counts
            .iter()
            .map(|(verdict, count)| format!("{count} {}", verdict.label()))
            .collect::<Vec<_>>()
            .join(", ");
        if total > 0 {
            self.public
                .insert(0, format!("Classified {total} events ({counts})."));
        }
        if edited > 0 || !renewed.is_empty() {
            self.public.push(format!(
                "Applied {edited} editor operations. Renewed {} rules by default.",
                renewed.len()
            ));
        }
        for id in renewed {
            self.public
                .push(format!("- Renewed {id} by three months by default."));
        }
        for id in &self.core_due {
            self.local
                .push(format!("- {id} is due for review by the Core owner."));
        }
        for judge in judges {
            self.public.push(format!(
                "- {} {}. {}",
                judge.id,
                judge.verdict.label(),
                judge.summary
            ));
            if judge.expired {
                self.public.push(format!("- {} expired.", judge.id));
            }
        }
    }

    fn short(&self) -> String {
        format!(
            "{} shared events, {} editor operations, {} default renewals.",
            self.counts.values().sum::<usize>(),
            self.edits,
            self.defaults
        )
    }

    fn highlights(&self) -> String {
        let mut highlights = vec![format!("- **Weekly retro:** {}", self.short())];
        highlights.extend(
            self.public
                .iter()
                .filter_map(|line| line.strip_prefix("- "))
                .take(4)
                .map(|line| format!("- **Rules and evidence:** {line}")),
        );
        highlights.join("\n")
    }

    fn render(
        &self,
        week: &str,
        status: &str,
        include_model_notes: bool,
        show_quality: bool,
    ) -> String {
        let mut full = vec![format!("# Kaizen retro {week}"), status.into()];
        if show_quality && let Some(quality) = self.signal_quality {
            full.push(quality.line());
        }
        full.extend(self.public.iter().cloned());
        full.extend(self.local.iter().cloned());
        if include_model_notes {
            if !self.model_notes.is_empty() {
                full.push("## Model notes".into());
                full.extend(self.model_notes.iter().cloned());
            }
            for (project, lessons) in &self.projects {
                full.push(format!("## Project {project}"));
                full.extend(lessons.iter().map(|lesson| format!("- {lesson}")));
            }
        }
        if !self.upstream.is_empty() {
            full.push("## Upstream".into());
            full.extend(self.upstream.iter().map(|line| format!("- {line}")));
        }
        full.join("\n\n") + "\n"
    }
}
