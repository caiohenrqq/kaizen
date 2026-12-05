use super::{
    REVIEW_WINDOW, command,
    evidence::Evidence,
    model::{Kind, Proposal},
};
use crate::{
    check::{self, RULES, SECTIONS, rule, rule_fields, rule_id, section},
    date, git, ledger,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) const PROBATION: &str = "rules/probation.md";
const WINDOW: u64 = 14 * date::MILLIS_PER_DAY;
const MIN_SESSIONS: usize = 5;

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

    pub fn validate_proposals<'a>(
        &self,
        proposals: &'a [Proposal],
        lessons: &BTreeSet<&str>,
        evidence: &Evidence,
        judges: &[Judgment],
        edit: &Edit<'_>,
    ) -> Result<Vec<(&'a Proposal, String)>, String> {
        let mut previews = Vec::with_capacity(proposals.len());
        let changes = proposals.iter().filter(|op| op.op != Kind::Renew).count();
        if changes > 5 {
            return Err("editor proposed more than 5 rule changes".into());
        }
        let mut edited = BTreeSet::new();
        for proposal in proposals {
            let id = &proposal.id;
            if !check::valid_id(id) || !edited.insert(id) {
                return Err("editor used an invalid or repeated rule ID".into());
            }
            let hashes: BTreeSet<_> = proposal.evidence.iter().map(String::as_str).collect();
            if hashes.len() < 2 || !hashes.is_subset(lessons) {
                return Err(format!(
                    "{id} requires at least 2 distinct new lesson hashes or mined evidence hashes"
                ));
            }
            if !evidence.public_text(&proposal.reason, 240) {
                return Err(format!("{id} requires a redacted one-line reason"));
            }
            if proposal.text.is_some() != matches!(proposal.op, Kind::Add | Kind::Reword)
                || proposal.review_by.is_some() != (proposal.op == Kind::Renew)
            {
                return Err(format!("{id} has unexpected or missing operation fields"));
            }
            if proposal
                .text
                .as_deref()
                .is_some_and(|text| !evidence.public_text(text, 500))
            {
                return Err(format!("{id} requires a redacted one-line instruction"));
            }
            if proposal.op != Kind::Renew
                && judges
                    .iter()
                    .any(|judge| judge.id == *id && judge.verdict != Verdict::NotEnoughData)
            {
                return Err(format!("{id} already received a trial verdict this retro"));
            }
            let mut preview = self.clone();
            preview.apply(proposal, edit)?;
            previews.push((proposal, preview.shared));
        }
        Ok(previews)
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
        if existing.as_ref().is_some_and(|entry| core(entry.before)) {
            return Err(format!("{id}: only the owner may change Core"));
        }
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

pub(super) fn reject_reused_ids(
    cwd: &Path,
    base: &str,
    proposals: &[Proposal],
) -> Result<(), String> {
    let added: BTreeSet<_> = proposals
        .iter()
        .filter(|entry| entry.op == Kind::Add)
        .map(|entry| entry.id.as_str())
        .collect();
    if added.is_empty() {
        return Ok(());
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
    for id in diff
        .lines()
        .filter_map(|line| line.strip_prefix(['+', '-']).and_then(rule_id))
    {
        if added.contains(id) {
            return Err(format!(
                "{id} already appears in rule history. Use an unused ID."
            ));
        }
    }
    Ok(())
}

pub(super) struct Trial {
    id: String,
    changed: u64,
    previous: Option<String>,
    revision: String,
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
    NotEnoughData,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Reverted => "reverted",
            Self::NotEnoughData => "not_enough_data",
        }
    }
}

fn verdict(before: (usize, usize), after: (usize, usize), votes: i64) -> Verdict {
    if votes != 0 {
        return if votes < 0 {
            Verdict::Reverted
        } else {
            Verdict::Kept
        };
    }
    if before.1 < MIN_SESSIONS || after.1 < MIN_SESSIONS {
        return Verdict::NotEnoughData;
    }
    // Scale the baseline count to the number of sessions in the after window.
    if after.0.saturating_sub(2) as u128 * before.1 as u128 >= before.0 as u128 * after.1 as u128
        && after.0 >= 2
    {
        Verdict::Reverted
    } else {
        Verdict::Kept
    }
}

pub(super) struct Judgment {
    pub id: String,
    pub hash: String,
    pub verdict: Verdict,
    pub summary: String,
}

impl Judgment {
    pub fn json(&self) -> Value {
        json!({"rule_id": self.id, "verdict": self.verdict.label(), "summary": self.summary})
    }
}

pub(super) fn judge(
    trials: Vec<Trial>,
    rules: &mut Rules,
    now: u64,
    week: &str,
    evidence: &Evidence,
    rows: &[ledger::Row<'_>],
) -> Result<Vec<Judgment>, String> {
    let mut judgments = Vec::new();
    for trial in trials
        .into_iter()
        .filter(|trial| trial.changed + WINDOW <= now)
    {
        let id = &trial.id;
        let metrics = |from, to| {
            let window = from..to;
            let events = rows
                .iter()
                .filter(|row| {
                    row.rule == id
                        && row.verdict == "covered"
                        && evidence
                            .friction
                            .get(row.hash)
                            .is_some_and(|stamp| window.contains(stamp))
                })
                .count();
            let sessions: BTreeSet<_> = evidence
                .sessions
                .iter()
                .filter(|(timestamp, _)| window.contains(timestamp))
                .map(|(_, session)| session)
                .collect();
            (events, sessions.len())
        };
        let before = metrics(trial.changed.saturating_sub(WINDOW), trial.changed);
        let after = metrics(trial.changed, trial.changed + WINDOW);
        let after_window = trial.changed..trial.changed + WINDOW;
        let votes = evidence
            .votes
            .iter()
            .filter(|(stamp, rule, _)| rule == id && after_window.contains(stamp))
            .map(|(_, _, value)| value)
            .sum();
        let outcome = verdict(before, after, votes);
        let hash = format!("judge:{week}:{}:{id}", trial.revision);
        if rows.iter().any(|row| row.hash == hash) {
            continue;
        }
        match outcome {
            Verdict::Kept => {
                let entry = rule(&rules.shared, id).ok_or("missing trial rule")?;
                let current = fields(entry.line)?;
                let active = line(id, "active", current.review, current.text);
                replace(&mut rules.shared, id, Some(&active))?;
            }
            Verdict::Reverted => replace(&mut rules.shared, id, trial.previous.as_deref())?,
            Verdict::NotEnoughData => {}
        }
        judgments.push(Judgment {
            id: trial.id,
            hash,
            verdict: outcome,
            summary: format!(
                "{} covered friction events in {} sessions before. {} in {} sessions after. Net vote {votes}.",
                before.0, before.1, after.0, after.1
            ),
        });
    }
    Ok(judgments)
}

#[cfg(test)]
mod tests {
    use super::{Verdict, verdict};

    #[test]
    fn judges_normalized_friction_and_requires_five_sessions_per_window() {
        assert_eq!(verdict((4, 5), (2, 5), 0), Verdict::Kept);
        assert_eq!(verdict((4, 10), (2, 5), 0), Verdict::Kept);
        assert_eq!(verdict((2, 10), (2, 5), 0), Verdict::Kept);
        assert_eq!(verdict((2, 10), (3, 5), 0), Verdict::Reverted);
        assert_eq!(verdict((4, 4), (0, 5), 0), Verdict::NotEnoughData);
        assert_eq!(verdict((0, 5), (4, 4), 0), Verdict::NotEnoughData);
        assert_eq!(verdict((0, 0), (0, 0), -1), Verdict::Reverted);
        assert_eq!(verdict((0, 5), (9, 5), 1), Verdict::Kept);
    }
}
