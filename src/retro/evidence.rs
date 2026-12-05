use super::{command, model};
use crate::{date, git, ledger, scrub, stats};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) struct Event {
    pub day: u64,
    pub signal: String,
    pub project: Option<String>,
    pub snippet: Option<String>,
}

pub(super) struct Evidence {
    pub events: BTreeMap<String, Event>,
    pub trend: Value,
    pub sessions: Vec<(u64, String)>,
    private: BTreeSet<String>,
}

impl Evidence {
    pub fn collect(
        cwd: &Path,
        state: &Path,
        today: u64,
        since: u64,
        earliest_session: u64,
        seen: &BTreeSet<&str>,
    ) -> Result<Self, String> {
        let mut evidence = Self {
            events: BTreeMap::new(),
            trend: Value::Null,
            sessions: Vec::new(),
            private: BTreeSet::new(),
        };
        evidence.trend = stats::report(today, 4, cwd, state, |line, event| {
            evidence.observe(cwd, since..=today, earliest_session, seen, line, event)
        })?;
        Ok(evidence)
    }

    fn observe(
        &mut self,
        cwd: &Path,
        days: std::ops::RangeInclusive<u64>,
        earliest_session: u64,
        seen: &BTreeSet<&str>,
        line: &str,
        event: &Value,
    ) -> Result<(), String> {
        let signal = event["signal"].as_str().ok_or("missing event signal")?;
        if !matches!(
            signal,
            "session_start" | "session_end" | "correction" | "failure_loop" | "compaction"
        ) {
            return Ok(());
        }
        let day = date::day_from_millis(
            event["timestamp"]
                .as_u64()
                .ok_or("invalid event timestamp")?,
        );
        let project = event["repo"].as_str();
        if let Some(name) = project {
            self.private.insert(name.to_lowercase());
        }
        let session = event["session_id"].as_str();
        if let Some(id) = session.filter(|id| id.len() >= 8) {
            self.private.insert(id.to_lowercase());
        }
        if signal == "session_start" && (earliest_session..=*days.end()).contains(&day) {
            let harness = event["harness"].as_str().ok_or("missing session harness")?;
            // Older stats inputs may have a session start without an ID.
            self.sessions
                .push((day, format!("{harness}:{}", session.unwrap_or(line))));
        }
        if !days.contains(&day) {
            return Ok(());
        }
        let hash = hash(cwd, line)?;
        if !seen.contains(hash.as_str()) {
            self.events.entry(hash).or_insert_with(|| Event {
                day,
                signal: signal.into(),
                project: project.map(str::to_owned),
                snippet: event["snippet"].as_str().and_then(scrub::scrub),
            });
        }
        Ok(())
    }

    pub fn public_text(&self, text: &str, limit: usize) -> bool {
        if !model::one_line(text, limit) || text.contains(['/', '\\', '@', '<', '>', '&', '`', '|'])
        {
            return false;
        }
        let lower = text.to_lowercase();
        let words = || {
            lower
                .split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '_' | '-' | '.'))
                .map(|word| word.trim_matches('.'))
        };
        !words().any(|word| self.private.contains(word))
            && !self
                .private
                .iter()
                .any(|name| name.contains(char::is_whitespace) && lower.contains(name))
            && !self.events.values().any(|event| {
                event.snippet.as_deref().is_some_and(|snippet| {
                    let snippet = snippet.trim();
                    snippet.chars().count() >= 12 && lower.contains(&snippet.to_lowercase())
                })
            })
    }
}

pub(super) fn hash(cwd: &Path, text: &str) -> Result<String, String> {
    // Hash without writing the blob. The only tracked data is the digest.
    let output = git::input(
        command("git", cwd).args(["hash-object", "--stdin"]),
        "git hash-object",
        text.as_bytes(),
    )?;
    let hash = String::from_utf8(output.stdout).map_err(|_| "invalid Git hash")?;
    let hash = hash.trim();
    if !output.status.success() || !valid_hash(hash) {
        return Err("Git could not hash retro evidence".into());
    }
    Ok(hash.into())
}

pub(super) fn valid_hash(hash: &str) -> bool {
    matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn rows(text: &str) -> Result<Vec<ledger::Row<'_>>, String> {
    text.lines()
        .map(ledger::Row::parse)
        .filter_map(Result::transpose)
        .collect()
}
