use super::{Checkout, Summary, optional, private_write};
use crate::{
    date,
    eval::{self, Budget},
};
use std::path::Path;

const BUDGET_SKIP: &str =
    "- Baseline skipped remaining scenarios because the eval budget was exhausted.";
const ALREADY_RUN: &str = "- Retro baseline already scheduled this week.";
const RECEIPT: &str = "baseline-retro-week";

pub(super) fn preview(
    cwd: &Path,
    state: &Path,
    today: u64,
    remaining: f64,
    summary: &mut Summary,
) -> Result<(), String> {
    let budget = Budget::remaining_retro(remaining)?;
    match eval::baseline_names(cwd, budget)? {
        None => summary.local.push(BUDGET_SKIP.into()),
        Some(names) if !names.is_empty() => {
            if optional(&state.join(RECEIPT))? == date::iso_week(today) {
                summary.local.push(ALREADY_RUN.into());
            } else {
                summary.local.push(format!(
                    "- Would run the baseline once for {} with ${remaining:.4} left in the eval budget.",
                    names.join(", ")
                ));
            }
        }
        Some(_) => {}
    }
    Ok(())
}

pub(super) fn after_publish(checkout: &mut Checkout<'_>, state: &Path, summary: &mut Summary) {
    if let Err(error) = record(checkout, state, summary) {
        summary
            .local
            .push(format!("- Baseline could not finish. {error}"));
    }
}

fn record(checkout: &mut Checkout<'_>, state: &Path, summary: &mut Summary) -> Result<(), String> {
    let Some(remaining) = checkout.claim_baseline()? else {
        return Ok(());
    };
    let mut budget = Budget::remaining_retro(remaining)?;
    if budget.remaining() == 0.0 {
        summary.local.push(BUDGET_SKIP.into());
        return Ok(());
    }
    let today = date::today()?;
    let week = date::iso_week(today);
    let receipt = state.join(RECEIPT);
    if optional(&receipt)? == week {
        summary.local.push(ALREADY_RUN.into());
        return Ok(());
    }
    checkout.checkout_release()?;
    let Some(names) = eval::baseline_names(&checkout.path, Budget::remaining_retro(remaining)?)?
    else {
        summary.local.push(BUDGET_SKIP.into());
        return Ok(());
    };
    if names.is_empty() {
        return Ok(());
    }
    let history = eval::benchmark_history(state, today)?.baselines;
    let previous = history.get(&date::monday(today).saturating_sub(7));
    // The retro lock serializes this receipt across publish journals for different weeks.
    private_write(&receipt, &week)?;
    let result = eval::run_baseline(&checkout.path, state, today, 1, &mut budget, false)?;
    for row in result.rows {
        let mut line = format!("- Baseline {}.", row.summary());
        if let Some(previous) =
            previous.and_then(|rows| rows.iter().find(|old| old.scenario == row.scenario))
        {
            if row.pass_dropped(previous) {
                line.push_str(" Pass rate dropped.");
            }
            if row.tokens_rose(previous) {
                line.push_str(" Total tokens rose more than 30%.");
            }
        }
        summary.local.push(line);
    }
    if result.budget_stopped {
        summary.local.push(BUDGET_SKIP.into());
    }
    Ok(())
}
