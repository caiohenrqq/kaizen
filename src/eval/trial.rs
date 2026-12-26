use super::{Arm, Role, Scenario, Source, at, history};
use crate::{check, hook::config::digest, install};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Tag {
    text: Option<String>,
    other_rules: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Stamp {
    pub timestamp: u64,
    pub harness: String,
    rules: BTreeMap<String, Tag>,
    skills: Skills,
    context: Option<String>,
    items: Vec<usize>,
    planted: Vec<bool>,
}

pub(super) fn stamp(
    scenario: &Scenario,
    source: &Source,
    arm: &Arm<'_>,
    timestamp: u64,
) -> Result<Stamp, String> {
    let contents = fs::read_to_string(&source.rules).map_err(|error| at(&source.rules, &error))?;
    let rules: BTreeMap<_, _> = contents
        .lines()
        .filter_map(|line| {
            let id = check::rule_id(line)?;
            Some((id, rule_text(line)?))
        })
        .collect();
    let tags = scenario
        .rules
        .iter()
        .map(|id| {
            let others: Vec<_> = rules.iter().filter(|(other, _)| **other != id).collect();
            (
                id.clone(),
                Tag {
                    text: rules.get(id.as_str()).map(digest),
                    other_rules: digest(others),
                },
            )
        })
        .collect();
    Ok(Stamp {
        timestamp,
        harness: scenario.harness.name().into(),
        rules: tags,
        skills: Skills::new(&skills_at(&source.skills)?, &scenario.skills),
        context: super::history::single(&arm.contexts),
        items: arm.items.iter().map(|item| item.passed).collect(),
        planted: scenario
            .items
            .iter()
            .map(|item| matches!(item.role, Role::Planted))
            .collect(),
    })
}

fn rule_text(line: &str) -> Option<&str> {
    check::rule_fields(line)?.nth(3).map(str::trim)
}

pub(crate) fn rule_hash(line: &str) -> Option<String> {
    rule_text(line).map(digest)
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
struct Skills {
    #[serde(default)]
    tags: Vec<String>,
    hash: String,
}

impl Skills {
    fn new(skills: &BTreeMap<String, String>, tags: &[String]) -> Self {
        let selected: Vec<_> = skills
            .iter()
            .filter(|(name, _)| tags.is_empty() || tags.contains(name))
            .collect();
        Self {
            tags: tags.to_vec(),
            hash: digest(selected),
        }
    }
}

fn skills_at(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut contents = BTreeMap::new();
    for name in install::local_skills(dir)? {
        let path = dir.join(&name).join("SKILL.md");
        let text = fs::read_to_string(&path).map_err(|error| at(&path, &error))?;
        contents.insert(
            name.into_string()
                .map_err(|_| format!("{}: invalid skill name", path.display()))?,
            digest(text),
        );
    }
    Ok(contents)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairOutcome {
    Win,
    Loss,
    NoDifference,
}

pub(crate) struct ResultPair {
    pub receipt: String,
    legacy_receipt: String,
    pub rule: String,
    pub text: Option<String>,
    pub previous: Option<String>,
    pub model: String,
    pub harness: String,
    pub timestamp: u64,
    pub outcome: PairOutcome,
    skills: Skills,
}

pub(crate) struct TrialHistory {
    pairs: Vec<ResultPair>,
    skills: BTreeMap<String, String>,
    pub models: BTreeMap<String, (u64, Vec<String>)>,
}

impl TrialHistory {
    pub fn read(state: &Path, cwd: &Path) -> Result<Self, String> {
        let mut result = Self {
            pairs: Vec::new(),
            skills: skills_at(&cwd.join(install::SKILLS))?,
            models: BTreeMap::new(),
        };
        let mut previous = None;
        history::read(state, |value| {
            if super::corrections::is_score(&value) || super::self_mistakes::is_score(&value) {
                previous = None;
                return Ok(());
            }
            let row: history::EvalRow = serde_json::from_value(value)
                .map_err(|error| format!("invalid stamped eval row: {error}"))?;
            if let (Some(harness), Some(timestamp), Some(model)) =
                (&row.harness, row.observed_at, &row.model)
            {
                let latest = result.models.entry(harness.clone()).or_default();
                if timestamp >= latest.0 {
                    *latest = (timestamp, vec![model.clone()]);
                }
            }
            if row.arm == history::Side::Candidate {
                previous = Some(row);
            } else if let Some(candidate) = previous.take()
                && candidate.scenario == row.scenario
                && candidate.base_ref == row.base_ref
                && candidate.harness == row.harness
            {
                result.pairs.extend(pairs(&candidate, &row));
            }
            Ok(())
        })?;
        Ok(result)
    }

    pub fn matching(
        &self,
        id: &str,
        text: Option<&str>,
        previous: Option<&str>,
    ) -> Vec<&ResultPair> {
        self.pairs
            .iter()
            .filter(|pair| {
                pair.rule == id
                    && pair.text.as_deref() == text
                    && pair.previous.as_deref() == previous
                    && self.current(pair)
            })
            .collect()
    }

    fn current(&self, pair: &ResultPair) -> bool {
        pair.skills == Skills::new(&self.skills, &pair.skills.tags)
            && self
                .models
                .get(&pair.harness)
                .is_none_or(|(_, models)| models.as_slice() == [pair.model.as_str()])
    }

    pub fn supports(&self, receipt: &str, text: Option<&str>) -> bool {
        let supports = |pair: &ResultPair| {
            pair.outcome == PairOutcome::Win && pair.text.as_deref() == text && self.current(pair)
        };
        // Neutral comparisons were absent when legacy receipts were resolved.
        let decisive = self
            .pairs
            .iter()
            .filter(|pair| pair.outcome != PairOutcome::NoDifference);
        if let Some(pair) = decisive.clone().find(|pair| pair.receipt == receipt) {
            return supports(pair);
        }
        // Old ledger entries predate harness-specific receipts.
        let mut legacy = decisive.filter(|pair| pair.legacy_receipt == receipt);
        legacy
            .next()
            .is_some_and(|pair| supports(pair) && legacy.all(|other| other.harness == pair.harness))
    }
}

fn pairs(candidate: &history::EvalRow, base: &history::EvalRow) -> Vec<ResultPair> {
    let (Some(c), Some(b), Some(model), Some(config), Some(base_config)) = (
        &candidate.trial,
        &base.trial,
        &candidate.model,
        &candidate.config_hash,
        &base.config_hash,
    ) else {
        return Vec::new();
    };
    if candidate.runs != base.runs
        || candidate.runs < 3
        || candidate.valid != candidate.runs
        || base.valid != base.runs
        || base.model.as_ref() != Some(model)
        || c.timestamp != b.timestamp
        || c.harness != b.harness
        || candidate
            .harness
            .as_ref()
            .is_some_and(|harness| harness != &c.harness)
        || base
            .harness
            .as_ref()
            .is_some_and(|harness| harness != &b.harness)
        || c.skills != b.skills
        || c.context.is_none()
        || c.context != b.context
        || config == base_config
        || c.planted != b.planted
        || c.items.len() != c.planted.len()
        || b.items.len() != b.planted.len()
    {
        return Vec::new();
    }
    let sweep = |a: &[usize], b: &[usize]| {
        a.iter().zip(b).all(|(a, b)| a >= b)
            && a.iter()
                .zip(b)
                .zip(&c.planted)
                .any(|((&a, &b), &planted)| planted && a == candidate.runs && b == 0)
    };
    let outcome = if sweep(&c.items, &b.items) {
        PairOutcome::Win
    } else if sweep(&b.items, &c.items) {
        PairOutcome::Loss
    } else {
        PairOutcome::NoDifference
    };
    c.rules
        .iter()
        .filter_map(|(id, c_tag)| {
            let b_tag = b.rules.get(id)?;
            if c_tag.text == b_tag.text || c_tag.other_rules != b_tag.other_rules {
                return None;
            }
            let identity = (
                &candidate.scenario,
                id,
                c.timestamp,
                config,
                base_config,
                model,
            );
            Some(ResultPair {
                receipt: format!("{} {}", c.harness, digest(identity)),
                legacy_receipt: digest(identity),
                rule: id.clone(),
                text: c_tag.text.clone(),
                previous: b_tag.text.clone(),
                harness: c.harness.clone(),
                model: model.clone(),
                timestamp: c.timestamp,
                outcome,
                skills: c.skills.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{PairOutcome, Skills, TrialHistory, history::EvalRow, pairs};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn row(side: &str, model: Option<&str>, passes: usize) -> EvalRow {
        let candidate = side == "candidate";
        serde_json::from_value(json!({
            "kind": "compare", "arm": side, "base_ref": "control", "date": "2027-03-04",
            "rules_commit": "commit", "scenario": "example", "runs": 3, "valid": 3,
            "passed_items": passes, "total_items": 3, "input_tokens": 0,
            "cached_input_tokens": 0, "output_tokens": 0, "cost_usd": 0.0, "seconds": 0.0,
            "model": model, "config_hash": side,
            "trial": {
                "timestamp": 123, "harness": "claude",
                "rules": {"CODE-001": {"text": if candidate { "candidate" } else { "base" }, "other_rules": "same"}},
                "skills": Skills::new(&BTreeMap::from([("relevant".into(), "v1".into())]), &["relevant".into()]),
                "items": [passes], "planted": [true], "context": "same-context"
            }
        })).unwrap()
    }

    #[test]
    fn accepts_a_complete_tagged_sweep_and_rejects_unstamped_or_mismatched_models() {
        let candidate = row("candidate", Some("old-model"), 3);
        let base = row("base", Some("old-model"), 0);
        let pairs = super::pairs(&candidate, &base);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].outcome, PairOutcome::Win);
        assert!(super::pairs(&candidate, &row("base", None, 0)).is_empty());
        assert!(super::pairs(&candidate, &row("base", Some("different-model"), 0)).is_empty());
        let partial = super::pairs(&row("candidate", Some("old-model"), 2), &base);
        assert_eq!(partial[0].outcome, PairOutcome::NoDifference);
        let reverse = super::pairs(
            &row("candidate", Some("old-model"), 0),
            &row("base", Some("old-model"), 3),
        );
        assert_eq!(reverse.len(), 1);
        assert_eq!(reverse[0].outcome, PairOutcome::Loss);
    }

    #[test]
    fn eval_keep_becomes_stale_for_model_rule_or_tagged_skill_changes() {
        let mut history = TrialHistory {
            pairs: pairs(
                &row("candidate", Some("old-model"), 3),
                &row("base", Some("old-model"), 0),
            ),
            skills: BTreeMap::from([("relevant".into(), "v1".into())]),
            models: BTreeMap::new(),
        };
        let receipt = history.pairs[0].receipt.clone();
        assert!(history.supports(&receipt, Some("candidate")));
        assert!(!history.supports(&receipt, Some("changed rule")));
        history
            .models
            .insert("claude".into(), (124, vec!["new-model".into()]));
        assert!(!history.supports(&receipt, Some("candidate")));
        history.models.clear();
        history.pairs[0].outcome = PairOutcome::NoDifference;
        assert!(!history.supports(&receipt, Some("candidate")));
        history.pairs[0].outcome = PairOutcome::Win;
        history.skills.insert("unrelated".into(), "v2".into());
        assert!(history.supports(&receipt, Some("candidate")));
        history.skills.insert("relevant".into(), "v2".into());
        assert!(!history.supports(&receipt, Some("candidate")));
    }

    #[test]
    fn mixed_harness_history_keeps_receipts_and_model_staleness_independent() {
        let state = crate::local::Scratch::new(&std::env::temp_dir()).unwrap();
        let mut rows = Vec::new();
        for harness in ["claude", "codex"] {
            for (side, passes) in [("candidate", 3), ("base", 0)] {
                let mut row = row(side, Some("shared-model"), passes);
                row.harness = Some(harness.into());
                row.observed_at = Some(123);
                row.trial.as_mut().unwrap().harness = harness.into();
                rows.push(row);
            }
        }
        assert!(pairs(&rows[0], &rows[3]).is_empty());
        let mut next = rows[2].clone();
        next.trial = None;
        next.observed_at = Some(124);
        next.model = Some("new-codex-model".into());
        super::history::append(&super::history::log(&state.0), &rows[..2]).unwrap();
        let mut history = TrialHistory::read(&state.0, &state.0).unwrap();
        history.skills.insert("relevant".into(), "v1".into());
        let legacy = &history.pairs[0].legacy_receipt;
        assert!(history.supports(legacy, Some("candidate")));

        super::history::append(&super::history::log(&state.0), &rows[2..]).unwrap();
        super::history::append(&super::history::log(&state.0), &[next]).unwrap();
        let mut history = TrialHistory::read(&state.0, &state.0).unwrap();
        history.skills.insert("relevant".into(), "v1".into());
        let [claude, codex] = history.pairs.as_slice() else {
            panic!("expected a pair for each harness");
        };
        assert_eq!((&*claude.harness, &*codex.harness), ("claude", "codex"));
        assert_ne!(claude.receipt, codex.receipt);
        assert!(history.supports(&claude.receipt, Some("candidate")));
        assert!(!history.supports(&codex.receipt, Some("candidate")));
        assert!(!history.supports(&claude.legacy_receipt, Some("candidate")));

        history.pairs[1].outcome = PairOutcome::NoDifference;
        assert!(history.supports(&history.pairs[0].legacy_receipt, Some("candidate")));
    }
}
