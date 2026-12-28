mod github;
mod infinitary;

use crate::{
    corrections, date,
    eval::{EvalRow, benchmark_history, qualified_corrections},
    ledger, local, self_mistakes,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;

#[derive(Default)]
struct Counts {
    sessions: u32,
    corrections: u32,
    classifier_corrections: u32,
    failure_loops: u32,
    self_mistakes: u32,
    compactions: u32,
    tokens: Option<local::Tokens>,
}

#[derive(Clone, Copy)]
enum Signal {
    SessionStart,
    Correction,
    ClassifierCorrection,
    FailureLoop,
    SelfMistake,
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
            Signal::SelfMistake => self.self_mistakes += 1,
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
            "self_mistakes": self.self_mistakes,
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
    prs: Vec<github::PullRequest>,
    infinitary: Option<Value>,
    origins: Option<Value>,
    rule_counts: BTreeMap<String, u32>,
    baseline: Vec<EvalRow>,
    signal_quality: Option<SignalQuality>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum GitHub {
    #[default]
    Disabled,
    Counted,
    Unavailable,
}

pub(crate) struct Report {
    first: u64,
    today: u64,
    weeks: Vec<Week>,
    github: GitHub,
    qualified_corrections: bool,
    control: Option<Value>,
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
            github: GitHub::default(),
            qualified_corrections: false,
            control: None,
            has_ledger: false,
            token_snapshots: BTreeMap::new(),
        })
    }

    fn week_mut(&mut self, day: u64) -> Option<&mut Week> {
        (self.first..=self.today)
            .contains(&day)
            .then(|| &mut self.weeks[((day - self.first) / 7) as usize])
    }

    pub(crate) fn into_json(self) -> Value {
        let weeks: Vec<_> = self
            .weeks
            .into_iter()
            .map(|week| {
                let grouped = |counts: &BTreeMap<String, Counts>| {
                    counts
                        .iter()
                        .map(|(name, counts)| (name.clone(), counts.json()))
                        .collect::<serde_json::Map<_, _>>()
                };
                let mut value = json!({
                    "week": week.name,
                    "local": week.local.json(),
                    "by_harness": grouped(&week.by_harness),
                    "by_repository": grouped(&week.by_repository),
                    "github": (self.github == GitHub::Counted).then(|| week.github.json()),
                    // Local friction alone would look like an improvement.
                    "friction_per_10_sessions": (self.github != GitHub::Unavailable).then(|| ratio(10.0 * (
                        f64::from(week.local.failure_loops)
                        + f64::from(if self.qualified_corrections { week.local.classifier_corrections } else { 0 })
                        + f64::from(week.github.ci_failed_prs) + f64::from(week.github.reverts)
                    ), week.local.sessions)),
                });
                if let Some(usage) = week.infinitary {
                    value["infinitary"] = usage;
                }
                if let Some(origins) = week.origins {
                    value["origins"] = origins;
                }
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
        let mut report = json!({"schema_version": 4, "weeks": weeks});
        if let Some(control) = self.control {
            report["control"] = control;
        }
        report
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
    let mut report = report(
        date::today()?,
        options.weeks,
        Path::new("."),
        &state,
        &BTreeSet::new(),
        std::iter::empty(),
        |_, _, _| Ok(()),
    )?;
    report.github = github::collect(&repos, &mut report).unwrap_or_else(|error| {
        eprintln!("GitHub counts are left out: {error}");
        GitHub::Unavailable
    });
    infinitary::attach(&mut report, &state);
    let output = report.into_json();
    let text = if options.json {
        format!("{output}\n")
    } else {
        let mut text = String::new();
        write_table(&mut text, &output).map_err(|error| format!("cannot format stats: {error}"))?;
        text
    };
    print(&text)
}

/// Prints a report. A reader such as `head` may close the pipe once it has enough.
fn print(text: &str) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(format!("cannot print stats: {error}"))
        }
        _ => Ok(()),
    }
}

/// Fails when GitHub does, so that a retro never publishes incomplete counts.
pub(crate) fn report<'a>(
    today: u64,
    weeks: usize,
    checkout: &Path,
    state: &Path,
    repos: &BTreeSet<(String, String)>,
    pending: impl Iterator<Item = &'a Value>,
    mut observe: impl FnMut(&str, &Value, bool) -> Result<(), String>,
) -> Result<Report, String> {
    let mut report = Report::new(today, weeks)?;
    report.qualified_corrections = qualified_corrections(state)?;
    let mut classifier_ids = BTreeSet::new();
    let mut count = |line: &str, event: &Value| {
        let identity = if corrections::is_classifier(event) {
            event["prompt_id"].as_str().map(|id| ("correction", id))
        } else if event["signal"] == self_mistakes::SIGNAL {
            event["turn_id"]
                .as_str()
                .map(|id| (self_mistakes::SIGNAL, id))
        } else {
            None
        };
        if identity.is_some_and(|(signal, id)| !classifier_ids.insert((signal, id.to_owned()))) {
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
    for event in pending {
        count(&event.to_string(), event)?;
    }
    report.has_ledger = local::read_lines(&checkout.join(ledger::PATH), false, |line| {
        count_rule(&mut report, line)
    })?;
    let benchmarks = benchmark_history(state, today)?;
    report.control = control_stats(&benchmarks.control);
    for (day, rows) in benchmarks.baselines {
        if let Some(week) = report.week_mut(day) {
            week.baseline = rows;
        }
    }
    report.github = github::collect(repos, &mut report)?;
    Ok(report)
}

pub(crate) fn repos() -> Result<BTreeSet<(String, String)>, String> {
    let config =
        local::config_path().ok_or("set XDG_CONFIG_HOME or HOME to locate the stats config")?;
    github::read_repos(&config)
}

fn count_event(report: &mut Report, event: &Value) -> Result<(), String> {
    let signal = match event["signal"].as_str().ok_or("missing event signal")? {
        "session_start" => Signal::SessionStart,
        "correction" if corrections::is_classifier(event) => Signal::ClassifierCorrection,
        "correction" => Signal::Correction,
        "failure_loop" => Signal::FailureLoop,
        self_mistakes::SIGNAL => Signal::SelfMistake,
        "compaction" => Signal::Compaction,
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
            Signal::Usage(tokens)
        }
        _ => return Ok(()),
    };
    let timestamp = event["timestamp"]
        .as_u64()
        .ok_or("invalid event timestamp")?;
    if let Some(week) = report.week_mut(date::day_from_millis(timestamp)) {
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

#[expect(
    clippy::cast_precision_loss,
    reason = "reporting input overhead as a percentage"
)]
fn control_stats(rows: &[EvalRow]) -> Option<Value> {
    let date = &rows.first()?.date;
    let counts = |candidate| {
        let arm = rows
            .iter()
            .filter(move |row| row.is_candidate() == candidate);
        json!({
            "passed": arm.clone().filter(|row| row.passed() == Some(true)).count(),
            "scenarios": arm.clone().count(),
            "invalid": arm.filter(|row| !row.fully_valid()).count(),
        })
    };
    let (pairs, remainder) = rows.as_chunks::<2>();
    let overhead = (remainder.is_empty()
        && pairs.iter().all(|pair| {
            pair[0].is_candidate()
                && !pair[1].is_candidate()
                && pair[0].scenario == pair[1].scenario
                && pair[0].runs == pair[1].runs
                && pair
                    .iter()
                    .all(|row| row.fully_valid() && row.input_tokens > 0)
        }))
    .then(|| {
        let (kaizen, none) = pairs.iter().fold((0.0, 0.0), |(kaizen, none), pair| {
            (
                kaizen + pair[0].input_tokens as f64,
                none + pair[1].input_tokens as f64,
            )
        });
        100.0 * (kaizen - none) / none
    });
    Some(json!({
        "date": date,
        "kaizen": counts(true),
        "none": counts(false),
        "input_token_overhead_percent": overhead,
    }))
}

fn write_control(out: &mut impl fmt::Write, control: &Value) -> fmt::Result {
    let Some(date) = control["date"].as_str() else {
        return Ok(());
    };
    let arm = |key: &str| {
        let arm = &control[key];
        let invalid = arm["invalid"].as_u64().unwrap_or_default();
        let qualifier = if invalid > 0 {
            format!(" ({invalid} invalid)")
        } else {
            String::new()
        };
        format!(
            "{key} {}/{} passed{qualifier}",
            arm["passed"], arm["scenarios"]
        )
    };
    let overhead = control["input_token_overhead_percent"]
        .as_f64()
        .map_or_else(
            || "input token overhead unavailable".into(),
            |percent| format!("{percent:+.1}% kaizen input tokens"),
        );
    writeln!(
        out,
        "  Control {date}  {} vs. {}, {overhead}",
        arm("kaizen"),
        arm("none")
    )?;
    Ok(())
}

fn write_table(out: &mut impl fmt::Write, report: &Value) -> fmt::Result {
    let Some(weeks) = report["weeks"].as_array() else {
        return Ok(());
    };
    writeln!(
        out,
        "{:8} {:>8} {:>11} {:>13} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11} {:>6} {:>7} {:>7} {:>6} {:>7} {:>6}  Group",
        "Week",
        "Sessions",
        "Corrections",
        "Self-mistakes",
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
    )?;
    for (index, week) in weeks.iter().enumerate() {
        let label = week["week"].as_str().unwrap_or_default();
        let github = &week["github"];
        write_local(out, label, &week["local"])?;
        writeln!(
            out,
            " {:>11} {:>6} {:>7} {:>7} {:>6} {:>7} {:>6}  all",
            display_rate(&week["friction_per_10_sessions"]),
            display_count(&github["merged_prs"]),
            display_count(&github["fixup_commits"]),
            display_rate(&github["rework_rounds_per_merged_pr"]),
            display_count(&github["ci_failed_prs"]),
            display_count(&github["reverts"]),
            display_count(&github["closed_unmerged_prs"]),
        )?;
        for (key, group) in [("by_harness", "harness"), ("by_repository", "repo")] {
            if let Some(counts) = week[key].as_object() {
                for (name, local) in counts {
                    write_local(out, "", local)?;
                    let name = if name.is_empty() {
                        "(outside Git)"
                    } else {
                        name
                    };
                    writeln!(out, "{:57}  {group} {name:?}", "")?;
                }
            }
        }
        let baseline = &week["baseline"];
        if let Some(quality) = week.get("signal_quality") {
            writeln!(
                out,
                "  {}  {} / {} / {} / {}",
                SignalQuality::LABEL,
                quality["hook_corrections"],
                quality["mined_corrections"],
                quality["overlap"],
                quality["memory_misses"]
            )?;
        }
        if let (Some(tokens), Some(cost)) = (
            baseline["mean_tokens"].as_f64(),
            baseline["mean_cost_usd"].as_f64(),
        ) {
            let pass = baseline["pass_rate"]
                .as_f64()
                .map_or_else(|| "-".into(), |rate| format!("{:.1}%", rate * 100.0));
            writeln!(
                out,
                "  Baseline {pass} pass, {tokens:.1} tokens and ${cost:.4} per run"
            )?;
        }
        if index + 1 == weeks.len() {
            write_control(out, &report["control"])?;
        }
        infinitary::write(out, week)?;
        if let Some(counts) = week["rule_counts"].as_object() {
            for (rule, count) in counts {
                writeln!(out, "  {rule}  {count}")?;
            }
        }
    }
    Ok(())
}

fn write_local(out: &mut impl fmt::Write, week: &str, counts: &Value) -> fmt::Result {
    write!(out, "{week:8} {:>8}", display_count(&counts["sessions"]))?;
    for signal in ["corrections", "failure_loops", "compactions"] {
        let count = display_count(&counts[signal]);
        let rate = display_rate(&counts["per_10_sessions"][signal]);
        write!(out, " {:>11}", format!("{count}/{rate}"))?;
        if signal == "corrections" {
            write!(out, " {:>13}", display_count(&counts["self_mistakes"]))?;
        }
    }
    for field in ["input", "cached_input", "output"] {
        write!(out, " {:>11}", display_count(&counts["tokens"][field]))?;
    }
    Ok(())
}

fn display_count(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| "-".into(), |count| count.to_string())
}
