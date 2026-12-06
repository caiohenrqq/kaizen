use super::history;
use crate::{date, local, self_mistakes};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

const KIND: &str = "self_mistakes";

#[derive(Deserialize)]
struct Label {
    text: String,
    self_mistake: bool,
    #[serde(default)]
    critical_negative: bool,
}

#[derive(Serialize)]
struct Score<'a> {
    kind: &'static str,
    date: &'a str,
    classifier_version: &'a str,
    true_positive: u32,
    false_positive: u32,
    false_negative: u32,
    critical_false_positive: u32,
    precision: f64,
    recall: f64,
    cost_usd: f64,
    passed: bool,
}

pub(super) fn is_score(row: &Value) -> bool {
    row["kind"] == KIND
}

pub(crate) fn qualified(state: &Path) -> Result<bool, String> {
    let version = self_mistakes::version();
    let mut consecutive = 0_u8;
    history::read(state, |row| {
        if is_score(&row) && row["classifier_version"] == version {
            let passed = row["passed"]
                .as_bool()
                .ok_or("invalid self-mistake score")?;
            consecutive = if passed {
                consecutive.saturating_add(1)
            } else {
                0
            };
        }
        Ok(())
    })?;
    Ok(consecutive >= 2)
}

pub(super) fn run(cwd: &Path, runs: usize, mut budget: f64, json: bool) -> Result<bool, String> {
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate eval history")?;
    let labels: Vec<Label> = include_str!("../../evals/self-mistakes.jsonl")
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|error| format!("invalid self-mistake fixture ({:?})", error.classify()))?;
    let prepared: Vec<_> = labels
        .iter()
        .map(|label| self_mistakes::prepare(&label.text))
        .collect::<Option<_>>()
        .ok_or("empty self-mistake fixture reply")?;
    let texts: Vec<_> = prepared.iter().map(String::as_str).collect();
    local::create_state(&state).map_err(|error| format!("cannot create eval state: {error}"))?;
    let date = date::iso_date(date::today()?);
    let version = self_mistakes::version();
    let mut all_passed = true;
    for run in 1..=runs {
        if budget <= 0.0 {
            return Err("self-mistake eval budget exhausted".into());
        }
        let reply = self_mistakes::classify(cwd, &texts, budget, false)?;
        let invalid = |message| format!("{message} (classifier cost ${:.4})", reply.cost);
        let items = reply.items.map_err(invalid)?;
        budget -= reply.cost;
        let (mut tp, mut fp, mut missed, mut critical) = (0, 0, 0, 0);
        for (label, item) in labels.iter().zip(items) {
            let summary = item.map_err(invalid)?;
            match (label.self_mistake, summary.is_some()) {
                (true, true) => tp += 1,
                (true, false) => missed += 1,
                (false, true) => {
                    fp += 1;
                    critical += u32::from(label.critical_negative);
                }
                (false, false) => {}
            }
        }
        let precision = f64::from(tp) / f64::from((tp + fp).max(1));
        let recall = f64::from(tp) / f64::from((tp + missed).max(1));
        let passed = precision >= 0.90 && recall >= 0.80 && critical == 0;
        let score = Score {
            kind: KIND,
            date: &date,
            classifier_version: &version,
            true_positive: tp,
            false_positive: fp,
            false_negative: missed,
            critical_false_positive: critical,
            precision,
            recall,
            cost_usd: reply.cost,
            passed,
        };
        history::append(&history::log(&state), std::slice::from_ref(&score))?;
        all_passed &= passed;
        if json {
            println!(
                "{}",
                serde_json::to_string(&score)
                    .map_err(|error| format!("cannot encode self-mistake score: {error}"))?
            );
        } else {
            println!(
                "Run {run}  Precision {precision:.3}  Recall {recall:.3}  False positives {fp} ({critical} critical)  Cost ${:.4}",
                reply.cost
            );
        }
    }
    Ok(all_passed)
}
