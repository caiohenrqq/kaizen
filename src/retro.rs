mod eval_gate;
mod evidence;
mod mining;
mod model;
mod publish;
mod rules;
mod upstream;

use crate::{check, check::RULES, date, git, install, ledger, local};
use evidence::Evidence;
use publish::{Checkout, git_at};
use rules::{Edit, PROBATION, Rules};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

const REVIEW_WINDOW: u64 = 14;
const PRIVATE_LEDGER: &str = "retro-local.tsv";
const PROGRAM: &str = "retro/program.md";

pub(crate) fn run(dry: bool) -> Result<(), String> {
    let today = date::today()?;
    let mut week = date::iso_week(today);
    let root = std::env::current_dir().map_err(|error| format!("cannot find checkout: {error}"))?;
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate retro state")?;
    let mut summary = Summary::default();
    let lock = match lock(&state) {
        Ok(lock) => lock,
        Err(error) => {
            notify(&root, &error, &[]);
            return Err(error);
        }
    };
    let result = (|| {
        mining::prune(&state)?;
        week = publish::pending_week(&state, &week)?;
        let mut checkout = Checkout::prepare(&root, &state, &week)?;
        let result = execute(&mut checkout, &state, today, &week, dry, &mut summary);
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
    let full = summary.render(&week, &short, true);
    let path = state.join(format!("retro-{week}.md"));
    let saved = save_summary(&path, &full);
    if dry {
        print!("{}", summary.render(&week, &short, false));
    }
    notify(
        &root,
        &saved
            .as_ref()
            .err()
            .map_or(short, |error| format!("Summary write failed: {error}")),
        &summary.core_due,
    );
    drop(lock);
    match (result, saved) {
        (Err(error), Err(save)) => Err(format!("{error}. Summary write failed: {save}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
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
    // Keep the lock file in place so every process locks the same inode.
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => "another retro is running".into(),
        TryLockError::Error(error) => format!("cannot lock retro state: {error}"),
    })?;
    Ok(file)
}

fn notify(root: &Path, text: &str, core_due: &[String]) {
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
    match command("notify-send", root)
        .args(["--", "kaizen retro", &short])
        .output()
    {
        Ok(output) if output.status.success() => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Ok(output) => eprintln!("notify-send failed ({})", output.status),
        Err(error) => eprintln!("notify-send: {error}"),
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

fn private_write(path: &Path, text: &str) -> Result<(), String> {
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
}

impl Plan {
    fn changes(&self) -> Vec<(&str, &str)> {
        [
            (RULES, &self.before.shared, &self.rules.shared),
            (PROBATION, &self.before.probation, &self.rules.probation),
            (ledger::PATH, &self.public_before, &self.public_ledger),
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
    dry: bool,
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
    if let Some(status) = checkout.resume(week, dry)? {
        return Ok(status);
    }
    let cwd = &checkout.path;
    let plan = plan(cwd, &checkout.base, state, today, week, before, summary)?;
    summary.upstream = upstream::changes(cwd)?;
    let changes = plan.changes();
    for &(path, contents) in &changes {
        publish::stage(cwd, path, contents)?;
    }
    if !dry && plan.private_before != plan.private_ledger {
        private_write(&state.join(PRIVATE_LEDGER), &plan.private_ledger)?;
    }
    if changes.is_empty() {
        return Ok("nothing to change".into());
    }
    if dry {
        print!("{}", checkout.diff()?);
        return Ok(format!("Dry run. {}", summary.short()));
    }
    let public = summary.public.join("\n\n");
    let tag = checkout.publish(week, &public, &summary.highlights(), &changes)?;
    Ok(format!("Published {tag}. {}", summary.short()))
}

fn plan(
    cwd: &Path,
    base: &str,
    state: &Path,
    today: u64,
    week: &str,
    before: Rules,
    summary: &mut Summary,
) -> Result<Plan, String> {
    let mut rules = before.clone();
    let public_before = optional(&cwd.join(ledger::PATH))?;
    let private_before = optional(&state.join(PRIVATE_LEDGER))?;
    let mut rows = evidence::rows(&public_before)?;
    rows.extend(evidence::rows(&private_before)?);
    let seen = seen_hashes(&rows)?;
    let now =
        u64::try_from(date::since_epoch()?.as_millis()).map_err(|_| "retro timestamp overflow")?;
    let trials = rules::trials(cwd, base, &before.shared)?;
    let since = since(cwd, base, today)?;
    let mut evidence = Evidence::collect(
        cwd,
        state,
        today,
        since,
        rules::earliest(&trials, now),
        &seen,
    )?;
    summary.trend(&evidence.trend);
    let program = fs::read_to_string(cwd.join(PROGRAM))
        .map_err(|error| format!("cannot read retro program: {error}"))?;
    let (librarian, mining_program, editor) = program_sections(&program)?;
    let mut public_ledger = public_before.clone();
    let mut private_ledger = private_before.clone();
    let classified = classify(cwd, librarian, &rules, &evidence)?;
    let mined = mining::mine(cwd, state, mining_program, &rules, &mut evidence, &seen)?;
    summary.mined(&mined, today, &mut public_ledger)?;
    let lessons = record_classifications(
        &classified,
        &evidence,
        &mut rows,
        &mut public_ledger,
        &mut private_ledger,
        summary,
    )?;
    let judges = rules::judge(trials, &mut rules, now, week, &evidence, &rows)?;
    let (due, _) = rules.due(today)?;
    let proposals = propose(
        cwd,
        editor,
        &rules,
        &judges,
        classified.is_empty() && mined.is_empty() && due.is_empty(),
        || editor_input(cwd, &due, &judges, &lessons, &mined, today, &evidence),
    )?;
    let lesson_hashes = lessons
        .iter()
        .map(|entry| entry.hash.as_str())
        .chain(mined.iter().map(|item| item.hash.as_str()))
        .collect();
    let edit = Edit::new(&rules, &due, today);
    let previews =
        rules.validate_proposals(&proposals, &lesson_hashes, &evidence, &judges, &edit)?;
    rules::reject_reused_ids(cwd, base, &proposals)?;
    let proposals = eval_gate::filter(
        cwd,
        &rules.shared,
        previews,
        today,
        &mut public_ledger,
        summary,
    )?;
    let renewed = rules.edit(&proposals, &edit)?;
    summary.rules(proposals.len(), &renewed, &judges);
    summary.proposals(&proposals);
    let has_other_work = public_ledger != public_before
        || rules.shared != before.shared
        || rules.probation != before.probation;
    let judge_ledger = if has_other_work {
        &mut public_ledger
    } else {
        &mut private_ledger
    };
    append_judgments(judge_ledger, &judges, today)?;
    let base_rules = git_at(cwd, &["show", &format!("{base}:{RULES}")])?;
    rules.validate(cwd, &base_rules)?;
    Ok(Plan {
        before,
        rules,
        public_before,
        public_ledger,
        private_before,
        private_ledger,
    })
}

fn record_classifications<'a>(
    classified: &'a [model::Classification],
    evidence: &Evidence,
    rows: &mut Vec<ledger::Row<'a>>,
    public_ledger: &mut String,
    private_ledger: &mut String,
    summary: &mut Summary,
) -> Result<Vec<&'a model::Classification>, String> {
    let mut lessons = Vec::new();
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
        if entry.verdict == model::Verdict::NewLesson {
            lessons.push(entry);
        }
        summary.count(entry);
        row.append(public_ledger)?;
        rows.push(row);
    }
    Ok(lessons)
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
    }
    Ok(())
}

fn propose(
    cwd: &Path,
    editor: &str,
    rules: &Rules,
    judges: &[rules::Judgment],
    no_new_work: bool,
    input: impl FnOnce() -> Result<Value, String>,
) -> Result<Vec<model::Proposal>, String> {
    if no_new_work
        && judges
            .iter()
            .all(|judge| judge.verdict == rules::Verdict::NotEnoughData)
    {
        return Ok(Vec::new());
    }
    model::editor(
        cwd,
        editor,
        &format!("{}\n## Probation\n{}", rules.shared, rules.probation),
        &input()?,
    )
}

fn editor_input(
    cwd: &Path,
    due: &[String],
    judges: &[rules::Judgment],
    lessons: &[&model::Classification],
    mined: &[mining::Combined],
    today: u64,
    evidence: &Evidence,
) -> Result<Value, String> {
    let votes: Vec<_> = evidence.trend["weeks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|week| json!({"week": week["week"], "votes": week["votes"]}))
        .collect();
    let lessons: Vec<_> = lessons.iter().map(|entry| {
        let event = &evidence.events[&entry.hash];
        json!({"hash": entry.hash, "rule_id": entry.rule_id, "signal": event.signal, "snippet": event.snippet})
    }).collect();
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
        "new_lessons": lessons, "mined": mined,
        "verdicts": judges.iter().map(rules::Judgment::json).collect::<Vec<_>>(),
        "due": due, "today": date::iso_date(today), "weekly_votes": votes, "skills": skills
    }))
}

fn classify(
    cwd: &Path,
    program: &str,
    rules: &Rules,
    evidence: &Evidence,
) -> Result<Vec<model::Classification>, String> {
    use model::Verdict::{Covered, Noise, ProjectSpecific};
    if evidence.events.is_empty() {
        return Ok(Vec::new());
    }
    let classified = model::librarian(cwd, program, &rules.shared, evidence)?;
    let mut seen = BTreeSet::new();
    let ids: BTreeSet<_> = rules.ids().collect();
    for entry in &classified {
        let event = evidence
            .events
            .get(&entry.hash)
            .ok_or("librarian returned an unknown evidence hash")?;
        if !seen.insert(&entry.hash) {
            return Err("librarian classified an event twice".into());
        }
        if matches!(event.signal.as_str(), "session_start" | "session_end")
            && (entry.verdict != Noise || entry.rule_id.is_some())
        {
            return Err("librarian tagged a session boundary as evidence".into());
        }
        if entry.verdict == ProjectSpecific {
            if entry.project.is_none()
                || entry.project != event.project
                || entry.rule_id.is_some()
                || !model::one_line(&entry.summary, 120)
            {
                return Err("invalid project-specific classification".into());
            }
        } else if entry.project.is_some()
            || entry.rule_id.as_deref().is_some_and(|id| !ids.contains(id))
            || (entry.verdict == Covered && entry.rule_id.is_none())
            || !model::one_line(&entry.summary, 120)
        {
            return Err("librarian returned an invalid rule ID or summary".into());
        }
    }
    if seen.len() != evidence.events.len() {
        return Err("librarian omitted one or more evidence hashes".into());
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
        self.model_notes
            .push(format!("- {}. {}", entry.verdict.label(), entry.summary));
    }

    fn proposals(&mut self, proposals: &[&model::Proposal]) {
        for proposal in proposals {
            self.public
                .push(format!("- {} {}.", proposal.op.label(), proposal.id));
            self.model_notes
                .push(format!("- {}. {}", proposal.id, proposal.reason));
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

    fn render(&self, week: &str, status: &str, include_model_notes: bool) -> String {
        let mut full = vec![format!("# Kaizen retro {week}"), status.into()];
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
