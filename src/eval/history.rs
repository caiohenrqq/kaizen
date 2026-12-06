use super::{Arm, ItemReport, Pair, Scenario, Source, arm_verdict, at, fixture, trial, valid_name};
use crate::{date, local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const LOG: &str = "evals.jsonl";

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Baseline,
    Control,
    Compare,
    Gate,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Side {
    Candidate,
    Base,
}

pub(super) struct History {
    path: PathBuf,
    date: String,
    rules_commit: String,
    kind: Kind,
    timestamp: u64,
}

impl History {
    pub(super) fn new(checkout: &Path, state: &Path, day: u64, kind: Kind) -> Result<Self, String> {
        let rules_commit = fixture::git_at(checkout, &["rev-parse", "--verify", "HEAD"])?;
        local::create_state(state).map_err(|error| at(state, &error))?;
        let path = log(state);
        drop(local::lock_log(&path).map_err(|error| at(&path, &error))?);
        Ok(Self {
            path,
            date: date::iso_date(day),
            rules_commit: rules_commit.trim().into(),
            kind,
            timestamp: u64::try_from(date::since_epoch()?.as_millis())
                .map_err(|_| "eval timestamp overflow")?,
        })
    }

    pub(super) fn local(checkout: &Path, kind: Kind) -> Result<Self, String> {
        let state =
            local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate eval history")?;
        Self::new(checkout, &state, date::today()?, kind)
    }

    pub(super) fn row(
        &self,
        scenario: &str,
        side: Side,
        base_ref: Option<&str>,
        arm: &Arm<'_>,
    ) -> EvalRow {
        let runs = arm.errors.len();
        let valid = runs - arm.invalid();
        let tokens = arm.tokens.unwrap_or_default();
        let mut failed_check_counts = BTreeMap::new();
        for check in arm.items.iter().flat_map(ItemReport::failed_checks) {
            *failed_check_counts.entry(check.clone()).or_default() += 1;
        }
        EvalRow {
            kind: self.kind,
            trial: None,
            harness: arm.harness.map(|harness| harness.name().into()),
            observed_at: Some(self.timestamp),
            model: single(&arm.models),
            config_hash: single(&arm.configs),
            arm: side,
            base_ref: base_ref.map(str::to_owned),
            date: self.date.clone(),
            rules_commit: self.rules_commit.clone(),
            scenario: scenario.into(),
            runs,
            valid,
            passed_items: arm.items.iter().map(|item| item.passed).sum(),
            total_items: valid * arm.items.len(),
            failed_check_counts,
            input_tokens: tokens.input,
            cached_input_tokens: tokens.cached_input,
            output_tokens: tokens.output,
            cost_usd: arm.cost_usd.unwrap_or_default(),
            seconds: arm.elapsed.as_secs_f64(),
        }
    }

    pub(super) fn append_pair(
        &self,
        scenario: &str,
        base_ref: Option<&str>,
        definition: &Scenario,
        sources: &[Source; 2],
        pair: &Pair<'_>,
    ) -> Result<(), String> {
        let [candidate, base] = &pair.0;
        if candidate.errors.is_empty() && base.errors.is_empty() {
            return Ok(());
        }
        let base_ref = Some(base_ref.unwrap_or(&self.rules_commit));
        let mut rows = [
            self.row(scenario, Side::Candidate, base_ref, candidate),
            self.row(scenario, Side::Base, base_ref, base),
        ];
        let timestamp = u64::try_from(date::since_epoch()?.as_millis())
            .map_err(|_| "eval timestamp overflow")?;
        if !definition.rules.is_empty() {
            for ((row, source), arm) in rows.iter_mut().zip(sources).zip(&pair.0) {
                row.trial = Some(trial::stamp(definition, source, arm, timestamp)?);
            }
        }
        self.append(&rows)
    }

    pub(super) fn append(&self, rows: &[EvalRow]) -> Result<(), String> {
        append(&self.path, rows)
    }
}

pub(super) fn append(path: &Path, rows: &[impl Serialize]) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut batch, row)
            .map_err(|error| format!("encode eval history row: {error}"))?;
        batch.push(b'\n');
    }
    local::lock_log(path)
        .and_then(|mut file| file.write_all(&batch))
        .map_err(|error| at(path, &error))
}

pub(super) fn log(state: &Path) -> PathBuf {
    state.join(LOG)
}

pub(super) fn read(
    state: &Path,
    mut observe: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    local::read_lines(&log(state), true, |line| {
        let row = serde_json::from_str(line)
            .map_err(|error| format!("invalid eval history JSON ({:?})", error.classify()))?;
        observe(row)
    })?;
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct EvalRow {
    pub(super) trial: Option<trial::Stamp>,
    pub(super) harness: Option<String>,
    pub(super) observed_at: Option<u64>,
    pub(super) model: Option<String>,
    pub(super) config_hash: Option<String>,
    kind: Kind,
    pub(super) arm: Side,
    pub(super) base_ref: Option<String>,
    pub date: String,
    rules_commit: String,
    pub scenario: String,
    pub runs: usize,
    pub(super) valid: usize,
    pub passed_items: usize,
    pub total_items: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    failed_check_counts: BTreeMap<String, usize>,
    pub input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    pub cost_usd: f64,
    seconds: f64,
}

impl EvalRow {
    pub(super) fn day(&self) -> u64 {
        date::parse_day(&self.date).unwrap_or_default()
    }

    pub(crate) fn is_candidate(&self) -> bool {
        self.arm == Side::Candidate
    }

    pub(crate) fn passed(&self) -> Option<bool> {
        (self.valid > 0).then_some(self.fully_valid() && self.passed_items == self.total_items)
    }

    pub(crate) fn fully_valid(&self) -> bool {
        self.valid > 0 && self.valid == self.runs
    }

    pub(super) fn label(&self) -> String {
        if self.kind == Kind::Control {
            let arm = if self.is_candidate() {
                "kaizen"
            } else {
                "none"
            };
            format!("{} ({arm})", self.scenario)
        } else {
            self.scenario.clone()
        }
    }

    pub(crate) fn tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub(crate) fn pass_dropped(&self, previous: &Self) -> bool {
        self.total_items > 0
            && previous.total_items > 0
            && (self.passed_items as u128) * (previous.total_items as u128)
                < (previous.passed_items as u128) * (self.total_items as u128)
    }

    pub(crate) fn tokens_rose(&self, previous: &Self) -> bool {
        let previous = u128::from(previous.tokens());
        previous > 0 && u128::from(self.tokens()) * 10 > previous * 13
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "{} {} ({}/{} items, {}/{} valid runs, {} tokens, ${:.4}, {:.1}s)",
            self.label(),
            arm_verdict(self.passed()),
            self.passed_items,
            self.total_items,
            self.valid,
            self.runs,
            self.tokens(),
            self.cost_usd,
            self.seconds,
        )
    }
}

#[derive(Default)]
pub(crate) struct Benchmarks {
    pub baselines: BTreeMap<u64, Vec<EvalRow>>,
    pub control: Vec<EvalRow>,
}

pub(crate) fn benchmark_history(state: &Path, through: u64) -> Result<Benchmarks, String> {
    let mut result = Benchmarks::default();
    read(state, |value| {
        if super::corrections::is_score(&value) || super::self_mistakes::is_score(&value) {
            return Ok(());
        }
        let row: EvalRow = serde_json::from_value(value)
            .map_err(|error| format!("invalid eval history JSON ({:?})", error.classify()))?;
        if !matches!(row.kind, Kind::Baseline | Kind::Control) {
            return Ok(());
        }
        let day = date::parse_day(&row.date).ok_or("invalid benchmark date")?;
        if (row.kind == Kind::Baseline && !row.is_candidate())
            || row.base_ref.is_some()
            || !valid_name(&row.scenario)
            || row.runs == 0
            || row.valid > row.runs
            || row.passed_items > row.total_items
        {
            return Err("invalid benchmark row".into());
        }
        if day > through {
            return Ok(());
        }
        // Each invocation appends its name-ordered rows under one lock.
        let starts_batch = |previous: &EvalRow| {
            row.date != previous.date
                || row.rules_commit != previous.rules_commit
                || row.observed_at != previous.observed_at
                || row.kind != previous.kind
                || row.scenario <= previous.scenario
        };
        if row.is_candidate() {
            let latest = result.baselines.entry(date::monday(day)).or_default();
            if latest.last().is_some_and(&starts_batch) {
                latest.clear();
            }
            latest.push(row.clone());
        }
        if row.kind == Kind::Control {
            if row.is_candidate() && result.control.last().is_some_and(starts_batch) {
                result.control.clear();
            }
            result.control.push(row);
        }
        Ok(())
    })?;
    Ok(result)
}

pub(super) fn single(values: &std::collections::BTreeSet<String>) -> Option<String> {
    (values.len() == 1)
        .then(|| values.first())
        .flatten()
        .filter(|value| !value.is_empty())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::EvalRow;

    #[test]
    fn loads_old_rows_without_failed_check_counts() {
        let row: EvalRow = serde_json::from_str(
            r#"{"kind":"baseline","arm":"candidate","date":"2027-03-04","rules_commit":"commit",
                "scenario":"example","runs":1,"valid":1,"passed_items":0,"total_items":1,
                "input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"cost_usd":0,"seconds":1}"#,
        )
        .unwrap();
        assert!(row.failed_check_counts.is_empty());
        assert_eq!(row.passed(), Some(false));
    }
}
