mod github;

use crate::{
    check, corrections, date,
    eval::{EvalRow, latest_baselines, qualified_corrections},
    ledger, local,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;

#[derive(Default)]
struct Counts {
    sessions: u32,
    corrections: u32,
    classifier_corrections: u32,
    failure_loops: u32,
    compactions: u32,
    tokens: Option<local::Tokens>,
}

#[derive(Clone, Copy)]
enum Signal {
    SessionStart,
    Correction,
    ClassifierCorrection,
    FailureLoop,
    Compaction,
    Usage(local::Tokens),
}

impl Counts {
    fn add(&mut self, signal: Signal) {
        match signal {
            Signal::SessionStart => self.sessions += 1,
            Signal::Correction => self.corrections += 1,
            Signal::ClassifierCorrection => self.classifier_corrections += 1,
            Signal::FailureLoop => self.failure_loops += 1,
            Signal::Compaction => self.compactions += 1,
            Signal::Usage(tokens) => self.tokens.get_or_insert_default().add(tokens),
        }
    }

    fn json(&self) -> Value {
        let rate = |count| ratio(10.0 * f64::from(count), self.sessions);
        let mut counts = json!({
            "sessions": self.sessions,
            "corrections": self.corrections,
            "failure_loops": self.failure_loops,
            "compactions": self.compactions,
            "per_10_sessions": {
                "corrections": rate(self.corrections),
                "failure_loops": rate(self.failure_loops),
                "compactions": rate(self.compactions),
            },
        });
        if self.classifier_corrections > 0 {
            counts["classifier_corrections"] = json!(self.classifier_corrections);
        }
        if let Some(tokens) = self.tokens {
            counts["tokens"] = json!(tokens);
        }
        counts
    }
}

fn ratio(numerator: f64, denominator: u32) -> Option<f64> {
    (denominator > 0).then(|| numerator / f64::from(denominator))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SignalQuality {
    pub hook_corrections: u32,
    pub mined_corrections: u32,
    pub overlap: u32,
    pub memory_misses: u32,
}

impl SignalQuality {
    const SIGNAL: &str = "signal_quality";
    pub(crate) const LABEL: &str =
        "Signal quality (hook corrections / mined corrections / overlap / memory misses)";

    pub(crate) fn line(self) -> String {
        format!(
            "{}  {} / {} / {} / {}",
            Self::LABEL,
            self.hook_corrections,
            self.mined_corrections,
            self.overlap,
            self.memory_misses
        )
    }

    pub(crate) fn record(self, state: &Path, week: &str) -> Result<(), String> {
        let mut event = self.counts();
        event["signal"] = json!(Self::SIGNAL);
        event["week"] = json!(week);
        let context = |error| {
            format!(
                "cannot append signal quality to {}: {error}",
                state.join(local::EVENT_LOG).display()
            )
        };
        let log = local::lock_event_log(state).map_err(context)?;
        local::append_event(&log, &event, &mut Vec::new()).map_err(context)
    }

    fn read(event: &Value) -> Result<Self, String> {
        let count = |key: &str| {
            event[key]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| format!("invalid signal quality count {key}"))
        };
        Ok(Self {
            hook_corrections: count("hook_corrections")?,
            mined_corrections: count("mined_corrections")?,
            overlap: count("overlap")?,
            memory_misses: count("memory_misses")?,
        })
    }

    fn counts(self) -> Value {
        json!({
            "hook_corrections": self.hook_corrections,
            "mined_corrections": self.mined_corrections,
            "overlap": self.overlap,
            "memory_misses": self.memory_misses,
        })
    }

    pub(crate) fn json(self, sessions: u32) -> Value {
        let rate = |count| ratio(10.0 * f64::from(count), sessions);
        let mut quality = self.counts();
        quality["hook_corrections_per_10"] = json!(rate(self.hook_corrections));
        quality["mined_corrections_per_10"] = json!(rate(self.mined_corrections));
        quality["memory_misses_per_10"] = json!(rate(self.memory_misses));
        quality
    }
}

#[derive(Default)]
struct Week {
    name: String,
    local: Counts,
    by_harness: BTreeMap<String, Counts>,
    by_repository: BTreeMap<String, Counts>,
    github: github::Counts,
    rule_counts: BTreeMap<String, u32>,
    votes: BTreeMap<String, VoteCounts>,
    baseline: Vec<EvalRow>,
    signal_quality: Option<SignalQuality>,
}

#[derive(Default)]
struct VoteCounts {
    up: u32,
    down: u32,
}

impl Week {
    fn count_vote(&mut self, event: &Value) -> Result<(), String> {
        let Some((rule, value)) = owner_vote(event)? else {
            return Ok(());
        };
        let counts = self.votes.entry(rule.into()).or_default();
        if value > 0 {
            counts.up += 1;
        } else {
            counts.down += 1;
        }
        Ok(())
    }
}

pub(crate) fn owner_vote(event: &Value) -> Result<Option<(&str, i64)>, String> {
    if event["delegated"] == true {
        return Ok(None);
    }
    let rule = event["rule_id"]
        .as_str()
        .filter(|id| check::valid_id(id))
        .ok_or("invalid vote rule ID")?;
    let value = event["value"]
        .as_i64()
        .filter(|value| matches!(value, -1 | 1))
        .ok_or("invalid vote value")?;
    Ok(Some((rule, value)))
}

struct Report {
    first: u64,
    today: u64,
    weeks: Vec<Week>,
    has_github: bool,
    qualified_corrections: bool,
    has_ledger: bool,
    token_snapshots: BTreeMap<(String, String), local::Tokens>,
}

impl Report {
    fn new(today: u64, weeks: usize) -> Result<Self, String> {
        let first = (weeks as u64 - 1)
            .checked_mul(7)
            .and_then(|span| date::monday(today).checked_sub(span))
            .filter(|&first| first >= date::monday(date::day_from_millis(0)))
            .ok_or("--weeks extends before the Unix epoch")?;
        Ok(Self {
            first,
            today,
            weeks: (0..weeks)
                .map(|index| Week {
                    name: date::iso_week(first + index as u64 * 7),
                    ..Week::default()
                })
                .collect(),
            has_github: false,
            qualified_corrections: false,
            has_ledger: false,
            token_snapshots: BTreeMap::new(),
        })
    }

    fn week_mut(&mut self, day: u64) -> Option<&mut Week> {
        (self.first..=self.today)
            .contains(&day)
            .then(|| &mut self.weeks[((day - self.first) / 7) as usize])
    }

    fn json(&self) -> Value {
        let weeks: Vec<_> = self
            .weeks
            .iter()
            .map(|week| {
                let grouped = |counts: &BTreeMap<String, Counts>| {
                    counts
                        .iter()
                        .map(|(name, counts)| (name.clone(), counts.json()))
                        .collect::<serde_json::Map<_, _>>()
                };
                let votes: serde_json::Map<_, _> = week
                    .votes
                    .iter()
                    .map(|(rule, counts)| {
                        (rule.clone(), json!({"up": counts.up, "down": counts.down}))
                    })
                    .collect();
                let mut value = json!({
                    "week": week.name,
                    "local": week.local.json(),
                    "by_harness": grouped(&week.by_harness),
                    "by_repository": grouped(&week.by_repository),
                    "github": self.has_github.then(|| week.github.json()),
                    "votes": votes,
                    "friction_per_10_sessions": ratio(10.0 * (
                        f64::from(week.local.failure_loops)
                        + f64::from(if self.qualified_corrections { week.local.classifier_corrections } else { 0 })
                        + f64::from(week.github.ci_failed_prs) + f64::from(week.github.reverts)
                    ), week.local.sessions),
                });
                if let Some(baseline) = baseline_stats(&week.baseline) {
                    value["baseline"] = baseline;
                }
                if let Some(quality) = week.signal_quality {
                    value["signal_quality"] = quality.json(week.local.sessions);
                }
                if self.has_ledger {
                    value["rule_counts"] = json!(week.rule_counts);
                }
                value
            })
            .collect();
        json!({"schema_version": 3, "weeks": weeks})
    }
}

pub(crate) struct Options {
    weeks: usize,
    json: bool,
}

pub(crate) fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Options> {
    let mut weeks = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "--weeks" if weeks.is_none() => {
                weeks = Some(
                    args.next()?
                        .to_str()?
                        .parse::<std::num::NonZeroUsize>()
                        .ok()?
                        .get(),
                );
            }
            "--json" if !json => json = true,
            _ => return None,
        }
    }
    Some(Options {
        weeks: weeks.unwrap_or(4),
        json,
    })
}

pub(crate) fn run(options: &Options) -> Result<(), String> {
    let state = local::state_dir().ok_or("set XDG_STATE_HOME or HOME to locate the event log")?;
    let repos = repos()?;
    let output = report(
        date::today()?,
        options.weeks,
        Path::new("."),
        &state,
        &repos,
        &[],
        |_, _, _| Ok(()),
    )?;
    if options.json {
        println!("{output}");
    } else {
        print_table(&output);
    }
    Ok(())
}

pub(crate) fn report(
    today: u64,
    weeks: usize,
    checkout: &Path,
    state: &Path,
    repos: &BTreeSet<(String, String)>,
    pending: &[corrections::Correction],
    mut observe: impl FnMut(&str, &Value, bool) -> Result<(), String>,
) -> Result<Value, String> {
    let mut report = Report::new(today, weeks)?;
    report.qualified_corrections = qualified_corrections(state)?;
    let mut correction_ids = BTreeSet::new();
    let mut count = |line: &str, event: &Value| {
        if corrections::is_classifier(event)
            && let Some(id) = event["prompt_id"].as_str()
            && !correction_ids.insert(id.to_owned())
        {
            return Ok(());
        }
        if event["signal"] == SignalQuality::SIGNAL {
            let name = event["week"]
                .as_str()
                .ok_or("missing signal quality week")?;
            if let Some(week) = report.weeks.iter_mut().find(|week| week.name == name) {
                week.signal_quality = Some(SignalQuality::read(event)?);
            }
            return Ok(());
        }
        count_event(&mut report, event)?;
        observe(line, event, report.qualified_corrections)
    };
    local::read_lines(&state.join(local::EVENT_LOG), true, |line| {
        let event: Value = serde_json::from_str(line)
            .map_err(|error| format!("invalid event JSON ({:?})", error.classify()))?;
        count(line, &event)
    })?;
    for correction in pending.iter().filter(|correction| correction.new) {
        count(&correction.event.to_string(), &correction.event)?;
    }
    report.has_ledger = local::read_lines(&checkout.join(ledger::PATH), false, |line| {
        count_rule(&mut report, line)
    })?;
    for (day, rows) in latest_baselines(state)? {
        if let Some(week) = report.week_mut(day) {
            week.baseline = rows;
        }
    }
    report.has_github = github::collect(repos, &mut report)?;
    Ok(report.json())
}

pub(crate) fn repos() -> Result<BTreeSet<(String, String)>, String> {
    let config = local::config_dir()
        .ok_or("set XDG_CONFIG_HOME or HOME to locate the stats config")?
        .join("config.toml");
    github::read_repos(&config)
}

fn count_event(report: &mut Report, event: &Value) -> Result<(), String> {
    let signal = match event["signal"].as_str().ok_or("missing event signal")? {
        "session_start" => Some(Signal::SessionStart),
        "correction" if corrections::is_classifier(event) => Some(Signal::ClassifierCorrection),
        "correction" => Some(Signal::Correction),
        "failure_loop" => Some(Signal::FailureLoop),
        "compaction" => Some(Signal::Compaction),
        "session_end" | "session_usage" => {
            let Ok(tokens) = local::Tokens::deserialize(&event["tokens"]) else {
                return Ok(());
            };
            let tokens = match (event["harness"].as_str(), event["session_id"].as_str()) {
                (Some(harness), Some(session)) if event["eval"] != true => report
                    .token_snapshots
                    .entry((harness.into(), session.into()))
                    .or_default()
                    .advance(tokens),
                _ => tokens,
            };
            Some(Signal::Usage(tokens))
        }
        "vote" => None,
        _ => return Ok(()),
    };
    let timestamp = event["timestamp"]
        .as_u64()
        .ok_or("invalid event timestamp")?;
    if let Some(week) = report.week_mut(date::day_from_millis(timestamp)) {
        let Some(signal) = signal else {
            return week.count_vote(event);
        };
        let harness = event["harness"].as_str().ok_or("invalid event harness")?;
        let repository = match &event["repo"] {
            Value::Null => "",
            Value::String(name) => name,
            _ => return Err("invalid event repository".into()),
        };
        let harness = if event["eval"] == true {
            format!("{harness}-eval")
        } else if event["retro"] == true {
            format!("{harness}-retro")
        } else if event["delegated"] == true {
            format!("{harness}-delegated")
        } else {
            week.local.add(signal);
            harness.to_owned()
        };
        week.by_harness.entry(harness).or_default().add(signal);
        week.by_repository
            .entry(repository.into())
            .or_default()
            .add(signal);
    }
    Ok(())
}

fn count_rule(report: &mut Report, line: &str) -> Result<(), String> {
    if let Some(row) = ledger::Row::parse(line)?
        && row.is_tagged_event()
        && let Some(week) = report.week_mut(row.day)
    {
        *week.rule_counts.entry(row.rule.into()).or_default() += 1;
    }
    Ok(())
}

fn display_rate(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "-".into(), |number| format!("{number:.1}"))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "reporting averages and rates as floats"
)]
fn baseline_stats(rows: &[EvalRow]) -> Option<Value> {
    if rows.is_empty() {
        return None;
    }
    let runs = rows.iter().map(|row| row.runs as f64).sum::<f64>();
    let passed = rows.iter().map(|row| row.passed_items as f64).sum::<f64>();
    let items = rows.iter().map(|row| row.total_items as f64).sum::<f64>();
    let tokens = rows.iter().map(|row| row.tokens() as f64).sum::<f64>();
    let cost = rows.iter().map(|row| row.cost_usd).sum::<f64>();
    Some(json!({
        "pass_rate": (items > 0.0).then(|| passed / items),
        "mean_tokens": tokens / runs,
        "mean_cost_usd": cost / runs,
    }))
}

fn print_table(report: &Value) {
    let Some(weeks) = report["weeks"].as_array() else {
        return;
    };
    println!(
        "{:8} {:>8} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>6} {:>7} {:>7} {:>6} {:>7} {:>6}  Group",
        "Week",
        "Sessions",
        "Corrections",
        "Loops",
        "Compactions",
        "Input",
        "Cached",
        "Output",
        "Friction/10",
        "Merged",
        "Fix-ups",
        "Fix/PR",
        "CI",
        "Reverts",
        "Closed"
    );
    for week in weeks {
        let label = week["week"].as_str().unwrap_or_default();
        let github = &week["github"];
        print_local(label, &week["local"]);
        println!(
            " {:>11} {:>6} {:>7} {:>7} {:>6} {:>7} {:>6}  all",
            display_rate(&week["friction_per_10_sessions"]),
            display_count(&github["merged_prs"]),
            display_count(&github["fixup_commits"]),
            display_rate(&github["rework_rounds_per_merged_pr"]),
            display_count(&github["ci_failed_prs"]),
            display_count(&github["reverts"]),
            display_count(&github["closed_unmerged_prs"]),
        );
        for (key, group) in [("by_harness", "harness"), ("by_repository", "repo")] {
            if let Some(counts) = week[key].as_object() {
                for (name, local) in counts {
                    print_local("", local);
                    let name = if name.is_empty() {
                        "(outside Git)"
                    } else {
                        name
                    };
                    println!("{:57}  {group} {name:?}", "");
                }
            }
        }
        let baseline = &week["baseline"];
        if let Some(quality) = week.get("signal_quality") {
            println!(
                "  {}  {} / {} / {} / {}",
                SignalQuality::LABEL,
                quality["hook_corrections"],
                quality["mined_corrections"],
                quality["overlap"],
                quality["memory_misses"]
            );
        }
        if let (Some(tokens), Some(cost)) = (
            baseline["mean_tokens"].as_f64(),
            baseline["mean_cost_usd"].as_f64(),
        ) {
            let pass = baseline["pass_rate"]
                .as_f64()
                .map_or_else(|| "-".into(), |rate| format!("{:.1}%", rate * 100.0));
            println!("  Baseline {pass} pass, {tokens:.1} tokens and ${cost:.4} per run");
        }
        if let Some(counts) = week["rule_counts"].as_object() {
            for (rule, count) in counts {
                println!("  {rule}  {count}");
            }
        }
        if let Some(votes) = week["votes"].as_object().filter(|votes| !votes.is_empty()) {
            println!("  {:<12} {:>4} {:>4}", "Votes", "Up", "Down");
            for (rule, counts) in votes {
                println!(
                    "  {rule:<12} {:>4} {:>4}",
                    display_count(&counts["up"]),
                    display_count(&counts["down"])
                );
            }
        }
    }
}

fn print_local(week: &str, counts: &Value) {
    print!("{week:8} {:>8}", display_count(&counts["sessions"]));
    for signal in ["corrections", "failure_loops", "compactions"] {
        let count = display_count(&counts[signal]);
        let rate = display_rate(&counts["per_10_sessions"][signal]);
        print!(" {:>11}", format!("{count}/{rate}"));
    }
    for field in ["input", "cached_input", "output"] {
        print!(" {:>11}", display_count(&counts["tokens"][field]));
    }
}

fn display_count(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| "-".into(), |count| count.to_string())
}
