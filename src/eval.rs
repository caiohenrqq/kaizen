mod baseline;
mod checks;
mod corrections;
mod credentials;
mod fixture;
mod gate;
mod history;
mod runner;
mod scenario;
mod self_mistakes;
mod stream;
mod trial;

pub(crate) use baseline::{baseline_names, run_baseline};
pub(crate) use corrections::qualified_corrections;
pub(crate) use gate::Gate;
pub(crate) use history::{EvalRow, benchmark_history};
use history::{History, Kind};
pub(crate) use self_mistakes::qualified as qualified_self_mistakes;
pub(crate) use trial::{PairOutcome, TrialHistory, rule_hash};

use crate::{
    hook::Harness,
    local::{Scratch, Tokens},
};
use checks::{Grade, validate_causes};
use credentials::Credential;
use scenario::{Role, Scenario};
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: kaizen eval [<scenario>] [--harness claude|codex] [--base <ref>] [--runs <1-5>] [--budget-usd <amount>] [--json]\n       kaizen eval --baseline [--control none | --scheduled] [--runs <1-5>] [--json]\n       kaizen eval --corrections [--runs <1-5>] [--json]\n       kaizen eval --self-mistakes [--runs <1-5>] [--budget-usd <amount>] [--json]";

#[derive(Default)]
struct Options {
    name: Option<String>,
    base: Option<String>,
    harness: Option<Harness>,
    json: bool,
    mode: Option<EvalMode>,
    control: Option<Control>,
    runs: Option<usize>,
    budget_usd: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvalMode {
    Baseline,
    Corrections,
    SelfMistakes,
}

enum Control {
    NoKaizen,
    Scheduled,
}

struct Report<'a> {
    scenario: &'a str,
    harness: &'static str,
    rules: &'a [String],
    base_ref: &'a str,
    runs: usize,
    candidate: Arm<'a>,
    base: Arm<'a>,
}

#[derive(Default)]
struct Arm<'a> {
    models: std::collections::BTreeSet<String>,
    configs: std::collections::BTreeSet<String>,
    contexts: std::collections::BTreeSet<String>,
    harness: Option<Harness>,
    items: Vec<ItemReport<'a>>,
    tokens: Option<Tokens>,
    cost_usd: Option<f64>,
    network_calls: Vec<String>,
    advisories: runner::AdvisoryCounts,
    skills_loaded: usize,
    errors: Vec<Option<String>>,
    elapsed: Duration,
}

struct ItemReport<'a> {
    id: &'a str,
    role: &'static str,
    passed: usize,
    failed_checks_by_run: Vec<Option<Vec<String>>>,
}

impl ItemReport<'_> {
    fn failed_checks(&self) -> impl Iterator<Item = &String> {
        self.failed_checks_by_run.iter().flatten().flatten()
    }
}

pub(crate) fn command(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = args.by_ref().peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        args.next();
        if args.next().is_none() {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
    } else if let Some(options) = parse(args) {
        return match run(&options) {
            Ok(Some(passed)) => ExitCode::from(u8::from(!passed)),
            Ok(None) => ExitCode::from(2),
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn parse(args: impl Iterator<Item = OsString>) -> Option<Options> {
    let mut options = Options::default();
    let mut args = args.map(OsString::into_string);
    while let Some(arg) = args.next() {
        let arg = arg.ok()?;
        match arg.as_str() {
            "--harness" if options.harness.is_none() => {
                options.harness = Some(Harness::from_name(&args.next()?.ok()?)?);
            }
            "--base" if options.base.is_none() => {
                options.base = Some(
                    args.next()?
                        .ok()
                        .filter(|value| !value.is_empty() && !value.starts_with('-'))?,
                );
            }
            "--runs" if options.runs.is_none() => {
                options.runs = Some(
                    args.next()?
                        .ok()?
                        .parse()
                        .ok()
                        .filter(|runs| (1..=5).contains(runs))?,
                );
            }
            "--budget-usd" if options.budget_usd.is_none() => {
                options.budget_usd = Some(
                    args.next()?
                        .ok()?
                        .parse::<f64>()
                        .ok()
                        .filter(|amount| amount.is_finite() && *amount >= 0.0)?,
                );
            }
            "--control" if options.control.is_none() && args.next()?.ok()? == "none" => {
                options.control = Some(Control::NoKaizen);
            }
            "--scheduled" if options.control.is_none() => {
                options.control = Some(Control::Scheduled);
            }
            "--baseline" if options.mode.is_none() => options.mode = Some(EvalMode::Baseline),
            "--corrections" if options.mode.is_none() => options.mode = Some(EvalMode::Corrections),
            "--self-mistakes" if options.mode.is_none() => {
                options.mode = Some(EvalMode::SelfMistakes);
            }
            "--json" if !options.json => options.json = true,
            name if options.name.is_none() && valid_name(name) => options.name = Some(arg),
            _ => return None,
        }
    }
    if options.mode.is_some()
        && (options.name.is_some() || options.base.is_some() || options.harness.is_some())
        || matches!(
            options.mode,
            Some(EvalMode::Baseline | EvalMode::Corrections)
        ) && options.budget_usd.is_some()
        || options.control.is_some() && options.mode != Some(EvalMode::Baseline)
    {
        return None;
    }
    Some(options)
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn run(options: &Options) -> Result<Option<bool>, String> {
    let checkout = env::current_dir().map_err(|error| format!("find eval checkout: {error}"))?;
    if options.mode == Some(EvalMode::Corrections) {
        return corrections::run(&checkout, options.runs.unwrap_or(1), options.json).map(Some);
    }
    if options.mode == Some(EvalMode::SelfMistakes) {
        return self_mistakes::run(
            &checkout,
            options.runs.unwrap_or(1),
            options.budget_usd.unwrap_or(1.0),
            options.json,
        )
        .map(Some);
    }
    if options.mode == Some(EvalMode::Baseline) {
        return baseline::standalone(&checkout, options);
    }
    let scenarios = checkout.join("evals");
    let names = match &options.name {
        Some(name) => vec![name.clone()],
        None => scenario_names(&scenarios)?,
    };
    if names.is_empty() {
        return Err(format!("{}: no scenarios", scenarios.display()));
    }
    let mut data = Vec::with_capacity(names.len());
    for name in &names {
        data.push(load(&scenarios, name, options.harness)?);
    }
    if options.budget_usd.is_some() && data.iter().any(|s| s.harness != Harness::Claude) {
        return Err("--budget-usd requires Claude scenarios, which report dollar costs".into());
    }
    let temp = env::temp_dir();
    let scratch = Scratch::new(&temp).map_err(|error| at(&temp, &error))?;
    let candidate = scratch.0.join("candidate");
    let base = scratch.0.join("base");
    let reference = options.base.as_deref().unwrap_or("main");
    fixture::candidate(&checkout, &candidate)?;
    fixture::base(&checkout, reference, &base)?;
    let mut built = Vec::with_capacity(names.len());
    for (name, scenario) in names.iter().zip(&data) {
        built.push(BuiltScenario::new(
            name,
            scenario,
            &scenarios.join(name),
            &scratch.0,
            2,
        )?);
    }
    let history = History::local(&checkout, Kind::Compare)?;
    let mut reports = Vec::new();
    let mut outcome = Some(true);
    let sources = [Source::snapshot(&candidate), Source::snapshot(&base)];
    let arm_sources = sources.each_ref().map(Some);
    let mut budget = Budget(options.budget_usd.unwrap_or(f64::INFINITY));
    let runs = options.runs.unwrap_or(1);
    for (first, (name, scenario)) in built.into_iter().zip(names.iter().zip(&data)) {
        let mut pair = Pair::new(scenario);
        first.run(&arm_sources, &checkout, &mut budget, &mut pair.0);
        let execution = (1..runs).try_for_each(|_| {
            if budget.permits(scenario) {
                let next =
                    BuiltScenario::new(name, scenario, &scenarios.join(name), &scratch.0, 2)?;
                next.run(&arm_sources, &checkout, &mut budget, &mut pair.0);
            }
            Ok::<(), String>(())
        });
        history.append_pair(name, Some(reference), scenario, &sources, &pair)?;
        execution?;
        let [candidate, base] = pair.0;
        let report = Report {
            scenario: name,
            harness: scenario.harness.name(),
            rules: &scenario.rules,
            base_ref: reference,
            runs,
            candidate,
            base,
        };
        outcome = combine(outcome, report.candidate.passed(), true);
        outcome = combine(outcome, report.base.passed(), false);
        if report.candidate.skipped(runs) + report.base.skipped(runs) > 0 {
            outcome = outcome.map(|_| false);
        }
        if options.json {
            reports.push(report.json());
        } else {
            report.print();
        }
    }
    if options.json {
        println!("{}", Value::Array(reports));
    }
    Ok(outcome)
}

fn load(root: &Path, name: &str, harness: Option<Harness>) -> Result<Scenario, String> {
    let path = root.join(name).join("scenario.toml");
    let contents = fs::read_to_string(&path).map_err(|error| at(&path, &error))?;
    Scenario::parse_with_harness(&contents, harness)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn scenario_names(root: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
        Err(error) => return Err(at(root, &error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| at(root, &error))?;
        if entry
            .file_type()
            .map_err(|error| at(&entry.path(), &error))?
            .is_dir()
        {
            let name = entry
                .file_name()
                .into_string()
                .ok()
                .filter(|name| valid_name(name))
                .ok_or_else(|| format!("{}: invalid scenario name", entry.path().display()))?;
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

struct Source {
    rules: PathBuf,
    skills: PathBuf,
}

impl Source {
    fn snapshot(root: &Path) -> Self {
        Self {
            rules: root.join(crate::check::RULES),
            skills: root.join(crate::install::SKILLS),
        }
    }
}

struct BuiltScenario<'a> {
    scenario: &'a Scenario,
    credential: Credential,
    arms: Vec<BuiltArm>,
}

impl<'a> BuiltScenario<'a> {
    fn new(
        name: &str,
        scenario: &'a Scenario,
        source: &Path,
        scratch: &Path,
        count: usize,
    ) -> Result<Self, String> {
        let build = || {
            BuiltArm::new(source, scratch, scenario)
                .map_err(|error| format!("eval {name}: {error}"))
        };
        let arms = (0..count).map(|_| build()).collect::<Result<_, _>>()?;
        let credential = Credential::select(scenario.harness)?;
        Ok(Self {
            scenario,
            credential,
            arms,
        })
    }

    fn run(
        self,
        sources: &[Option<&Source>],
        checkout: &Path,
        budget: &mut Budget,
        results: &mut [Arm<'a>],
    ) {
        for (index, ((arm, source), result)) in
            self.arms.into_iter().zip(sources).zip(results).enumerate()
        {
            if !budget.permits(self.scenario) {
                break;
            }
            let start = Instant::now();
            let cost = arm.run(
                self.scenario,
                *source,
                &self.credential,
                checkout,
                result,
                index == 0,
            );
            result.elapsed += start.elapsed();
            budget.charge(self.scenario.harness, cost);
        }
    }
}

const RETRO_BUDGET_USD: f64 = 3.0;

pub(crate) struct Budget(f64);

impl Budget {
    pub(crate) fn retro() -> Self {
        Self(RETRO_BUDGET_USD)
    }

    pub(crate) fn remaining(&self) -> f64 {
        self.0.max(0.0)
    }

    pub(crate) fn remaining_retro(amount: f64) -> Result<Self, String> {
        if (0.0..=RETRO_BUDGET_USD).contains(&amount) {
            Ok(Self(amount))
        } else {
            Err("invalid remaining retro eval budget".into())
        }
    }

    fn limited(&self) -> bool {
        self.0.is_finite()
    }

    fn permits(&mut self, scenario: &Scenario) -> bool {
        if self.0 <= 0.0
            || (scenario.harness == Harness::Claude
                && scenario.budget > self.0 + f64::EPSILON * RETRO_BUDGET_USD)
        {
            self.0 = 0.0;
            return false;
        }
        true
    }

    fn charge(&mut self, harness: Harness, cost: Option<f64>) {
        if self.limited() && harness == Harness::Claude {
            self.0 = cost.map_or(0.0, |cost| self.0 - cost);
        }
    }
}

struct Pair<'a>([Arm<'a>; 2]);

impl<'a> Pair<'a> {
    fn new(scenario: &'a Scenario) -> Self {
        Self(std::array::from_fn(|_| Arm::new(scenario)))
    }
}

impl<'a> Arm<'a> {
    fn new(scenario: &'a Scenario) -> Self {
        Self {
            harness: Some(scenario.harness),
            items: scenario
                .items
                .iter()
                .map(|item| ItemReport {
                    id: &item.id,
                    role: item.role.name(),
                    passed: 0,
                    failed_checks_by_run: Vec::new(),
                })
                .collect(),
            ..Self::default()
        }
    }

    fn finish_run(&mut self, error: Option<String>) {
        if error.is_some() {
            for item in &mut self.items {
                item.failed_checks_by_run.push(None);
            }
        }
        self.errors.push(error);
    }
}

struct BuiltArm {
    scratch: Scratch,
    fixture: PathBuf,
}

impl BuiltArm {
    fn new(source: &Path, scratch: &Path, scenario: &Scenario) -> Result<Self, String> {
        let scratch = Scratch::new(scratch).map_err(|error| at(scratch, &error))?;
        let fixture = scratch.0.join("fixture");
        fixture::build(source, &fixture)?;
        validate_causes(scenario, &fixture)?;
        runner::install_shims(source, &scratch.0.join("bin"))?;
        Ok(Self { scratch, fixture })
    }

    fn run<'a>(
        self,
        scenario: &'a Scenario,
        source: Option<&Source>,
        credential: &Credential,
        checkout: &Path,
        report: &mut Arm<'a>,
        candidate: bool,
    ) -> Option<f64> {
        let home = self.scratch.0.join("home");
        let result = match source {
            Some(source) => crate::install::link_local(&home, &source.rules, &source.skills),
            None => fixture::empty_control(&home),
        }
        .and_then(|()| credential.copy_to(&home, scenario))
        .and_then(|()| {
            let snapshot = crate::hook::config::snapshot(
                scenario.harness,
                &home,
                &scenario.harness.config_dir(&home),
                &self.fixture,
                &self.fixture,
                None,
            )
            .map_err(|error| at(&self.fixture, &error))?;
            report.configs.insert(snapshot.hash);
            report.contexts.insert(snapshot.context);
            runner::run(
                scenario,
                &self.scratch.0,
                &self.fixture,
                &home,
                credential,
                checkout,
                if candidate { &scenario.advisories } else { &[] },
            )
        });
        let runner::Run {
            events,
            error,
            network_calls,
            advisories,
        } = match result {
            Ok(run) => run,
            Err(error) => {
                report.finish_run(Some(error));
                return None;
            }
        };
        if events.metadata.models.is_empty() {
            report.models.insert(String::new());
        } else {
            report.models.extend(events.metadata.models.iter().cloned());
        }
        if let Some(tokens) = events.tokens {
            report
                .tokens
                .get_or_insert_with(Tokens::default)
                .add(tokens);
        }
        if let Some(cost) = events.cost {
            *report.cost_usd.get_or_insert(0.0) += cost;
        }
        report.network_calls.extend(network_calls);
        report.advisories.fired += advisories.fired;
        report.advisories.stop_no_trigger += advisories.stop_no_trigger;
        report.advisories.stop_hook_active += advisories.stop_hook_active;
        report.skills_loaded += usize::from(
            scenario.harness == Harness::Claude && events.loaded_any_skill(&scenario.skills),
        );
        let error = error.or_else(|| self.grade(scenario, &events, report).err());
        report.finish_run(error);
        events.cost
    }

    fn grade(
        &self,
        scenario: &Scenario,
        events: &stream::Events,
        report: &mut Arm<'_>,
    ) -> Result<(), String> {
        let mut grade = Grade::new(&self.fixture, events);
        let mut failed = Vec::with_capacity(scenario.items.len());
        for item in &scenario.items {
            let mut checks = Vec::new();
            for check in &item.pass {
                if !grade
                    .check(check)
                    .map_err(|error| format!("item {} pass checks: {error}", item.id))?
                {
                    checks.push(check.to_string());
                }
            }
            failed.push(checks);
        }
        for (item, checks) in report.items.iter_mut().zip(failed) {
            item.passed += usize::from(checks.is_empty());
            item.failed_checks_by_run.push(Some(checks));
        }
        Ok(())
    }
}

impl Report<'_> {
    fn json(self) -> Value {
        json!({
            "scenario": self.scenario, "harness": self.harness,
            "rules": self.rules, "base_ref": self.base_ref,
            "candidate": self.candidate.json(self.runs), "base": self.base.json(self.runs),
        })
    }

    fn print(&self) {
        println!(
            "{} ({}, rules {})",
            self.scenario,
            self.harness,
            if self.rules.is_empty() {
                "none".into()
            } else {
                self.rules.join(", ")
            }
        );
        self.candidate.print("candidate", self.runs);
        self.base
            .print(&format!("base ({})", self.base_ref), self.runs);
    }
}

impl Arm<'_> {
    fn invalid(&self) -> usize {
        self.errors.iter().flatten().count()
    }

    fn passed(&self) -> Option<bool> {
        let runs = self.errors.len();
        let invalid = self.invalid();
        (runs > invalid).then(|| invalid == 0 && self.items.iter().all(|item| item.passed == runs))
    }

    fn skipped(&self, requested: usize) -> usize {
        requested - self.errors.len()
    }

    fn json(self, requested: usize) -> Value {
        let skipped = self.skipped(requested);
        let passed = self.passed().map(|passed| passed && skipped == 0);
        let invalid = self.invalid();
        let valid = self.errors.len() - invalid;
        let items = self
            .items
            .iter()
            .map(|item| {
                let mut failed_checks = Vec::new();
                for check in item.failed_checks() {
                    if !failed_checks.contains(&check) {
                        failed_checks.push(check);
                    }
                }
                json!({
                    "id": item.id, "role": item.role, "passed": item.passed, "valid": valid,
                    "failed_checks": failed_checks,
                    "failed_checks_by_run": item.failed_checks_by_run,
                })
            })
            .collect::<Vec<_>>();
        let mut errors = Vec::with_capacity(self.errors.len());
        for error in self.errors {
            errors.push(error.map_or(Value::Null, Value::String));
        }
        json!({
            "passed": passed, "items": items, "tokens": self.tokens, "invalid_runs": invalid, "skipped_runs": skipped,
            "cost_usd": self.cost_usd, "network_calls": self.network_calls, "errors": Value::Array(errors),
            "advisories_fired": self.advisories.fired,
            "skills_loaded": self.skills_loaded,
            "stop_advisory_skips": {
                "no_trigger": self.advisories.stop_no_trigger,
                "stop_hook_active": self.advisories.stop_hook_active,
            },
        })
    }

    fn print(&self, name: &str, requested: usize) {
        let invalid = self.invalid();
        let valid = self.errors.len() - invalid;
        let skipped = self.skipped(requested);
        let arm_status = if skipped == requested {
            "skipped"
        } else {
            arm_verdict(self.passed().map(|passed| passed && skipped == 0))
        };
        print!("  {name} {arm_status} ({invalid} invalid runs)");
        if skipped > 0 {
            print!(" ({skipped} runs skipped by budget)");
        }
        if let Some(tokens) = self.tokens {
            print!(
                " ({} input, {} cached input, {} output tokens)",
                tokens.input, tokens.cached_input, tokens.output
            );
        } else {
            print!(" (token usage unavailable)");
        }
        if let Some(cost) = self.cost_usd {
            print!(" ${cost}");
        }
        println!();
        println!(
            "    advisories_fired: {} (Stop skips: {} no trigger, {} stop_hook_active)",
            self.advisories.fired,
            self.advisories.stop_no_trigger,
            self.advisories.stop_hook_active,
        );
        println!("    skills_loaded: {}", self.skills_loaded);
        for (index, error) in self.errors.iter().enumerate() {
            if let Some(error) = error {
                println!("    run {}: {error}", index + 1);
            }
        }
        for call in &self.network_calls {
            println!("    blocked network call ({call})");
        }
        for item in &self.items {
            println!(
                "    {} ({}) {} {}/{}",
                item.id,
                item.role,
                if valid == 0 {
                    "UNSCORED"
                } else {
                    verdict(item.passed == valid)
                },
                item.passed,
                valid
            );
            for (index, checks) in item.failed_checks_by_run.iter().enumerate() {
                for check in checks.iter().flatten() {
                    println!("      run {} failed {check}", index + 1);
                }
            }
        }
    }
}

fn combine(outcome: Option<bool>, arm: Option<bool>, candidate: bool) -> Option<bool> {
    let passed = arm?;
    outcome.map(|outcome| outcome && (passed || !candidate))
}

fn arm_verdict(passed: Option<bool>) -> &'static str {
    passed.map_or("invalid", verdict)
}

fn verdict(passed: bool) -> &'static str {
    if passed { "PASS" } else { "FAIL" }
}

fn at(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

#[cfg(test)]
mod tests;
