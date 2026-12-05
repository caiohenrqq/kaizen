use super::evidence::Event;
use super::model;
use serde_json::{Value, json};
use std::{collections::BTreeMap, ops::Range, path::Path};

pub(super) const LOOKS: [u64; 3] = [14, 28, 42];
pub(super) const ALPHA: f64 = 0.05 / 3.0;

#[derive(Default)]
pub(super) struct Production {
    starts: BTreeMap<(String, u64), Started>,
    sessions: Vec<Session>,
    pub events: BTreeMap<String, Friction>,
    pub models: BTreeMap<String, (u64, Vec<String>)>,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    repo: String,
    version: String,
    rules: String,
    config: String,
    context: String,
}

impl Stamp {
    fn read(event: &Value) -> Option<Self> {
        let text = |key: &str| {
            event[key]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        text("rules_commit")?;
        Some(Self {
            repo: text("repo_key")?,
            version: text("harness_version")?,
            rules: text("rules_hash")?,
            config: text("config_hash")?,
            context: text("context_hash")?,
        })
    }
}

struct Started {
    stamp: Stamp,
    harness: String,
}

struct Session {
    id: String,
    start: u64,
    end: u64,
    stamp: Stamp,
    harness: String,
    models: Vec<String>,
    loaded_skills: Option<String>,
}

pub(super) struct Friction {
    pub timestamp: u64,
    pub session: String,
    pub event: Event,
}

pub(super) fn session_key(event: &Value) -> Option<String> {
    let harness = event["harness"].as_str()?;
    let id = event["session_id"]
        .as_str()
        .filter(|id| crate::hook::valid_session_id(id))?;
    Some(format!("{harness}:{id}"))
}

impl Production {
    pub fn observe(&mut self, event: &Value, timestamp: u64, earliest: u64) {
        let Some(id) = session_key(event) else { return };
        let Some(harness) = event["harness"].as_str() else {
            return;
        };
        if event["signal"] == "session_start" && event["resumed"] != true && timestamp >= earliest {
            if let Some(stamp) = Stamp::read(event) {
                self.starts.insert(
                    (id, timestamp),
                    Started {
                        stamp,
                        harness: harness.into(),
                    },
                );
            }
        } else if event["signal"] == "session_end" {
            let mut models: Vec<_> = event["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|model| !model.is_empty())
                .map(str::to_owned)
                .collect();
            models.sort_unstable();
            models.dedup();
            if models.is_empty() {
                return;
            }
            let latest = self.models.entry(harness.into()).or_default();
            if timestamp >= latest.0 {
                *latest = (timestamp, models.clone());
            }
            let Some(start) = event["start_timestamp"].as_u64() else {
                return;
            };
            let Some(open) = self.starts.remove(&(id.clone(), start)) else {
                return;
            };
            if timestamp >= start
                && event["mixed"] == false
                && Stamp::read(event).as_ref() == Some(&open.stamp)
            {
                self.sessions.push(Session {
                    id,
                    start,
                    end: timestamp,
                    stamp: open.stamp,
                    harness: open.harness,
                    models,
                    loaded_skills: event["loaded_skills_hash"].as_str().map(str::to_owned),
                });
            }
        }
    }

    fn matched(&self, windows: &[Range<u64>; 2], rules: [&str; 2]) -> [Vec<&Session>; 2] {
        let mut groups = BTreeMap::<_, [Vec<&Session>; 2]>::new();
        for session in &self.sessions {
            let Some(side) = windows.iter().enumerate().position(|(side, range)| {
                range.contains(&session.start)
                    && session.end < range.end
                    && session.stamp.rules == rules[side]
            }) else {
                continue;
            };
            let stamp = &session.stamp;
            groups
                .entry((
                    &stamp.repo,
                    &session.harness,
                    &stamp.version,
                    &stamp.context,
                    &session.models,
                    &session.loaded_skills,
                ))
                .or_default()[side]
                .push(session);
        }
        let mut selection = [Vec::new(), Vec::new()];
        for mut group in groups.into_values() {
            // Balance each stratum before pooling so the common null exposure ratio is 1.
            let pairs = group[0].len().min(group[1].len());
            for (selected, candidates) in selection.iter_mut().zip(&mut group) {
                candidates.sort_unstable_by_key(|session| (session.start, &session.id));
                selected.extend(candidates.iter().take(pairs).copied());
            }
        }
        selection
    }

    pub fn measure(
        &self,
        cwd: &Path,
        rule: &str,
        windows: &[Range<u64>; 2],
        hashes: [&str; 2],
    ) -> Result<[Counts; 2], String> {
        let sessions = self.matched(windows, hashes);
        let mut events = BTreeMap::new();
        for (side, sessions) in sessions.iter().enumerate() {
            for (hash, friction) in &self.events {
                if let Some(session) = sessions.iter().find(|session| {
                    session.id == friction.session
                        && (session.start..=session.end).contains(&friction.timestamp)
                }) {
                    events.insert(
                        hash.as_str(),
                        (side, (session.id.as_str(), session.start), &friction.event),
                    );
                }
            }
        }
        let question: Vec<_> = events.iter().map(|(id, (_, _, event))| {
            json!({"id": id, "signal": event.signal, "snippet": event.snippet})
        }).collect();
        let mut with_friction = [
            std::collections::BTreeSet::new(),
            std::collections::BTreeSet::new(),
        ];
        let mut counts = sessions.map(|sessions| Counts {
            sessions: sessions.len(),
            ..Counts::default()
        });
        for id in model::trial_friction(cwd, rule, &question)? {
            let (side, session, _) = events
                .remove(id.as_str())
                .ok_or("unknown or duplicate checkpoint friction ID")?;
            counts[side].events += 1;
            with_friction[side].insert(session);
        }
        for (count, sessions) in counts.iter_mut().zip(with_friction) {
            count.affected = sessions.len();
        }
        Ok(counts)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Counts {
    pub sessions: usize,
    pub events: usize,
    pub affected: usize,
}

impl Counts {
    #[expect(
        clippy::cast_precision_loss,
        reason = "session share is a display percentage"
    )]
    pub fn describe(self) -> String {
        let share = if self.sessions == 0 {
            "unavailable".into()
        } else {
            format!(
                "{:.1}%",
                100.0 * self.affected as f64 / self.sessions as f64
            )
        };
        format!(
            "{} events in {} sessions. Share with friction {}/{} ({share}).",
            self.events, self.sessions, self.affected, self.sessions
        )
    }
}

// Conditional exact Poisson rate-ratio test. Sum the binomial probabilities
// no larger than the observed probability, using recurrence from the mode.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "binomial probabilities use floating point and the mode is in 0..=total"
)]
pub(super) fn poisson([before, after]: [Counts; 2]) -> Option<f64> {
    if before.sessions == 0 || after.sessions == 0 {
        return None;
    }
    let total = before.events + after.events;
    let odds = after.sessions as f64 / before.sessions as f64;
    let mode = (((total as f64 + 1.0) * (odds / (1.0 + odds))) as usize).min(total);
    let walk = |limit, visit: &mut dyn FnMut(usize, f64)| {
        let mut mass = 1.0;
        for k in (limit..mode).rev() {
            mass *= (k + 1) as f64 / (total - k) as f64 / odds;
            visit(k, mass);
        }
        mass = 1.0;
        for k in mode..limit.max(mode) {
            mass *= (total - k) as f64 / (k + 1) as f64 * odds;
            visit(k + 1, mass);
        }
    };
    let mut threshold = 1.0;
    walk(after.events, &mut |_, mass| threshold = mass);
    let mut all = 1.0;
    let mut tail = f64::from(mode == after.events || threshold * (1.0 + 1e-12) >= 1.0);
    let mut accumulate = |_: usize, mass: f64| {
        all += mass;
        if mass <= threshold * (1.0 + 1e-12) {
            tail += mass;
        }
    };
    walk(0, &mut accumulate);
    walk(total, &mut accumulate);
    Some((tail / all).min(1.0))
}

#[cfg(test)]
mod tests {
    use super::{ALPHA, Counts, Production, poisson};
    use serde_json::json;

    fn counts(sessions: usize, events: usize) -> Counts {
        Counts {
            sessions,
            events,
            affected: 0,
        }
    }

    #[test]
    fn exact_poisson_matches_conditional_binomial_at_equal_and_unequal_exposure() {
        for (before, after, expected) in [
            (counts(10, 0), counts(10, 6), 0.03125),
            (counts(10, 0), counts(10, 7), 0.015_625),
            (counts(10, 3), counts(30, 0), 0.015_625),
            (counts(30, 0), counts(10, 3), 0.015_625),
            (counts(10, 0), counts(10, 0), 1.0),
            (counts(10, 5), counts(10, 5), 1.0),
        ] {
            assert!((poisson([before, after]).unwrap() - expected).abs() < 1e-12);
        }
        assert!(poisson([counts(0, 0), counts(10, 8)]).is_none());
        assert!((ALPHA * 3.0 - 0.05).abs() < 1e-12);
    }

    #[test]
    fn matches_only_complete_unmixed_stamped_sessions_in_both_windows() {
        let mut production = Production::default();
        for (id, time, rules, version, mixed) in [
            ("before", 1, "previous", "1", false),
            ("different-version", 3, "previous", "2", false),
            ("mixed", 5, "previous", "1", true),
            ("missing", 7, "previous", "", false),
            ("after", 11, "candidate", "1", false),
            ("after-other", 13, "candidate", "1", false),
        ] {
            let mut event = json!({
                "signal": "session_start", "session_id": id, "harness": "claude",
                "repo_key": "repo", "rules_commit": "commit",
                "harness_version": version, "config_hash": "hash",
                "context_hash": "context", "rules_hash": rules
            });
            production.observe(&event, time, 0);
            event["signal"] = json!("session_end");
            event["models"] = json!(["some-model"]);
            event["start_timestamp"] = json!(time);
            event["mixed"] = json!(mixed);
            production.observe(&event, time + 1, 0);
        }
        let [before, after] = production.matched(&[0..10, 10..20], ["previous", "candidate"]);
        assert_eq!(
            before
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            ["claude:before"]
        );
        assert_eq!(
            after
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            ["claude:after"]
        );
    }
}
