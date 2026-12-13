use super::{
    Budget, BuiltScenario, History, Kind, Pair, Scenario, Scratch, Source, at, fixture, load,
    scenario_names,
};
use std::path::{Path, PathBuf};
use std::{fmt::Write as _, fs};

pub(crate) struct Gate<'a> {
    checkout: &'a Path,
    root: PathBuf,
    scenarios: Vec<(String, Scenario)>,
    scratch: Scratch,
    sources: [Source; 2],
    history: History,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub counts: String,
    pub worse: Option<String>,
    pub budget_stopped: bool,
    pub inconclusive: bool,
}

impl<'a> Gate<'a> {
    pub(crate) fn new(
        checkout: &'a Path,
        current: &str,
        ids: &[&str],
    ) -> Result<Option<Self>, String> {
        if ids.is_empty() {
            return Ok(None);
        }
        let root = checkout.join("evals");
        let mut scenarios = Vec::new();
        for name in scenario_names(&root)? {
            let scenario = load(&root, &name, None)?;
            if ids.iter().any(|id| tagged(&scenario, id)) {
                scenarios.push((name, scenario));
            }
        }
        if scenarios.is_empty() {
            return Ok(None);
        }
        let temp = std::env::temp_dir();
        let scratch = Scratch::new(&temp).map_err(|error| at(&temp, &error))?;
        let skills = scratch.0.join(crate::install::SKILLS);
        fixture::skills(checkout, &skills)?;
        let [candidate, base] = ["candidate.md", "base.md"].map(|file| Source {
            rules: scratch.0.join(file),
            skills: skills.clone(),
        });
        write_rules(&base.rules, current)?;
        Ok(Some(Self {
            checkout,
            root,
            scenarios,
            scratch,
            sources: [candidate, base],
            history: History::local(checkout, Kind::Gate)?,
        }))
    }

    pub(crate) fn compare(
        &self,
        id: &str,
        candidate: &str,
        budget: &mut Budget,
    ) -> Result<Outcome, String> {
        let mut outcome = Outcome::default();
        write_rules(&self.sources[0].rules, candidate)?;
        for (name, scenario) in &self.scenarios {
            if !tagged(scenario, id) {
                continue;
            }
            let (pair, complete) = self.compare_scenario(name, scenario, budget)?;
            pair.describe(name, &mut outcome.counts);
            let invalid = pair.has_invalid();
            outcome.inconclusive |= invalid;
            if complete
                && !invalid
                && outcome.worse.is_none()
                && let Some((item, _)) = pair
                    .items()
                    .find(|(candidate, base)| candidate.passed < base.passed)
            {
                outcome.worse = Some(format!("Scenario {name}, item {:?} regressed.", item.id));
            }
            if !complete {
                outcome.budget_stopped = true;
                break;
            }
        }
        Ok(outcome)
    }

    fn compare_scenario<'s>(
        &self,
        name: &str,
        scenario: &'s Scenario,
        budget: &mut Budget,
    ) -> Result<(Pair<'s>, bool), String> {
        let mut pair = Pair::new(scenario);
        let path = self.root.join(name);
        let execution = (|| {
            for requested in 1..=3 {
                if budget.permits(scenario) {
                    let built = BuiltScenario::new(name, scenario, &path, &self.scratch.0, 2)?;
                    built.run(
                        &self.sources.each_ref().map(Some),
                        self.checkout,
                        budget,
                        &mut pair.0,
                    );
                }
                if pair.0[1].errors.len() < requested {
                    return Ok(false);
                }
                if requested == 1
                    && !pair.has_invalid()
                    && pair
                        .items()
                        .all(|(candidate, base)| candidate.passed == base.passed)
                {
                    break;
                }
            }
            Ok::<_, String>(true)
        })();
        self.history
            .append_pair(name, None, scenario, &self.sources, &pair)?;
        Ok((pair, execution?))
    }
}

impl Pair<'_> {
    fn has_invalid(&self) -> bool {
        self.0.iter().any(|arm| arm.invalid() > 0)
    }

    fn items(&self) -> impl Iterator<Item = (&super::ItemReport<'_>, &super::ItemReport<'_>)> {
        let [candidate, base] = &self.0;
        candidate.items.iter().zip(&base.items)
    }

    fn describe(&self, name: &str, counts: &mut String) {
        let [candidate, base] = &self.0;
        let candidate_invalid = candidate.invalid();
        let base_invalid = base.invalid();
        let candidate_valid = candidate.errors.len() - candidate_invalid;
        let base_valid = base.errors.len() - base_invalid;
        // Write to a String, which has no formatting I/O errors.
        if !candidate.errors.is_empty() {
            for (item, control) in self.items() {
                let _ = write!(
                    counts,
                    " {name}/{:?} candidate {}/{candidate_valid} base {}/{base_valid}.",
                    item.id, item.passed, control.passed,
                );
            }
        }
        if candidate_invalid + base_invalid > 0 {
            let _ = write!(
                counts,
                " {name} invalid runs candidate {candidate_invalid} base {base_invalid}."
            );
        }
    }
}

fn tagged(scenario: &Scenario, id: &str) -> bool {
    scenario.rules.iter().any(|tag| tag == id)
}

fn write_rules(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|error| at(path, &error))
}
