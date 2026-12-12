use super::{
    command,
    evidence::{self, Evidence},
    mining,
    model::{self, Classification, Kind, Proposal},
    optional,
    publish::{self, git_at},
    rules,
};
use crate::{check, date, git, ledger, local};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write;
use std::fs::{self, File};
use std::num::NonZeroU64;
use std::path::Path;

pub(crate) const PATH: &str = "retro/operations.tsv";
const LEGACY_HEADER: &str = "date\thash\tkind\ttarget\tsignal\tstatus";
const HEADER: &str = "date\thash\tkind\ttarget\tsignal\tstatus\tsource\tbaseline\tresult";
const REJECTION_DAYS: u64 = 180;
const GRADE_DAYS: u64 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Retro(Kind),
    Hotfix,
    Manual,
}

impl Operation {
    fn kind(self) -> &'static str {
        match self {
            Self::Retro(kind) => kind.label(),
            _ => "change",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Retro(_) => "retro",
            Self::Hotfix => "hotfix",
            Self::Manual => "manual",
        }
    }
}

fn stat_path(signal: &str) -> Option<&'static [&'static str]> {
    Some(match signal {
        "friction_per_10" => &["friction_per_10_sessions"],
        "corrections_per_10" => &["local", "per_10_sessions", "corrections"],
        "hook_corrections_per_10" => &["signal_quality", "hook_corrections_per_10"],
        "mined_corrections_per_10" => &["signal_quality", "mined_corrections_per_10"],
        "memory_misses_per_10" => &["signal_quality", "memory_misses_per_10"],
        "baseline_pass_rate" => &["baseline", "pass_rate"],
        "baseline_tokens" => &["baseline", "mean_tokens"],
        "ci_failed_prs" => &["github", "ci_failed_prs"],
        "rework_per_pr" => &["github", "rework_rounds_per_merged_pr"],
        _ => return None,
    })
}

fn number(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

pub(crate) fn record(args: impl Iterator<Item = OsString>) -> Result<(), String> {
    const USAGE: &str =
        "Usage: kaizen record --pr <n> --signal <key> [--baseline <number>] [--target <text>]";
    let mut args = args.peekable();
    if args.next_if(|arg| arg == "-h" || arg == "--help").is_some() {
        if args.peek().is_some() {
            return Err(USAGE.into());
        }
        println!("{USAGE}");
        return Ok(());
    }
    let (mut pr, mut signal, mut baseline, mut target) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let slot = match flag.to_str() {
            Some("--pr") if pr.is_none() => &mut pr,
            Some("--signal") if signal.is_none() => &mut signal,
            Some("--baseline") if baseline.is_none() => &mut baseline,
            Some("--target") if target.is_none() => &mut target,
            _ => return Err(USAGE.into()),
        };
        *slot = Some(
            args.next()
                .and_then(|arg| arg.into_string().ok())
                .ok_or(USAGE)?,
        );
    }
    let pr = pr
        .and_then(|pr| pr.parse::<NonZeroU64>().ok())
        .ok_or("--pr requires a positive pull request number")?;
    let signal = signal.ok_or(USAGE)?;
    let baseline = baseline
        .as_deref()
        .map(|value| number(value).ok_or("--baseline requires a finite number"))
        .transpose()?;
    let cwd = Path::new(".");
    if git::run(&["rev-parse", "--show-prefix"])? != "\n" {
        return Err("Run kaizen record from the checkout root.".into());
    }
    let known = check::valid_id(&signal)
        || stat_path(&signal).is_some()
        || evidence::rows(&optional(&cwd.join(ledger::PATH))?)?
            .iter()
            .any(|row| {
                row.verdict.starts_with("mined_") && mining::summary_key(row.summary) == signal
            });
    if !known {
        return Err(
            "--signal requires a rule ID, a recorded mined finding key, or a stats key".into(),
        );
    }
    let target = target.unwrap_or_else(|| format!("PR {pr}"));
    let evidence = Evidence::for_public_text(cwd)?;
    if !evidence.public_text(&target, 80) || !evidence.public_text(&signal, 120) {
        return Err("--target and --signal must be redacted public text".into());
    }
    append(
        cwd,
        Row {
            day: date::today()?,
            hash: format!("pr-{pr}"),
            operation: Operation::Manual,
            target,
            signal,
            status: Status::Open,
            baseline,
            result: None,
        },
    )?;
    Ok(())
}

pub(crate) fn hotfix(cwd: &Path, id: &str, change: &str) -> Result<String, String> {
    append(
        cwd,
        Row {
            day: date::today()?,
            hash: evidence::hash(cwd, change)?,
            operation: Operation::Hotfix,
            target: id.into(),
            signal: id.into(),
            status: Status::Open,
            baseline: None,
            result: None,
        },
    )
}

fn append(cwd: &Path, row: Row) -> Result<String, String> {
    let path = cwd.join(PATH);
    let parent = path.parent().ok_or("missing operation ledger directory")?;
    let io_error = |error| format!("{PATH}: {error}");
    fs::create_dir_all(parent).map_err(io_error)?;
    if !fs::symlink_metadata(parent).map_err(io_error)?.is_dir() {
        return Err(format!("invalid directory for {PATH}"));
    }
    // Lock the directory so replacing the ledger keeps concurrent writers serialized.
    let directory = File::open(parent).map_err(io_error)?;
    directory.lock().map_err(io_error)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("{PATH} must be a regular file"));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(io_error(error)),
        _ => {}
    }
    let mut operations = Operations::parse(&optional(&path)?, row.day)?;
    if operations
        .rows
        .iter()
        .any(|existing| existing.hash == row.hash)
    {
        return Err(format!("{} is already recorded in {PATH}", row.hash));
    }
    operations.rows.push(row);
    let contents = operations.render(true);
    let temporary = local::Scratch::new(parent).map_err(io_error)?;
    let file = temporary.0.join("operations.tsv");
    fs::write(&file, &contents)
        .and_then(|()| fs::rename(file, path))
        .map_err(io_error)?;
    Ok(contents)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Open,
    Observed,
    Met,
    NotMet,
    EvalWorse,
    Reverted,
}

impl Status {
    const ALL: [Self; 6] = [
        Self::Open,
        Self::Observed,
        Self::Met,
        Self::NotMet,
        Self::EvalWorse,
        Self::Reverted,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Observed => "open_observed",
            Self::Met => "met",
            Self::NotMet => "not_met",
            Self::EvalWorse => ledger::EVAL_WORSE,
            Self::Reverted => "reverted",
        }
    }

    fn open(self) -> bool {
        matches!(self, Self::Open | Self::Observed)
    }

    fn rejected(self) -> bool {
        matches!(self, Self::NotMet | Self::EvalWorse | Self::Reverted)
    }
}

struct Row {
    day: u64,
    hash: String,
    operation: Operation,
    target: String,
    signal: String,
    status: Status,
    baseline: Option<f64>,
    result: Option<f64>,
}

#[derive(Serialize)]
pub(super) struct Grade {
    hash: String,
    pub kind: &'static str,
    pub target: String,
    signal: String,
    #[serde(rename = "grade")]
    pub outcome: &'static str,
}

#[derive(Default)]
pub(super) struct Operations {
    rows: Vec<Row>,
    pub grades: Vec<Grade>,
}

impl Operations {
    pub fn parse(text: &str, today: u64) -> Result<Self, String> {
        let mut operations = Self::default();
        for (index, line) in text.lines().enumerate() {
            if line.is_empty() || matches!(line, HEADER | LEGACY_HEADER) {
                continue;
            }
            let invalid = || format!("invalid row {} in {PATH}", index + 1);
            let columns: Vec<_> = line.split('\t').collect();
            let &[day, hash, kind, target, signal, status, ref extra @ ..] = columns.as_slice()
            else {
                return Err(invalid());
            };
            let (source, baseline, result) = match extra {
                [] => ("retro", "", ""),
                [source, baseline, result] => (*source, *baseline, *result),
                _ => return Err(invalid()),
            };
            let day = date::parse_day(day)
                .filter(|&day| day <= today)
                .ok_or_else(invalid)?;
            let operation = match (source, kind) {
                ("retro", _) if evidence::valid_hash(hash) => {
                    let kind = Kind::ALL
                        .into_iter()
                        .find(|op| {
                            op.label() == kind && *op != Kind::Renew && valid_target(*op, target)
                        })
                        .ok_or_else(invalid)?;
                    Operation::Retro(kind)
                }
                ("hotfix", "change")
                    if evidence::valid_hash(hash)
                        && check::valid_id(target)
                        && target == signal =>
                {
                    Operation::Hotfix
                }
                ("manual", "change")
                    if hash
                        .strip_prefix("pr-")
                        .and_then(|pr| pr.parse::<NonZeroU64>().ok())
                        .is_some()
                        && model::one_line(target, 80) =>
                {
                    Operation::Manual
                }
                _ => return Err(invalid()),
            };
            let status = Status::ALL
                .into_iter()
                .find(|state| state.label() == status)
                .ok_or_else(invalid)?;
            if !(valid_signal(signal)
                || operation == Operation::Manual && stat_path(signal).is_some())
                || operations.rows.iter().any(|row| row.hash == hash)
            {
                return Err(invalid());
            }
            let measure = |text: &str| {
                if text.is_empty() {
                    Ok(None)
                } else {
                    number(text).map(Some).ok_or_else(invalid)
                }
            };
            operations.rows.push(Row {
                day,
                hash: hash.into(),
                operation,
                target: target.into(),
                signal: signal.into(),
                status,
                baseline: measure(baseline)?,
                result: measure(result)?,
            });
        }
        Ok(operations)
    }

    pub fn render(&self, exists: bool) -> String {
        if self.rows.is_empty() && !exists {
            return String::new();
        }
        let mut text = format!("{HEADER}\n");
        for row in &self.rows {
            let _ = write!(
                text,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                date::iso_date(row.day),
                row.hash,
                row.operation.kind(),
                row.target,
                row.signal,
                row.status.label(),
                row.operation.source(),
            );
            for value in [row.baseline, row.result] {
                text.push('\t');
                if let Some(value) = value {
                    let _ = write!(text, "{value}");
                }
            }
            text.push('\n');
        }
        text
    }

    pub fn add(
        &mut self,
        cwd: &Path,
        today: u64,
        proposal: &Proposal,
        status: Status,
    ) -> Result<String, String> {
        let signal = proposal
            .signal
            .as_deref()
            .ok_or("missing operation signal")?;
        let kind = proposal.op.label();
        let target = &proposal.id;
        let hash = evidence::hash(
            cwd,
            &json!([today, kind, target, signal, proposal.evidence]).to_string(),
        )?;
        self.rows.push(Row {
            day: today,
            hash: hash.clone(),
            operation: Operation::Retro(proposal.op),
            target: target.clone(),
            signal: signal.into(),
            status,
            baseline: None,
            result: None,
        });
        Ok(hash)
    }

    pub fn revert(
        &mut self,
        cwd: &Path,
        today: u64,
        judge: &rules::Judgment,
    ) -> Result<(), String> {
        if let Some(row) = self.rows.iter_mut().rev().find(|row| {
            row.target == judge.id
                && row.status != Status::EvalWorse
                && (row.operation == Operation::Hotfix
                    || row.operation == Operation::Retro(judge.kind))
        }) {
            if row.operation == Operation::Retro(judge.kind) {
                row.day = today;
            }
            row.status = Status::Reverted;
        } else {
            self.rows.push(Row {
                day: today,
                hash: evidence::hash(cwd, &judge.hash)?,
                operation: Operation::Retro(judge.kind),
                target: judge.id.clone(),
                signal: judge.id.clone(),
                status: Status::Reverted,
                baseline: None,
                result: None,
            });
        }
        Ok(())
    }

    pub fn prune(&mut self, today: u64) {
        self.rows.retain(|row| {
            !matches!(row.operation, Operation::Retro(_))
                || !row.status.rejected()
                || today - row.day <= REJECTION_DAYS
        });
    }

    pub fn rejected(&self) -> Vec<Value> {
        self.rows
            .iter()
            .filter(|row| row.status.rejected())
            .map(|row| {
                json!({
                    "date": date::iso_date(row.day), "kind": row.operation.kind(), "target": row.target,
                    "signal": row.signal, "status": row.status.label(),
                })
            })
            .collect()
    }

    pub fn validate(
        &self,
        proposal: &Proposal,
        dates: &BTreeMap<&str, u64>,
        evidence: &Evidence,
        findings: &BTreeMap<String, u64>,
    ) -> Result<(), String> {
        let id = &proposal.id;
        if proposal.op != Kind::Renew
            && !proposal.signal.as_deref().is_some_and(|signal| {
                (check::valid_id(signal) || (valid_signal(signal) && findings.contains_key(signal)))
                    && evidence.public_text(signal, 120)
            })
        {
            return Err(format!(
                "{id} requires a redacted finding key as its signal"
            ));
        }
        if matches!(proposal.op, Kind::Add | Kind::Reword)
            && !proposal
                .cheaper
                .as_ref()
                .is_some_and(|reasons| reasons.valid(evidence))
        {
            return Err(format!(
                "{id} requires a short redacted cheaper reason for remove, check, standard and project"
            ));
        }
        if self.rows.iter().any(|row| {
            row.status.rejected()
                && row.target == *id
                && row.operation == Operation::Retro(proposal.op)
                && !proposal
                    .evidence
                    .iter()
                    .any(|hash| dates.get(hash.as_str()).is_some_and(|&day| day > row.day))
        }) {
            return Err(format!(
                "{id} matches a rejected {kind} operation and needs newer evidence",
                kind = proposal.op.label()
            ));
        }
        Ok(())
    }

    pub fn grade(
        &mut self,
        cwd: &Path,
        state: &Path,
        base: &str,
        now: u64,
        findings: &BTreeMap<String, u64>,
        trend: &Value,
    ) -> Result<(), String> {
        let mut issues = None;
        for row in self.rows.iter_mut().filter(|row| row.status.open()) {
            if let Some(path) = stat_path(&row.signal) {
                if date::day_from_millis(now) - row.day >= GRADE_DAYS {
                    row.result = trend["weeks"]
                        .as_array()
                        .and_then(|weeks| weeks.last())
                        .and_then(|week| path.iter().try_fold(week, |value, key| value.get(*key)))
                        .and_then(Value::as_f64);
                    if let Some((baseline, result)) = row.baseline.zip(row.result) {
                        let improved = if row.signal == "baseline_pass_rate" {
                            result > baseline
                        } else {
                            result < baseline
                        };
                        row.status = if improved {
                            Status::Met
                        } else {
                            Status::NotMet
                        };
                    }
                }
                self.grades.push(grade(row));
                continue;
            }
            let (since, ready) = if matches!(row.operation, Operation::Retro(kind) if kind.issue())
            {
                if issues.is_none() {
                    issues = Some(publish::issue_receipts(state)?);
                }
                let Some(url) = issues.as_ref().and_then(|issues| issues.get(&row.hash)) else {
                    self.grades.push(grade(row));
                    continue;
                };
                issue_status(cwd, url)?
            } else {
                // An operation starts when its row first reaches the default branch.
                let timestamp = git_at(
                    cwd,
                    &[
                        "log",
                        "--first-parent",
                        "-1",
                        "--format=%ct",
                        &format!("-S\t{}\t", row.hash),
                        base,
                        "--",
                        PATH,
                    ],
                )?;
                let since = timestamp
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .and_then(|seconds| seconds.checked_mul(1000))
                    .ok_or("cannot find operation application timestamp")?;
                (
                    since,
                    now.saturating_sub(since) >= GRADE_DAYS * date::MILLIS_PER_DAY,
                )
            };
            let observed = row.status == Status::Observed
                || findings
                    .get(&row.signal)
                    .is_some_and(|&found| found > since);
            if ready {
                row.status = if observed {
                    Status::NotMet
                } else {
                    Status::Met
                };
                if observed && matches!(row.operation, Operation::Retro(_)) {
                    row.day = date::day_from_millis(now);
                }
            } else if observed {
                row.status = Status::Observed;
            }
            self.grades.push(grade(row));
        }
        Ok(())
    }
}

fn grade(row: &Row) -> Grade {
    Grade {
        hash: row.hash.clone(),
        kind: row.operation.kind(),
        target: row.target.clone(),
        signal: row.signal.clone(),
        outcome: if row.status.open() {
            "not_yet_gradable"
        } else {
            row.status.label()
        },
    }
}

pub(super) fn validate_target(proposal: &Proposal, evidence: &Evidence) -> Result<(), String> {
    if valid_target(proposal.op, &proposal.id) && evidence.public_text(&proposal.id, 80) {
        return Ok(());
    }
    Err(if proposal.op.issue() {
        "The target needs a redacted slug of letters, digits and hyphens, at most 80 characters"
    } else {
        "The target needs a valid rule ID"
    }
    .into())
}

fn valid_target(kind: Kind, target: &str) -> bool {
    if kind.issue() {
        !target.is_empty()
            && target.len() <= 80
            && target
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    } else {
        check::valid_id(target)
    }
}

fn valid_signal(signal: &str) -> bool {
    check::valid_id(signal) || (!signal.is_empty() && mining::summary_key(signal) == signal)
}

pub(super) fn observations(
    evidence: &Evidence,
    classified: &[Classification],
    rows: &[ledger::Row<'_>],
    mined: &[mining::Combined],
) -> BTreeMap<String, u64> {
    let mut findings = BTreeMap::new();
    let mut record = |key: String, stamp: u64| {
        let latest = findings.entry(key).or_insert(0);
        *latest = (*latest).max(stamp);
    };
    for row in rows.iter().filter(|row| row.is_tagged_event()) {
        // When the local event is unavailable, the day is the finest evidence available.
        let stamp = evidence
            .timestamps
            .get(row.hash)
            .copied()
            .unwrap_or_else(|| date::millis_at_day(row.day));
        record(row.rule.into(), stamp);
    }
    for entry in classified {
        let stamp = evidence.timestamps[&entry.hash];
        if let Some(id) = &entry.rule_id {
            record(id.clone(), stamp);
        }
        if evidence.public_text(&entry.summary, 120) {
            record(mining::summary_key(&entry.summary), stamp);
        }
    }
    for item in mined {
        for (key, &stamp) in &item.keys {
            record(key.clone(), stamp);
        }
    }
    findings
}

fn issue_status(cwd: &Path, url: &str) -> Result<(u64, bool), String> {
    let output = git::output(
        command("gh", cwd).args(["issue", "view", url, "--json", "createdAt,state"]),
        "read retro issue status",
    )?;
    let result: Value = serde_json::from_str(&output).map_err(|_| "invalid retro issue status")?;
    let since = result["createdAt"]
        .as_str()
        .and_then(date::parse_utc_time)
        .ok_or("invalid retro issue creation time")?;
    let closed = match result["state"].as_str() {
        Some("OPEN") => false,
        Some("CLOSED") => true,
        _ => return Err("invalid retro issue state".into()),
    };
    Ok((since, closed))
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_row_reports_its_file_line_number() {
        let text = format!("{}\n\ninvalid\n", super::HEADER);
        assert_eq!(
            super::Operations::parse(&text, u64::MAX).err().as_deref(),
            Some("invalid row 3 in retro/operations.tsv")
        );
    }

    // A row the parser rejects stops every retro and hotfix, so check the committed ledger in CI.
    #[test]
    fn committed_ledger_parses() {
        let text = include_str!("../../retro/operations.tsv");
        if let Err(error) = super::Operations::parse(text, u64::MAX) {
            panic!("{error}");
        }
    }
}
