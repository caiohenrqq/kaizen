use super::history;
use crate::{corrections, date, local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

const KIND: &str = "corrections";
const PASS: f64 = 0.8;

#[derive(Deserialize)]
struct Label {
    text: String,
    correction: bool,
}

#[derive(Serialize)]
struct Score {
    kind: &'static str,
    date: String,
    prompts: u32,
    true_positive: u32,
    false_positive: u32,
    false_negative: u32,
    precision: f64,
    recall: f64,
    cost_usd: f64,
    model: Option<String>,
    config_hash: String,
}

fn passes(precision: f64, recall: f64) -> bool {
    precision >= PASS && recall >= PASS
}

pub(super) fn is_score(row: &Value) -> bool {
    row["kind"] == KIND
}

pub(crate) fn qualified_corrections(state: &Path) -> Result<bool, String> {
    let mut consecutive = 0_u8;
    history::read(state, |row| {
        if is_score(&row) {
            let precision = row["precision"]
                .as_f64()
                .ok_or("missing correction precision")?;
            let recall = row["recall"].as_f64().ok_or("missing correction recall")?;
            consecutive = if passes(precision, recall) {
                consecutive.saturating_add(1)
            } else {
                0
            };
        }
        Ok(())
    })?;
    Ok(consecutive >= 2)
}

pub(super) fn run(cwd: &Path, runs: usize, json: bool) -> Result<bool, String> {
    let state =
        local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate correction labels")?;
    let path = state.join("labels/corrections.jsonl");
    let mut labels = Vec::new();
    if !local::read_lines(&path, false, |line| {
        let row: Label = serde_json::from_str(line)
            .map_err(|error| format!("invalid correction label ({:?})", error.classify()))?;
        if row.text.trim().is_empty() {
            return Err("empty correction label text".into());
        }
        labels.push(row);
        Ok(())
    })? {
        return Err(format!("missing correction labels at {}", path.display()));
    }
    if !labels.iter().any(|label| label.correction) || labels.iter().all(|label| label.correction) {
        return Err("correction labels need both positive and negative examples".into());
    }
    let prompts = u32::try_from(labels.len()).map_err(|_| "too many correction labels")?;
    let day = date::iso_date(date::today()?);
    let log = history::log(&state);
    let mut passed = true;
    for run in 1..=runs {
        let response =
            corrections::classify(cwd, labels.iter().map(|label| label.text.as_str()), false)?;
        let cost_usd = response
            .cost_usd
            .ok_or("Claude Sonnet returned no correction classifier cost")?;
        let (mut tp, mut fp, mut fn_) = (0, 0, 0);
        for (label, predicted) in labels.iter().zip(response.predictions) {
            match (label.correction, predicted) {
                (true, true) => tp += 1,
                (false, true) => fp += 1,
                (true, false) => fn_ += 1,
                (false, false) => {}
            }
        }
        let precision = f64::from(tp) / f64::from((tp + fp).max(1));
        let recall = f64::from(tp) / f64::from(tp + fn_);
        let score = Score {
            kind: KIND,
            date: day.clone(),
            prompts,
            true_positive: tp,
            false_positive: fp,
            false_negative: fn_,
            precision,
            recall,
            cost_usd,
            model: response.model,
            config_hash: response.config_hash,
        };
        history::append(&log, std::slice::from_ref(&score))?;
        passed &= passes(precision, recall);
        if json {
            let row = serde_json::to_string(&score)
                .map_err(|error| format!("encode correction score: {error}"))?;
            println!("{row}");
        } else {
            println!(
                "Run {run}  Precision {precision:.3}  Recall {recall:.3}  Cost ${cost_usd:.4}"
            );
        }
    }
    Ok(passed)
}
