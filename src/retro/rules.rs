use super::{
    REVIEW_WINDOW, command,
    model::{Kind, Proposal},
    trial::{self, Counts},
};
use crate::{
    check::{self, RULES, SECTIONS, rule, rule_fields, rule_id, section},
    date,
    eval::{self, PairOutcome, TrialHistory},
    git,
    hook::config::digest,
    ledger,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) const PROBATION: &str = "rules/probation.md";
const WINDOW: u64 = trial::LOOKS[0] * date::MILLIS_PER_DAY;

#[derive(Clone)]
pub(super) struct Rules {
    pub shared: String,
    pub probation: String,
}

struct Fields<'a> {
    status: &'a str,
    review: u64,
    text: &'a str,
}

fn fields(line: &str) -> Result<Fields<'_>, String> {
    let mut fields = rule_fields(line).ok_or("invalid rule line")?.map(str::trim);
    fields.next();
    let status = fields.next().ok_or("missing rule status")?;
    let review = fields
        .next()
        .and_then(date::parse_day)
        .ok_or("invalid rule review date")?;
    let text = fields
        .next()
        .filter(|text| !text.is_empty())
        .ok_or("missing rule text")?;
    Ok(Fields {
        status,
        review,
        text,
    })
}

fn line(id: &str, status: &str, review: u64, text: &str) -> String {
    format!("- {id} | {status} | {} | {text}", date::iso_date(review))
}

fn replace(contents: &mut String, id: &str, replacement: Option<&str>) -> Result<(), String> {
    let entry = rule(contents, id).ok_or_else(|| format!("rule {id} disappeared"))?;
    let newline = if entry.line.ends_with("\r\n") {
        "\r\n"
    } else if entry.line.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    *contents = replacement.map_or_else(
        || format!("{}{}", entry.before, entry.after),
        |new| format!("{}{new}{newline}{}", entry.before, entry.after),
    );
    Ok(())
}

fn push(contents: &mut String, line: &str) {
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    contents.push_str(line);
    contents.push('\n');
}

fn core(before: &str) -> bool {
    section(before) == Some(SECTIONS[0])
}

impl Rules {
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.shared
            .lines()
            .chain(self.probation.lines())
            .filter_map(rule_id)
    }

    pub fn due(&self, today: u64) -> Result<(Vec<String>, Vec<String>), String> {
        let mut due = Vec::new();
        let mut owner = Vec::new();
        let mut heading = None;
        for line in self.shared.lines() {
            if line.starts_with("## ") {
                heading = Some(line.trim_end());
            }
            if let Some(id) = rule_id(line) {
                let (window, list) = if heading == Some(SECTIONS[0]) {
                    (30, &mut owner)
                } else {
                    (REVIEW_WINDOW, &mut due)
                };
                if fields(line)?.review <= today + window {
                    list.push(id.into());
                }
            }
        }
        Ok((due, owner))
    }

    pub fn validate(&self, root: &Path, base: &str) -> Result<(), String> {
        check::core_unchanged(base, &self.shared)?;
        check::validate_file(&root.join(RULES), &self.shared)?;
        let mut ids = BTreeSet::new();
        for line in self.probation.lines() {
            if line.trim().is_empty() || line.starts_with(['#', '>']) {
                continue;
            }
            let id = check::validate_probation(line)?;
            if rule(&self.shared, id).is_some() || !ids.insert(id) {
                return Err(format!(
                    "duplicate rule ID {id} across shared rules and probation"
                ));
            }
        }
        Ok(())
    }

    pub fn reject_core(&self, id: &str) -> Result<(), String> {
        if rule(&self.shared, id).is_some_and(|entry| core(entry.before)) {
            return Err(format!("{id}: only the owner may change Core"));
        }
        Ok(())
    }

    /// Returns the shared rules with only this proposal applied.
    pub fn preview(
        &self,
        proposal: &Proposal,
        judges: &[Judgment],
        edit: &Edit<'_>,
    ) -> Result<String, String> {
        let id = &proposal.id;
        if proposal.text.is_some() != matches!(proposal.op, Kind::Add | Kind::Reword)
            || proposal.review_by.is_some() != (proposal.op == Kind::Renew)
        {
            return Err(format!("{id} has unexpected or missing operation fields"));
        }
        if proposal.op != Kind::Renew
            && judges
                .iter()
                .any(|judge| judge.id == *id && !judge.pending())
        {
            return Err(format!("{id} already received a trial verdict this retro"));
        }
        let mut preview = self.clone();
        preview.apply(proposal, edit)?;
        if proposal.text.is_some() {
            let entry = rule(&preview.shared, id).ok_or("edited rule disappeared")?;
            check::check_rule(entry.line, false).map_err(|error| format!("{id}: {error}"))?;
        }
        Ok(preview.shared)
    }

    pub fn edit(
        &mut self,
        proposals: &[&Proposal],
        edit: &Edit<'_>,
    ) -> Result<Vec<String>, String> {
        for proposal in proposals {
            self.apply(proposal, edit)?;
        }
        let (omitted, _) = self.due(edit.today)?;
        for id in &omitted {
            let entry = rule(&self.shared, id).ok_or("due rule disappeared")?;
            let current = fields(entry.line)?;
            let updated = line(id, current.status, edit.renewal, current.text);
            replace(&mut self.shared, id, Some(&updated))?;
        }
        Ok(omitted)
    }

    fn apply(&mut self, proposal: &Proposal, edit: &Edit<'_>) -> Result<(), String> {
        let id = &proposal.id;
        let existing = rule(&self.shared, id);
        let probation = rule(&self.probation, id).is_some();
        self.reject_core(id)?;
        match proposal.op {
            Kind::Add => {
                let category = id.split_once('-').ok_or("missing rule category")?.0;
                if existing.is_some() || probation || !edit.categories.contains(category) {
                    return Err(format!("{id} needs a unique ID in an existing category"));
                }
                let text = proposal.text.as_deref().ok_or("missing new rule text")?;
                push(&mut self.shared, &line(id, "trial", edit.renewal, text));
            }
            Kind::DeleteFromProbation => {
                if !probation {
                    return Err(format!("{id} can be deleted only from probation"));
                }
                replace(&mut self.probation, id, None)?;
            }
            operation => {
                let current = fields(
                    existing
                        .ok_or_else(|| format!("unknown shared rule {id}"))?
                        .line,
                )?;
                let updated = match operation {
                    Kind::Reword => {
                        let text = proposal.text.as_deref().ok_or("missing reworded text")?;
                        if text == current.text {
                            return Err(format!("{id} has no wording change"));
                        }
                        Some(line(id, "trial", current.review, text))
                    }
                    Kind::ToProbation => {
                        push(
                            &mut self.probation,
                            &line(id, "probation", current.review, current.text),
                        );
                        None
                    }
                    Kind::Renew => {
                        let review = proposal
                            .review_by
                            .as_deref()
                            .and_then(date::parse_day)
                            .filter(|&day| day > edit.today + REVIEW_WINDOW && day > current.review)
                            .filter(|_| edit.due.iter().any(|due_id| due_id == id))
                            .ok_or_else(|| {
                                format!(
                                    "{id} needs a due rule and a later review date beyond 14 days"
                                )
                            })?;
                        Some(line(id, current.status, review, current.text))
                    }
                    _ => return Err("unexpected shared-rule operation".into()),
                };
                replace(&mut self.shared, id, updated.as_deref())?;
            }
        }
        Ok(())
    }
}

pub(super) struct Edit<'a> {
    categories: BTreeSet<String>,
    due: &'a [String],
    today: u64,
    renewal: u64,
}

impl<'a> Edit<'a> {
    pub fn new(rules: &Rules, due: &'a [String], today: u64) -> Self {
        let categories = rules
            .ids()
            .filter_map(|id| id.split_once('-'))
            .map(|(category, _)| category.to_owned())
            .collect();
        Self {
            categories,
            due,
            today,
            renewal: date::after_months(today, 3),
        }
    }
}

/// Returns every rule ID in the history of either rules file. Skips the scan without an add.
pub(super) fn past_ids(
    cwd: &Path,
    base: &str,
    proposals: &[Proposal],
) -> Result<BTreeSet<String>, String> {
    if !proposals.iter().any(|entry| entry.op == Kind::Add) {
        return Ok(BTreeSet::new());
    }
    let diff = super::git_at(
        cwd,
        &[
            "log",
            "--first-parent",
            "--format=",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-p",
            "-U0",
            base,
            "--",
            RULES,
            PROBATION,
        ],
    )?;
    Ok(diff
        .lines()
        .filter_map(|line| line.strip_prefix(['+', '-']).and_then(rule_id))
        .map(str::to_owned)
        .collect())
}

pub(super) struct Trial {
    id: String,
    changed: u64,
    previous: Option<String>,
    revision: String,
    before_hash: String,
    after_hash: String,
}

pub(super) fn trials(cwd: &Path, base: &str, rules: &str) -> Result<Vec<Trial>, String> {
    let mut pending = BTreeMap::new();
    for id in rules.lines().filter_map(rule_id) {
        let entry = rule(rules, id).ok_or("missing rule")?;
        let current = fields(entry.line)?;
        if current.status == "trial" && !core(entry.before) {
            pending.insert(id, current.text);
        }
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let log = git::output(
        command("git", cwd).args([
            "log",
            "--first-parent",
            "--format=%H%x09%ct",
            base,
            "--",
            RULES,
        ]),
        "git log for trials",
    )?;
    let commits: Vec<_> = log
        .lines()
        .map(|entry| entry.split_once('\t').ok_or("invalid rule history"))
        .collect::<Result<_, _>>()?;
    let mut trials = Vec::new();
    for (index, &(commit, timestamp)) in commits.iter().enumerate() {
        let previous = if let Some(&(parent, _)) = commits.get(index + 1) {
            git::output(
                command("git", cwd).args(["show", &format!("{parent}:{RULES}")]),
                "git show earlier rules",
            )?
        } else {
            String::new()
        };
        let changed = timestamp
            .parse::<u64>()
            .map_err(|_| "invalid rule change timestamp")?
            .checked_mul(1000)
            .ok_or("rule change timestamp overflow")?;
        let after = git::output(
            command("git", cwd).args(["show", &format!("{commit}:{RULES}")]),
            "git show trial rules",
        )?;
        pending.retain(|&id, text| {
            let old = rule(&previous, id);
            if old
                .as_ref()
                .and_then(|entry| fields(entry.line).ok())
                .is_some_and(|old| old.status == "trial" && old.text == *text)
            {
                return true;
            }
            trials.push(Trial {
                id: id.into(),
                changed,
                revision: commit.into(),
                before_hash: digest(&previous),
                after_hash: digest(&after),
                previous: old.map(|entry| entry.line.trim_end_matches(['\r', '\n']).into()),
            });
            false
        });
        if pending.is_empty() {
            break;
        }
    }
    if !pending.is_empty() {
        return Err("cannot find the change that started each trial".into());
    }
    Ok(trials)
}

pub(super) fn earliest(trials: &[Trial], now: u64) -> u64 {
    trials
        .iter()
        .map(|trial| trial.changed.saturating_sub(WINDOW))
        .min()
        .unwrap_or(now)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Verdict {
    Kept,
    Reverted,
    Inconclusive,
    NotMeasured,
}

impl Verdict {
    fn undecided(self) -> bool {
        matches!(self, Self::Inconclusive | Self::NotMeasured)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Reverted => "reverted",
            Self::Inconclusive => "inconclusive",
            Self::NotMeasured => "not_measured",
        }
    }
}

fn verdict([before, after]: [Counts; 2], p: Option<f64>, eval: Option<PairOutcome>) -> Verdict {
    let significant = p.is_some_and(|p| p <= trial::ALPHA);
    let direction = (after.events as u128 * before.sessions as u128)
        .cmp(&(before.events as u128 * after.sessions as u128));
    if eval == Some(PairOutcome::Loss) || (significant && direction.is_gt()) {
        Verdict::Reverted
    } else if eval == Some(PairOutcome::Win) || (significant && direction.is_lt()) {
        Verdict::Kept
    } else if p.is_none() && eval.is_none() {
        Verdict::NotMeasured
    } else {
        Verdict::Inconclusive
    }
}

pub(super) struct Judgment {
    pub kind: Kind,
    pub id: String,
    pub hash: String,
    pub verdict: Verdict,
    pub expired: bool,
    pub summary: String,
}

impl Judgment {
    pub fn pending(&self) -> bool {
        self.verdict.undecided() && !self.expired
    }

    pub fn json(&self) -> Value {
        json!({"rule_id": self.id, "verdict": self.verdict.label(), "expired": self.expired, "summary": self.summary})
    }
}

impl Trial {
    fn checkpoint(&self, now: u64) -> Option<u64> {
        trial::LOOKS
            .into_iter()
            .rev()
            .find(|day| self.changed.saturating_add(day * date::MILLIS_PER_DAY) <= now)
    }

    fn key(&self, look: &str) -> String {
        format!("judge:{}:{}:{look}", self.revision, self.id)
    }

    fn kind(&self) -> Kind {
        if self.previous.is_some() {
            Kind::Reword
        } else {
            Kind::Add
        }
    }

    fn pending(&self, now: u64) -> String {
        let day = now.saturating_sub(self.changed) / date::MILLIS_PER_DAY;
        format!(
            "- {} trial day {day}. Next checkpoint day {}.",
            self.id,
            trial::LOOKS[0]
        )
    }
}

const EVAL_RECEIPT: &str = " Eval evidence ";

pub(super) fn stale(rules: &Rules, evals: &TrialHistory, rows: &[ledger::Row<'_>]) -> Vec<String> {
    let mut stale = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for row in rows
        .iter()
        .rev()
        .filter(|row| row.hash.starts_with("judge:") && row.verdict == "kept")
    {
        if !seen.insert(row.rule) {
            continue;
        }
        let Some((_, receipt)) = row.summary.rsplit_once(EVAL_RECEIPT) else {
            continue;
        };
        let Some(entry) = rule(&rules.shared, row.rule) else {
            continue;
        };
        if fields(entry.line).is_ok_and(|entry| entry.status == "active")
            && !receipt.strip_suffix('.').is_some_and(|receipt| {
                evals.supports(receipt, eval::rule_hash(entry.line).as_deref())
            })
        {
            stale.insert(row.rule.to_owned());
        }
    }
    stale.into_iter().collect()
}

fn checkpoint_summary(
    look: u64,
    counts: [Counts; 2],
    p: Option<f64>,
    eval: Option<PairOutcome>,
) -> String {
    if let Some(p) = p {
        return format!(
            "Day {look}. Before {} After {} Exact p {p:.4}.",
            counts[0].describe(),
            counts[1].describe(),
        );
    }
    let evidence = match eval {
        Some(PairOutcome::NoDifference) => "The eval showed no difference.",
        Some(PairOutcome::Win) => "The trial won the eval.",
        Some(PairOutcome::Loss) => "The eval showed a hard failure.",
        None => "No usable eval.",
    };
    format!("Day {look}. No matched sessions in one or both windows. {evidence}")
}

fn coverage(total: usize, missing: &[String]) -> String {
    let covered = total - missing.len();
    let ids = if missing.is_empty() {
        "none".into()
    } else {
        missing.join(", ")
    };
    format!("- Trial eval coverage: {covered}/{total}. Missing: {ids}.")
}

pub(super) fn judge(
    cwd: &Path,
    trials: Vec<Trial>,
    rules: &mut Rules,
    now: u64,
    production: &trial::Production,
    evals: &TrialHistory,
    rows: &[ledger::Row<'_>],
) -> Result<(Vec<Judgment>, Vec<String>), String> {
    let mut judgments = Vec::new();
    let mut progress = Vec::new();
    let total = trials.len();
    let mut missing = Vec::new();
    for trial in trials {
        let id = &trial.id;
        let entry = rule(&rules.shared, id).ok_or("missing trial rule")?;
        let current = fields(entry.line)?;
        let text = eval::rule_hash(entry.line);
        let previous = trial.previous.as_deref().and_then(eval::rule_hash);
        let usable = evals.matching(id, text.as_deref(), previous.as_deref());
        if usable.is_empty() {
            missing.push(id.clone());
        }
        let failure = usable
            .iter()
            .copied()
            .find(|pair| pair.outcome == PairOutcome::Loss);
        let look = trial.checkpoint(now);
        if failure.is_none() && look.is_none() {
            progress.push(trial.pending(now));
            continue;
        }
        let (hash, counts, p, pair, expired, message) = if let Some(failure) = failure {
            (
                trial.key("hard"),
                [Counts::default(); 2],
                None,
                Some(failure),
                false,
                format!("A tagged {} eval showed a hard failure.", failure.harness),
            )
        } else {
            let look = look.ok_or("missing due checkpoint")?;
            let hash = trial.key(&look.to_string());
            if let Some(recorded) = rows.iter().find(|row| row.hash == hash) {
                let next = trial::LOOKS
                    .into_iter()
                    .find(|day| *day > look)
                    .map_or_else(String::new, |day| format!(" Next checkpoint day {day}."));
                progress.push(format!(
                    "- {id} checkpoint day {look} recorded {}.{next}",
                    recorded.verdict
                ));
                continue;
            }
            let end = trial.changed + look * date::MILLIS_PER_DAY;
            let windows = [
                trial.changed.saturating_sub(WINDOW)..trial.changed,
                trial.changed..end,
            ];
            let counts = production.measure(
                cwd,
                current.text,
                &windows,
                [&trial.before_hash, &trial.after_hash],
            )?;
            let p = trial::poisson(counts);
            let pair = usable
                .into_iter()
                .filter(|pair| pair.timestamp <= end)
                .max_by_key(|pair| (pair.outcome == PairOutcome::Win, pair.timestamp));
            let message = checkpoint_summary(look, counts, p, pair.map(|pair| pair.outcome));
            (hash, counts, p, pair, look == trial::LOOKS[2], message)
        };
        if rows.iter().any(|row| row.hash == hash) {
            continue;
        }
        let outcome = verdict(counts, p, pair.map(|pair| pair.outcome));
        let expired = expired && outcome.undecided();
        let mut summary = message;
        if outcome == Verdict::Kept {
            let active = line(id, "active", current.review, current.text);
            replace(&mut rules.shared, id, Some(&active))?;
            if verdict(counts, p, None) != Verdict::Kept
                && let Some(win) = pair
            {
                summary.push_str(EVAL_RECEIPT);
                summary.push_str(&win.receipt);
                summary.push('.');
            }
        } else if outcome == Verdict::Reverted || expired {
            replace(&mut rules.shared, id, trial.previous.as_deref())?;
        }
        judgments.push(Judgment {
            kind: trial.kind(),
            id: trial.id,
            hash,
            verdict: outcome,
            expired,
            summary,
        });
    }
    progress.push(coverage(total, &missing));
    Ok((judgments, progress))
}

#[cfg(test)]
mod tests {
    use super::{Counts, PairOutcome, Trial, Verdict, date, trial, verdict};

    #[test]
    fn verdict_prioritizes_regression_and_requires_positive_evidence_to_keep() {
        let low = Counts {
            sessions: 10,
            ..Counts::default()
        };
        let high = Counts { events: 7, ..low };
        let unmatched = [low, Counts::default()];
        assert_eq!(
            verdict(unmatched, trial::poisson(unmatched), None),
            Verdict::NotMeasured
        );
        assert_eq!(
            verdict(unmatched, None, Some(PairOutcome::NoDifference)),
            Verdict::Inconclusive
        );
        assert_eq!(verdict([low, low], Some(1.0), None), Verdict::Inconclusive);
        assert_eq!(
            verdict([low, low], Some(1.0), Some(PairOutcome::Win)),
            Verdict::Kept
        );
        assert_eq!(
            verdict(
                [low, high],
                trial::poisson([low, high]),
                Some(PairOutcome::Win)
            ),
            Verdict::Reverted
        );
        assert_eq!(
            verdict([high, low], trial::poisson([high, low]), None),
            Verdict::Kept
        );
        assert_eq!(
            verdict([low, high], Some(0.03), None),
            Verdict::Inconclusive
        );
        assert_eq!(
            verdict([low, low], None, Some(PairOutcome::Loss)),
            Verdict::Reverted
        );
    }

    #[test]
    fn only_three_fixed_looks_can_become_due() {
        let trial = Trial {
            id: "CODE-002".into(),
            changed: 0,
            previous: None,
            revision: "revision".into(),
            before_hash: "before".into(),
            after_hash: "after".into(),
        };
        for (day, checkpoint) in [
            (0, None),
            (13, None),
            (14, Some(14)),
            (27, Some(14)),
            (28, Some(28)),
            (41, Some(28)),
            (42, Some(42)),
            (90, Some(42)),
        ] {
            assert_eq!(trial.checkpoint(day * date::MILLIS_PER_DAY), checkpoint);
        }
    }
}
