use super::{
    command,
    evidence::{self, Evidence},
    mining,
    model::{Classification, Kind, Proposal},
    publish::{self, git_at},
    rules,
};
use crate::{check, date, git, ledger};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

pub(super) const PATH: &str = "retro/operations.tsv";
const HEADER: &str = "date\thash\tkind\ttarget\tsignal\tstatus";
const REJECTION_DAYS: u64 = 180;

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
    kind: Kind,
    target: String,
    signal: String,
    status: Status,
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
        for line in text
            .lines()
            .filter(|line| !line.is_empty() && *line != HEADER)
        {
            let invalid = || format!("invalid row in {PATH}");
            let [day, hash, kind, target, signal, status] =
                line.split('\t').collect::<Vec<_>>()[..]
            else {
                return Err(invalid());
            };
            let day = date::parse_day(day)
                .filter(|&day| day <= today)
                .ok_or_else(invalid)?;
            let kind = Kind::ALL
                .into_iter()
                .find(|op| op.label() == kind)
                .ok_or_else(invalid)?;
            let status = Status::ALL
                .into_iter()
                .find(|state| state.label() == status)
                .ok_or_else(invalid)?;
            if !evidence::valid_hash(hash)
                || !valid_target(kind, target)
                || !valid_signal(signal)
                || kind == Kind::Renew
                || operations.rows.iter().any(|row| row.hash == hash)
            {
                return Err(invalid());
            }
            if !status.rejected() || today - day <= REJECTION_DAYS {
                operations.rows.push(Row {
                    day,
                    hash: hash.into(),
                    kind,
                    target: target.into(),
                    signal: signal.into(),
                    status,
                });
            }
        }
        Ok(operations)
    }

    pub fn render(&self, exists: bool) -> String {
        if self.rows.is_empty() && !exists {
            return String::new();
        }
        let mut text = format!("{HEADER}\n");
        for row in &self.rows {
            let _ = writeln!(
                text,
                "{}\t{}\t{}\t{}\t{}\t{}",
                date::iso_date(row.day),
                row.hash,
                row.kind.label(),
                row.target,
                row.signal,
                row.status.label()
            );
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
            kind: proposal.op,
            target: target.clone(),
            signal: signal.into(),
            status,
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
            row.target == judge.id && row.kind == judge.kind && row.status != Status::EvalWorse
        }) {
            row.day = today;
            row.status = Status::Reverted;
        } else {
            self.rows.push(Row {
                day: today,
                hash: evidence::hash(cwd, &judge.hash)?,
                kind: judge.kind,
                target: judge.id.clone(),
                signal: judge.id.clone(),
                status: Status::Reverted,
            });
        }
        Ok(())
    }

    pub fn rejected(&self) -> Vec<Value> {
        self.rows
            .iter()
            .filter(|row| row.status.rejected())
            .map(|row| {
                json!({
                    "date": date::iso_date(row.day), "kind": row.kind.label(), "target": row.target,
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
        if !valid_target(proposal.op, id) || !evidence.public_text(id, 80) {
            return Err("editor used an invalid or repeated rule ID or operation target".into());
        }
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
                && row.kind == proposal.op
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
    ) -> Result<(), String> {
        let mut issues = None;
        for row in self.rows.iter_mut().filter(|row| row.status.open()) {
            let (since, ready) = if row.kind.issue() {
                if issues.is_none() {
                    issues = Some(publish::issue_receipts(state)?);
                }
                let Some(url) = issues.as_ref().and_then(|issues| issues.get(&row.hash)) else {
                    self.grades.push(grade(row, "not_yet_gradable"));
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
                        &format!("-S{}", row.hash),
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
                (since, now.saturating_sub(since) >= 7 * date::MILLIS_PER_DAY)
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
                self.grades.push(grade(row, row.status.label()));
                if observed {
                    row.day = date::day_from_millis(now);
                }
            } else {
                if observed {
                    row.status = Status::Observed;
                }
                self.grades.push(grade(row, "not_yet_gradable"));
            }
        }
        Ok(())
    }
}

fn grade(row: &Row, grade: &'static str) -> Grade {
    Grade {
        hash: row.hash.clone(),
        kind: row.kind.label(),
        target: row.target.clone(),
        signal: row.signal.clone(),
        outcome: grade,
    }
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
