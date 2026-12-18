use super::{Mode, command, model, trial};
use crate::{
    corrections, date, git, hook, ledger, local, scrub, self_mistakes,
    stats::{self, SignalQuality},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct Event {
    pub day: u64,
    pub signal: String,
    pub project: Option<String>,
    pub snippet: Option<String>,
}

pub(super) struct Session {
    pub harness: hook::Harness,
    pub id: String,
    pub ended: SystemTime,
    pub timestamp: u64,
    pub cwd: Option<PathBuf>,
    pub repo_commit: Option<String>,
}

pub(super) struct Admission {
    pub turn: String,
    pub session: String,
    pub timestamp: u64,
    pub summary: String,
}

pub(super) struct Evidence {
    pub timestamps: BTreeMap<String, u64>,
    pub repos: BTreeSet<(String, String)>,
    pub events: BTreeMap<String, Event>,
    pub trend: Value,
    pub production: trial::Production,
    pub transcripts: BTreeMap<String, Session>,
    pub correction_sessions: BTreeSet<String>,
    pub admissions: Vec<Admission>,
    pub self_mistakes_today: usize,
    pub deferred_turns: self_mistakes::Deferrals,
    pub week_start: u64,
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
        mode: Mode,
    ) -> Result<Self, String> {
        let corrections = if mode == Mode::Daily {
            Vec::new()
        } else {
            corrections::weekly(cwd, state, today)?
        };
        if mode == Mode::Publish {
            corrections::append(state, &corrections)?;
        }
        let qualified_self_mistakes = crate::eval::qualified_self_mistakes(state)?;
        let version = self_mistakes::version();
        let repos = stats::repos()?;
        let mut evidence = Self::new(cwd, &repos)?;
        let scan = self_mistakes::scan(cwd, state, today, mode != Mode::DryRun, |summary| {
            evidence.public_text(summary, 120)
        })?;
        evidence.week_start = date::monday(today);
        evidence.deferred_turns = scan.deferred;
        let snippets: BTreeMap<_, _> = corrections
            .iter()
            .filter_map(|correction| {
                let id = correction.event["prompt_id"].as_str()?;
                evidence.protect_text(&correction.text);
                Some((id, correction.text.as_str()))
            })
            .collect();
        let window = since..=today;
        let correction_evidence = state.join("correction-evidence");
        evidence.trend = stats::report(
            today,
            4,
            cwd,
            state,
            &repos,
            corrections
                .iter()
                .filter(|correction| correction.new)
                .map(|correction| &correction.event)
                .chain(scan.pending.iter()),
            |line, event, qualified| {
                if event["signal"] == self_mistakes::SIGNAL {
                    return evidence.admit(
                        cwd,
                        &window,
                        earliest,
                        event,
                        qualified_self_mistakes && event["classifier_version"] == version,
                    );
                }
                let snippet = event["prompt_id"]
                    .as_str()
                    .and_then(|id| snippets.get(id).copied());
                let stored = if qualified && snippet.is_none() {
                    event["prompt_id"]
                        .as_str()
                        .filter(|id| valid_hash(id))
                        .map(|id| super::optional(&correction_evidence.join(id)))
                        .transpose()?
                } else {
                    None
                };
                evidence.observe(
                    cwd,
                    &window,
                    earliest,
                    seen,
                    (line, event),
                    (
                        snippet.or(stored.as_deref().filter(|text| !text.is_empty())),
                        qualified,
                    ),
                )
            },
        )?
        .into_json();
        evidence.repos = repos;
        Ok(evidence)
    }

    fn new(cwd: &Path, repos: &BTreeSet<(String, String)>) -> Result<Self, String> {
        Ok(Self {
            events: BTreeMap::new(),
            timestamps: BTreeMap::new(),
            repos: BTreeSet::new(),
            trend: Value::Null,
            production: trial::Production::default(),
            transcripts: BTreeMap::new(),
            correction_sessions: BTreeSet::new(),
            admissions: Vec::new(),
            self_mistakes_today: 0,
            deferred_turns: self_mistakes::Deferrals::default(),
            week_start: 0,
            private: BTreeSet::new(),
            configured_repos: repos.iter().map(|(_, name)| name.clone()).collect(),
            phrases: BTreeSet::new(),
            email: git_email(cwd)?,
        })
    }

    pub fn for_public_text(cwd: &Path) -> Result<Self, String> {
        let mut evidence = Self::new(cwd, &stats::repos()?)?;
        let state =
            local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate the event log")?;
        local::read_lines(&state.join(local::EVENT_LOG), true, |line| {
            let event: Value = serde_json::from_str(line)
                .map_err(|error| format!("invalid event JSON ({:?})", error.classify()))?;
            evidence.protect_event(&event);
            Ok(())
        })?;
        Ok(evidence)
    }

    pub fn add_signal_quality(
        &mut self,
        mut quality: SignalQuality,
    ) -> Result<SignalQuality, String> {
        let current = self.trend["weeks"]
            .as_array_mut()
            .and_then(|weeks| weeks.last_mut())
            .ok_or("missing current week in retro stats")?;
        let count = |key: &str| {
            current["local"][key]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| format!("invalid {key} count in retro stats"))
        };
        quality.hook_corrections = count("corrections")?;
        current["signal_quality"] = quality.json(count("sessions")?);
        Ok(quality)
    }

    fn protect_event(&mut self, event: &Value) {
        if let Some(snippet) = event["snippet"].as_str() {
            self.protect_text(snippet);
        }
        if let Some(name) = event["repo"].as_str() {
            self.private.insert(name.to_lowercase());
        }
        if let Some(id) = event["session_id"].as_str().filter(|id| id.len() >= 8) {
            self.private.insert(id.to_lowercase());
        }
    }

    fn admit(
        &mut self,
        cwd: &Path,
        window: &std::ops::RangeInclusive<u64>,
        earliest: u64,
        event: &Value,
        qualified: bool,
    ) -> Result<(), String> {
        self.protect_event(event);
        let timestamp = event["timestamp"]
            .as_u64()
            .ok_or("invalid self-mistake timestamp")?;
        let day = date::day_from_millis(timestamp);
        let turn = event["turn_id"]
            .as_str()
            .ok_or("missing self-mistake turn ID")?;
        let summary = event["summary"]
            .as_str()
            .ok_or("missing self-mistake summary")?;
        let (Some(harness), Some(session)) =
            (event["harness"].as_str(), event["session_id"].as_str())
        else {
            return Err("missing self-mistake session".into());
        };
        if day == *window.end() {
            self.self_mistakes_today += 1;
        }
        if summary == self_mistakes::GENERIC || !self.public_text(summary, 120) {
            return Ok(());
        }
        if window.contains(&day) {
            self.admissions.push(Admission {
                turn: turn.into(),
                session: format!("{harness}-{session}"),
                timestamp,
                summary: summary.into(),
            });
        }
        if qualified
            && timestamp >= earliest
            && let Some(session) = trial::session_key(event)
        {
            let hash = hash(cwd, &format!("{}\n{turn}", self_mistakes::SIGNAL))?;
            self.production.events.insert(
                hash,
                trial::Friction {
                    session,
                    timestamp,
                    event: Event {
                        day,
                        signal: self_mistakes::SIGNAL.into(),
                        project: event["repo"].as_str().map(str::to_owned),
                        snippet: Some(summary.into()),
                    },
                },
            );
        }
        Ok(())
    }

    fn observe(
        &mut self,
        cwd: &Path,
        days: &std::ops::RangeInclusive<u64>,
        earliest: u64,
        seen: &BTreeSet<&str>,
        (line, event): (&str, &Value),
        (snippet, qualified): (Option<&str>, bool),
    ) -> Result<(), String> {
        self.protect_event(event);
        if let Some(snippet) = snippet {
            self.protect_text(snippet);
        }
        let signal = event["signal"].as_str().ok_or("missing event signal")?;
        if !matches!(
            signal,
            "session_start" | "session_end" | "correction" | "failure_loop" | "compaction"
        ) {
            return Ok(());
        }
        let timestamp = event["timestamp"]
            .as_u64()
            .ok_or("invalid event timestamp")?;
        let day = date::day_from_millis(timestamp);
        let project = event["repo"].as_str();
        let session = event["session_id"].as_str();
        let current_week = (self.week_start..=*days.end()).contains(&day);
        let classifier = corrections::is_classifier(event);
        if current_week
            && signal == "correction"
            && !classifier
            && event["delegated"] != true
            && event["retro"] != true
            && event["eval"] != true
            && let Some((harness, id)) = event["harness"].as_str().zip(session)
        {
            self.correction_sessions.insert(format!("{harness}-{id}"));
        }
        let owner = event["delegated"] != true && event["retro"] != true && event["eval"] != true;
        if owner {
            self.production.observe(event, timestamp, earliest);
        }
        let in_window = days.contains(&day);
        if (in_window || current_week)
            && signal == "session_end"
            && event["delegated"] != true
            && let Some(id) = session.filter(|id| hook::valid_session_id(id))
        {
            self.observe_session(event, id, timestamp);
        }
        let friction = timestamp >= earliest
            && owner
            && (signal == "failure_loop" || (classifier && qualified));
        let candidate = in_window && matches!(signal, "failure_loop" | "compaction");
        if !candidate && !friction {
            return Ok(());
        }
        let hash = hash(cwd, line)?;
        self.timestamps.insert(hash.clone(), timestamp);
        let evidence = || Event {
            day,
            signal: signal.into(),
            project: project.map(str::to_owned),
            snippet: snippet
                .or_else(|| event["snippet"].as_str())
                .and_then(scrub::scrub),
        };
        if friction && let Some(session) = trial::session_key(event) {
            self.production.events.insert(
                hash.clone(),
                trial::Friction {
                    timestamp,
                    session,
                    event: evidence(),
                },
            );
        }
        if candidate && !seen.contains(hash.as_str()) {
            self.events.entry(hash).or_insert_with(evidence);
        }
        Ok(())
    }

    fn observe_session(&mut self, event: &Value, id: &str, timestamp: u64) {
        let harness = match event["harness"].as_str() {
            Some("claude") => hook::Harness::Claude,
            Some("codex") => hook::Harness::Codex,
            _ => return,
        };
        let Some(ended) = UNIX_EPOCH.checked_add(Duration::from_millis(timestamp)) else {
            return;
        };
        let key = format!("{}-{id}", harness.name());
        self.private.insert(key.to_lowercase());
        let cwd = event["cwd"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute());
        let repo_commit = event["repo_commit"]
            .as_str()
            .filter(|commit| {
                matches!(commit.len(), 40 | 64)
                    && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .map(str::to_owned);
        if let Some(previous) = self.transcripts.get_mut(&key) {
            if previous.ended <= ended {
                previous.ended = ended;
                previous.timestamp = timestamp;
                previous.repo_commit = repo_commit;
                if let Some(cwd) = cwd {
                    previous.cwd = Some(cwd.into());
                }
            }
        } else {
            self.transcripts.insert(
                key,
                Session {
                    harness,
                    id: id.into(),
                    ended,
                    timestamp,
                    repo_commit,
                    cwd: cwd.map(Path::to_owned),
                },
            );
        }
    }

    pub fn protect_text(&mut self, text: &str) {
        let lower = text.to_lowercase();
        let words: Vec<_> = words(&lower).collect();
        self.phrases
            .extend(words.windows(5).map(|phrase| phrase.join(" ")));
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

pub(crate) fn hash(cwd: &Path, text: &str) -> Result<String, String> {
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
