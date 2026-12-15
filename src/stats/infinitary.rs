//! Token usage that Infinitary records for itself. Its sessions run without
//! kaizen's hooks, so `kaizen stats` copies them from Infinitary's database.
//! Only `stats` calls this: retro publishes from its report.

use crate::{date, git, local};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

const KEPT: &str = "infinitary.jsonl";
const LOCK: &str = "infinitary.lock";
// sqlite3's own timeout covers lock waits only; this bounds the whole read.
const DEADLINE_SECONDS: &str = "10";
const GROUPS: [(&str, &str); 3] = [
    ("by_role", "role"),
    ("by_repository", "repo"),
    ("by_model", "model"),
];

// The versioned views are Infinitary's published contract; its tables are not.
// An open task's records wait until it closes, so each imported task is complete.
const QUERY: &str = "SELECT u.id, u.at,
    CASE WHEN u.task_id = 'firstmate' THEN 'first_mate'
         WHEN t.task_id IS NULL THEN 'other' ELSE 'crew' END AS role,
    t.task_id AS task, t.repo_name AS repo, u.provider, u.model,
    u.input, u.output, u.cache_read, u.cache_write
FROM v_usage_v1 u LEFT JOIN v_tasks_v1 t ON t.task_id = u.task_id
WHERE u.task_id = 'firstmate' OR t.task_id IS NULL OR t.status IN ('done', 'dropped')";

/// One ledger row, which can cover more than one model request, with the token
/// counts as Infinitary reports them: `input` leaves out both cache counts, and
/// a count the provider omitted is null.
#[derive(Deserialize, Serialize)]
struct Record {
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

/// Records keyed by time and ledger id, so a replaced ledger that reuses ids
/// adds records instead of hiding behind the ones already kept.
type Records = BTreeMap<(u64, u64), Record>;

impl Record {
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
    fn add(&mut self, record: &Record) {
        self.calls += 1;
        let counts = [
            record.input,
            record.output,
            record.cache_read,
            record.cache_write,
        ];
        self.missing += u64::from(counts.contains(&None));
        self.tasks.extend(record.task.clone());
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

/// Copies new records into kaizen's state, then adds an `infinitary` object to
/// each week that has some. Every failure is a warning: the rest of the report
/// never depends on Infinitary.
pub(super) fn attach(report: &mut Value, state: &Path) {
    let records = import(state).or_else(|error| {
        eprintln!("Infinitary usage was not imported: {error}");
        kept(state)
    });
    match records {
        Ok(records) => add_weeks(report, records),
        Err(error) => eprintln!("Infinitary usage is left out: {error}"),
    }
}

/// Returns the kept records together with any new ones.
fn import(state: &Path) -> Result<Records, String> {
    let database = local::config_home().map(|dir| dir.join("infinitary/firstmate.db"));
    let Some(database) = database.filter(|path| path.is_file()) else {
        return kept(state);
    };
    let rows = read_ledger(&database)?;
    if rows.is_empty() {
        return kept(state);
    }
    let context = |error: std::io::Error| format!("{}: {error}", state.join(KEPT).display());
    local::create_state(state).map_err(context)?;
    let lock = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(state.join(LOCK))
        .map_err(context)?;
    // Held from the read to the replace, so no run drops another's records. A
    // run that finds it taken saves nothing: the ledger still has its rows.
    let save = match lock.try_lock() {
        Ok(()) => true,
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Error(error)) => return Err(context(error)),
    };
    let mut records = kept(state)?;
    let before = records.len();
    for record in rows {
        records.entry(record.key()).or_insert(record);
    }
    if save && records.len() > before {
        keep(state, &records).map_err(context)?;
    }
    Ok(records)
}

fn read_ledger(database: &Path) -> Result<Vec<Record>, String> {
    let mut command = Command::new("timeout");
    // Read-only, and without the user's sqliterc changing the output.
    command
        .args(["-s", "KILL", DEADLINE_SECONDS, "sqlite3"])
        .args(["-readonly", "-batch", "-init", "/dev/null", "-json"])
        .args(["-cmd", ".timeout 2000"])
        .arg(database)
        .arg(QUERY);
    let label = format!("sqlite3 ({DEADLINE_SECONDS} s limit)");
    let rows = git::output(&mut command, &label)?;
    // sqlite3 prints nothing, not [], for an empty result.
    if rows.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&rows).map_err(|error| format!("unexpected row: {error}"))
}

fn kept(state: &Path) -> Result<Records, String> {
    let mut records = Records::new();
    local::read_lines(&state.join(KEPT), false, |line| {
        let record: Record = serde_json::from_str(line)
            .map_err(|error| format!("invalid record ({:?})", error.classify()))?;
        records.insert(record.key(), record);
        Ok(())
    })?;
    Ok(records)
}

// Replacing the file leaves no partial line behind an interrupted run.
fn keep(state: &Path, records: &Records) -> std::io::Result<()> {
    let scratch = local::Scratch::new(state)?;
    let next = scratch.0.join(KEPT);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next)?;
    let mut line = Vec::new();
    for record in records.values() {
        local::append_event(&file, &json!(record), &mut line)?;
    }
    fs::rename(next, state.join(KEPT))
}

fn add_weeks(report: &mut Value, records: Records) {
    let Some(shown) = report["weeks"].as_array_mut() else {
        return;
    };
    let mut weeks: BTreeMap<String, [BTreeMap<String, Group>; 3]> = shown
        .iter()
        .filter_map(|week| Some((week["week"].as_str()?.to_owned(), Default::default())))
        .collect();
    for record in records.into_values() {
        let week = date::iso_week(date::day_from_millis(record.at));
        let Some([roles, repositories, models]) = weeks.get_mut(&week) else {
            continue;
        };
        roles.entry(record.role.clone()).or_default().add(&record);
        if let Some(repo) = &record.repo {
            repositories.entry(repo.clone()).or_default().add(&record);
        }
        let model = format!(
            "{}/{}",
            record.provider.as_deref().unwrap_or("unknown"),
            record.model.as_deref().unwrap_or("unknown")
        );
        models.entry(model).or_default().add(&record);
    }
    for week in shown {
        // Every record has a role, so a week without roles has none.
        let Some(groups) = week["week"]
            .as_str()
            .and_then(|name| weeks.get(name))
            .filter(|[roles, ..]| !roles.is_empty())
        else {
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
}

pub(super) fn print(week: &Value) {
    for (key, label) in GROUPS {
        for (name, group) in week["infinitary"][key].as_object().into_iter().flatten() {
            let tokens = &group["tokens"];
            println!(
                "  Infinitary {label} {name:?}  records {}, tasks {}, input {}, cached {}, output {}",
                group["calls"],
                group["tasks"],
                tokens["input"],
                tokens["cached_input"],
                tokens["output"]
            );
        }
    }
}
