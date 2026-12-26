use super::{
    Arm, Budget, BuiltScenario, Control, Credential, Harness, Options, Scenario, Scratch, Source,
    at, combine, fixture,
    history::{EvalRow, History, Kind, Side, benchmark_history},
    load, scenario_names,
};
use crate::{date, local};
use serde::Serialize;
use std::path::Path;

fn scenarios(checkout: &Path) -> Result<Vec<(String, Scenario)>, String> {
    let root = checkout.join("evals");
    let mut selected = Vec::new();
    for name in scenario_names(&root)? {
        let scenario = load(&root, &name, None)?;
        if scenario.baseline {
            selected.push((name, scenario));
        }
    }
    Ok(selected)
}

pub(crate) fn baseline_names(
    checkout: &Path,
    mut budget: Budget,
) -> Result<Option<Vec<String>>, String> {
    let selected = scenarios(checkout)?;
    Ok(selected
        .first()
        .is_none_or(|(_, scenario)| budget.permits(scenario))
        .then(|| selected.into_iter().map(|(name, _)| name).collect()))
}

const CONTROL_INTERVAL_DAYS: u64 = 28;

pub(super) fn standalone(checkout: &Path, options: &Options) -> Result<Option<bool>, String> {
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate eval history")?;
    let day = date::today()?;
    let mut control = matches!(options.control, Some(Control::NoKaizen));
    if matches!(options.control, Some(Control::Scheduled)) {
        let history = benchmark_history(&state, day)?;
        control = history
            .control
            .iter()
            .find(|row| row.valid > 0)
            .is_none_or(|row| day.saturating_sub(row.day()) >= CONTROL_INTERVAL_DAYS);
        let recorded = history
            .baselines
            .get(&date::monday(day))
            .is_some_and(|rows| rows.iter().any(|row| row.valid > 0));
        if !control && recorded {
            if options.json {
                println!("[]");
            } else {
                println!("Baseline already recorded this week.");
            }
            return Ok(Some(true));
        }
        renew_login(checkout)?;
    }
    let result = run_baseline(
        checkout,
        &state,
        day,
        options.runs.unwrap_or(1),
        &mut Budget(f64::INFINITY),
        control,
    )?;
    if result.rows.is_empty() {
        return Err("no baseline scenarios".into());
    }
    if options.json {
        let rows = result
            .rows
            .iter()
            .zip(result.errors)
            .map(|(row, errors)| ReportRow {
                row,
                passed: row.passed(),
                errors,
            })
            .collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string(&rows)
                .map_err(|error| format!("encode baseline report: {error}"))?
        );
    } else {
        for (row, errors) in result.rows.iter().zip(result.errors) {
            println!("{}", row.summary());
            for (index, error) in errors.into_iter().enumerate() {
                if let Some(error) = error {
                    eprintln!("{} run {}: {error}", row.label(), index + 1);
                }
            }
        }
    }
    Ok(result.outcome)
}

fn renew_login(checkout: &Path) -> Result<(), String> {
    let selected = scenarios(checkout)?;
    let Some((_, longest)) = selected
        .iter()
        .filter(|(_, scenario)| scenario.harness == Harness::Claude)
        .max_by_key(|(_, scenario)| scenario.timeout)
    else {
        return Ok(());
    };
    Credential::select(longest.harness)?.renew(checkout, longest)
}

#[derive(Serialize)]
struct ReportRow<'a> {
    #[serde(flatten)]
    row: &'a EvalRow,
    passed: Option<bool>,
    errors: Vec<Option<String>>,
}

pub(crate) struct BaselineResult {
    pub rows: Vec<EvalRow>,
    pub budget_stopped: bool,
    outcome: Option<bool>,
    errors: Vec<Vec<Option<String>>>,
}

pub(crate) fn run_baseline(
    checkout: &Path,
    state: &Path,
    day: u64,
    runs: usize,
    budget: &mut Budget,
    control: bool,
) -> Result<BaselineResult, String> {
    let mut result = BaselineResult {
        rows: Vec::new(),
        budget_stopped: false,
        outcome: Some(true),
        errors: Vec::new(),
    };
    let selected = scenarios(checkout)?;
    let Some((_, first)) = selected.first() else {
        return Ok(result);
    };
    if !budget.permits(first) {
        result.budget_stopped = true;
        return Ok(result);
    }
    let temp = std::env::temp_dir();
    let scratch = Scratch::new(&temp).map_err(|error| at(&temp, &error))?;
    let snapshot = scratch.0.join("candidate");
    fixture::candidate(checkout, &snapshot)?;
    let candidate = Source::snapshot(&snapshot);
    let sources = [Some(&candidate), None];
    let count = 1 + usize::from(control);
    let sources = &sources[..count];
    let root = checkout.join("evals");
    let mut built = Vec::with_capacity(selected.len());
    for (name, scenario) in &selected {
        built.push(BuiltScenario::new(
            name,
            scenario,
            &root.join(name),
            &scratch.0,
            count,
        )?);
    }
    let kind = if control {
        Kind::Control
    } else {
        Kind::Baseline
    };
    let history = History::new(checkout, state, day, kind)?;
    let execution = (|| {
        for ((name, scenario), first) in selected.iter().zip(built) {
            if !budget.permits(scenario) {
                result.budget_stopped = true;
                break;
            }
            let mut arms = [Arm::new(scenario), Arm::new(scenario)];
            let arms = &mut arms[..count];
            first.run(sources, checkout, budget, arms);
            let execution = (1..runs).try_for_each(|_| {
                let next = BuiltScenario::new(name, scenario, &root.join(name), &scratch.0, count)?;
                next.run(sources, checkout, budget, arms);
                Ok::<(), String>(())
            });
            for (side, arm) in [Side::Candidate, Side::Base].into_iter().zip(arms) {
                let passed = arm
                    .passed()
                    .map(|passed| passed && arm.errors.len() == runs);
                result.outcome = combine(result.outcome, passed, side == Side::Candidate);
                result.rows.push(history.row(name, side, None, arm));
                result.errors.push(std::mem::take(&mut arm.errors));
            }
            execution?;
        }
        Ok::<(), String>(())
    })();
    history.append(&result.rows)?;
    execution?;
    Ok(result)
}
