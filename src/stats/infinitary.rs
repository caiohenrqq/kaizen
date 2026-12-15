//! Token usage that Infinitary records for itself. Its sessions run without
//! kaizen's hooks, so `kaizen stats` copies them from Infinitary's database.
//! Only `stats` calls this: retro publishes from its report.

use crate::{date, git, local};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

const KEPT: &str = "infinitary.jsonl";
const GROUPS: [(&str, &str); 3] = [
    ("by_role", "role"),
    ("by_repository", "repo"),
    ("by_model", "model"),
];

// The versioned views are Infinitary's published contract; its tables are not.
// An open task's calls wait until it closes, so each imported task is complete.
const QUERY: &str = "SELECT u.id, u.at,
    CASE WHEN u.task_id = 'firstmate' THEN 'first_mate'
         WHEN t.task_id IS NULL THEN 'other' ELSE 'crew' END AS role,
    t.task_id AS task, t.repo_name AS repo, u.provider, u.model,
    u.input, u.output, u.cache_read, u.cache_write
FROM v_usage_v1 u LEFT JOIN v_tasks_v1 t ON t.task_id = u.task_id
WHERE u.task_id = 'firstmate' OR t.task_id IS NULL OR t.status IN ('done', 'dropped')";

/// One model call, with the token counts as Infinitary reports them: `input`
/// leaves out both cache counts, and a count the provider omitted is null.
#[derive(Deserialize, Serialize)]
struct Call {
    id: u64,
    at: u64,
    role: String,
    task: Option<String>,
    repo: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
}

/// Calls keyed by time and ledger id, so a replaced ledger that reuses ids
/// adds calls instead of hiding behind the ones already kept.
type Calls = BTreeMap<(u64, u64), Call>;

impl Call {
    fn key(&self) -> (u64, u64) {
        (self.at, self.id)
    }
}

#[derive(Default)]
struct Group {
    calls: u64,
    missing: u64,
    tasks: BTreeSet<String>,
    tokens: local::Tokens,
}

impl Group {
    fn add(&mut self, call: &Call) {
        self.calls += 1;
        let counts = [call.input, call.output, call.cache_read, call.cache_write];
        self.missing += u64::from(counts.contains(&None));
        self.tasks.extend(call.task.clone());
        let [input, output, cached_input, cache_creation_input] =
            counts.map(Option::unwrap_or_default);
        // Kaizen's input includes both cache counts, as for Claude and Codex.
        self.tokens.add(local::Tokens {
            input: input
                .saturating_add(cached_input)
                .saturating_add(cache_creation_input),
            cached_input,
            cache_creation_input,
            output,
            reasoning_output: 0,
        });
    }

    fn json(&self) -> Value {
        json!({
            "calls": self.calls,
            "calls_missing_counts": self.missing,
            "tasks": self.tasks.len(),
            // The view has no reasoning count. It is part of output.
            "tokens": {
                "input": self.tokens.input,
                "cached_input": self.tokens.cached_input,
                "cache_creation_input": self.tokens.cache_creation_input,
                "output": self.tokens.output,
            },
        })
    }
}

/// Copies new calls into kaizen's state, then adds an `infinitary` object to
/// each week that has some. Every failure is a warning: the rest of the report
/// never depends on Infinitary.
pub(super) fn attach(report: &mut Value, state: &Path) {
    if let Err(error) = import(state) {
        eprintln!("Infinitary usage was not imported: {error}");
    }
    if let Err(error) = add_weeks(report, state) {
        eprintln!("Infinitary usage is left out: {error}");
    }
}

fn import(state: &Path) -> Result<(), String> {
    let Some(database) = local::config_home().map(|dir| dir.join("infinitary/firstmate.db")) else {
        return Ok(());
    };
    if !database.is_file() {
        return Ok(());
    }
    let mut command = Command::new("sqlite3");
    // Read-only, and without the user's sqliterc changing the output.
    command
        .args(["-readonly", "-batch", "-init", "/dev/null", "-json"])
        .args(["-cmd", ".timeout 2000"])
        .arg(&database)
        .arg(QUERY);
    let rows = git::output(&mut command, "sqlite3")?;
    // sqlite3 prints nothing, not [], for an empty result.
    let rows: Vec<Call> = if rows.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&rows).map_err(|error| format!("unexpected row: {error}"))?
    };
    let mut calls = kept(state)?;
    let before = calls.len();
    for call in rows {
        calls.entry(call.key()).or_insert(call);
    }
    if calls.len() == before {
        return Ok(());
    }
    keep(state, &calls).map_err(|error| format!("{}: {error}", state.join(KEPT).display()))
}

fn kept(state: &Path) -> Result<Calls, String> {
    let mut calls = Calls::new();
    local::read_lines(&state.join(KEPT), false, |line| {
        let call: Call = serde_json::from_str(line)
            .map_err(|error| format!("invalid call ({:?})", error.classify()))?;
        calls.insert(call.key(), call);
        Ok(())
    })?;
    Ok(calls)
}

// Replacing the file leaves no partial line behind an interrupted run.
fn keep(state: &Path, calls: &Calls) -> std::io::Result<()> {
    local::create_state(state)?;
    let scratch = local::Scratch::new(state)?;
    let next = scratch.0.join(KEPT);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next)?;
    let mut line = Vec::new();
    for call in calls.values() {
        local::append_event(&file, &json!(call), &mut line)?;
    }
    fs::rename(next, state.join(KEPT))
}

fn add_weeks(report: &mut Value, state: &Path) -> Result<(), String> {
    let mut weeks: BTreeMap<String, [BTreeMap<String, Group>; 3]> = BTreeMap::new();
    for call in kept(state)?.into_values() {
        let [roles, repositories, models] = weeks
            .entry(date::iso_week(date::day_from_millis(call.at)))
            .or_default();
        roles.entry(call.role.clone()).or_default().add(&call);
        if let Some(repo) = &call.repo {
            repositories.entry(repo.clone()).or_default().add(&call);
        }
        let model = format!(
            "{}/{}",
            call.provider.as_deref().unwrap_or("unknown"),
            call.model.as_deref().unwrap_or("unknown")
        );
        models.entry(model).or_default().add(&call);
    }
    for week in report["weeks"].as_array_mut().into_iter().flatten() {
        let Some(groups) = week["week"].as_str().and_then(|name| weeks.get(name)) else {
            continue;
        };
        week["infinitary"] = GROUPS
            .iter()
            .zip(groups)
            .map(|((key, _), groups)| {
                let groups: serde_json::Map<_, _> = groups
                    .iter()
                    .map(|(name, group)| (name.clone(), group.json()))
                    .collect();
                ((*key).to_owned(), Value::Object(groups))
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
    }
    Ok(())
}

pub(super) fn print(week: &Value) {
    for (key, label) in GROUPS {
        for (name, group) in week["infinitary"][key].as_object().into_iter().flatten() {
            let tokens = &group["tokens"];
            println!(
                "  Infinitary {label} {name:?}  calls {}, tasks {}, input {}, cached {}, output {}",
                group["calls"],
                group["tasks"],
                tokens["input"],
                tokens["cached_input"],
                tokens["output"]
            );
        }
    }
}
