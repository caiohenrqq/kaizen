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
    pub friction: BTreeMap<String, u64>,
    pub votes: Vec<(u64, String, i64)>,
    private: BTreeSet<String>,
    configured_repos: BTreeSet<String>,
    phrases: BTreeSet<String>,
    email: String,
}

impl Evidence {
    pub fn collect(
        cwd: &Path,
        state: &Path,
        today: u64,
        since: u64,
        earliest: u64,
        seen: &BTreeSet<&str>,
    ) -> Result<Self, String> {
        let repos = stats::repos()?;
        let mut evidence = Self {
            events: BTreeMap::new(),
            trend: Value::Null,
            sessions: Vec::new(),
            friction: BTreeMap::new(),
            votes: Vec::new(),
            private: BTreeSet::new(),
            configured_repos: repos.iter().map(|(_, name)| name.clone()).collect(),
            phrases: BTreeSet::new(),
            email: git_email(cwd)?,
        };
        evidence.trend = stats::report(today, 4, cwd, state, &repos, |line, event| {
            evidence.observe(cwd, since..=today, earliest, seen, line, event)
        })?;
        Ok(evidence)
    }

    fn observe(
        &mut self,
        cwd: &Path,
        days: std::ops::RangeInclusive<u64>,
        earliest: u64,
        seen: &BTreeSet<&str>,
        line: &str,
        event: &Value,
    ) -> Result<(), String> {
        if let Some(snippet) = event["snippet"].as_str() {
            let lower = snippet.to_lowercase();
            let words: Vec<_> = words(&lower).collect();
            self.phrases
                .extend(words.windows(5).map(|phrase| phrase.join(" ")));
        }
        let signal = event["signal"].as_str().ok_or("missing event signal")?;
        let timestamp = event["timestamp"]
            .as_u64()
            .ok_or("invalid event timestamp")?;
        if signal == "vote" {
            if timestamp >= earliest
                && let Some((id, value)) = stats::owner_vote(event)?
            {
                self.votes.push((timestamp, id.into(), value));
            }
            return Ok(());
        }
        if !matches!(
            signal,
            "session_start" | "session_end" | "correction" | "failure_loop" | "compaction"
        ) {
            return Ok(());
        }
        let day = date::day_from_millis(timestamp);
        let project = event["repo"].as_str();
        if let Some(name) = project {
            self.private.insert(name.to_lowercase());
        }
        let session = event["session_id"].as_str();
        if let Some(id) = session.filter(|id| id.len() >= 8) {
            self.private.insert(id.to_lowercase());
        }
        if signal == "session_start" && timestamp >= earliest && event["delegated"] != true {
            let harness = event["harness"].as_str().ok_or("missing session harness")?;
            // Older stats inputs may have a session start without an ID.
            self.sessions
                .push((timestamp, format!("{harness}:{}", session.unwrap_or(line))));
        }
        let candidate = days.contains(&day);
        let friction = timestamp >= earliest
            && matches!(signal, "correction" | "failure_loop")
            && event["delegated"] != true;
        if !candidate && !friction {
            return Ok(());
        }
        let hash = hash(cwd, line)?;
        if friction {
            self.friction.insert(hash.clone(), timestamp);
        }
        if candidate && !seen.contains(hash.as_str()) {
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
        if !model::one_line(text, limit) || text.contains(['/', '\\', '@', '<', '>', '&', '[', '|'])
        {
            return false;
        }
        let lower = text.to_lowercase();
        if lower.starts_with('#') || lower.contains("](") || lower.contains("http") {
            return false;
        }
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
            && !self
                .configured_repos
                .iter()
                .any(|name| lower.contains(name))
            && (self.email.is_empty() || !lower.contains(&self.email))
            && !self.copies_snippet(&lower)
    }
    fn copies_snippet(&self, lower: &str) -> bool {
        let words: Vec<_> = words(lower).collect();
        words
            .windows(5)
            .any(|phrase| self.phrases.contains(&phrase.join(" ")))
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn git_email(cwd: &Path) -> Result<String, String> {
    let output = command("git", cwd)
        .args(["config", "--get", "user.email"])
        .output()
        .map_err(|error| format!("cannot read git user.email: {error}"))?;
    match output.status.code() {
        Some(0) => String::from_utf8(output.stdout)
            .map(|email| email.trim().to_lowercase())
            .map_err(|_| "invalid git user.email".into()),
        Some(1) => Ok(String::new()),
        _ => Err("cannot read git user.email".into()),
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
