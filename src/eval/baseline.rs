use super::{
    Arm, Budget, BuiltScenario, Scenario, Scratch, Source, at, fixture,
    history::{EvalRow, History, Kind, Side},
    load, scenario_names,
};
use crate::{date, local};
use std::path::Path;

fn scenarios(checkout: &Path) -> Result<Vec<(String, Scenario)>, String> {
    let root = checkout.join("evals");
    let mut selected = Vec::new();
    for name in scenario_names(&root)? {
        let scenario = load(&root, &name)?;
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

pub(super) fn standalone(checkout: &Path, runs: usize, json: bool) -> Result<bool, String> {
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate eval history")?;
    let result = run_baseline(
        checkout,
        &state,
        date::today()?,
        runs,
        &mut Budget(f64::INFINITY),
    )?;
    if result.rows.is_empty() {
        return Err("no baseline scenarios".into());
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&result.rows).map_err(|error| error.to_string())?
        );
    } else {
        for row in result.rows {
            println!("{}", row.summary());
        }
    }
    Ok(result.passed)
}

pub(crate) struct BaselineResult {
    pub rows: Vec<EvalRow>,
    pub budget_stopped: bool,
    passed: bool,
}

pub(crate) fn run_baseline(
    checkout: &Path,
    state: &Path,
    day: u64,
    runs: usize,
    budget: &mut Budget,
) -> Result<BaselineResult, String> {
    let mut result = BaselineResult {
        rows: Vec::new(),
        budget_stopped: false,
        passed: true,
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
    let source = [Source::snapshot(&snapshot)];
    let root = checkout.join("evals");
    let mut built = Vec::with_capacity(selected.len());
    for (name, scenario) in &selected {
        built.push(BuiltScenario::new(
            name,
            scenario,
            &root.join(name),
            &scratch.0,
            1,
        )?);
    }
    let history = History::new(checkout, state, day, Kind::Baseline)?;
    let execution = (|| {
        for ((name, scenario), first) in selected.iter().zip(built) {
            if !budget.permits(scenario) {
                result.budget_stopped = true;
                break;
            }
            let mut arms = [Arm::new(scenario)];
            first.run(&source, checkout, budget, &mut arms);
            let execution = (1..runs).try_for_each(|_| {
                let next = BuiltScenario::new(name, scenario, &root.join(name), &scratch.0, 1)?;
                next.run(&source, checkout, budget, &mut arms);
                Ok::<(), String>(())
            });
            let [arm] = arms;
            result.passed &= arm.passed() && arm.errors.len() == runs;
            result
                .rows
                .push(history.row(name, Side::Candidate, None, &arm));
            execution?;
        }
        Ok::<(), String>(())
    })();
    history.append(&result.rows)?;
    execution?;
    Ok(result)
}
