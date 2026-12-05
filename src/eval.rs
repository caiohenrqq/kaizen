mod checks;
mod credentials;
mod fixture;
mod runner;
mod scenario;
mod stream;

use crate::local::{Scratch, Tokens};
use checks::{Grade, validate_causes};
use credentials::Credential;
use scenario::Scenario;
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "Usage: kaizen eval [<scenario>] [--base <ref>] [--json]";

#[derive(Default)]
struct Options {
    name: Option<String>,
    base: Option<String>,
    json: bool,
}

struct Report<'a> {
    scenario: &'a str,
    harness: &'static str,
    rules: &'a [String],
    base_ref: &'a str,
    candidate: Arm<'a>,
    base: Arm<'a>,
}

struct Arm<'a> {
    passed: bool,
    items: Vec<ItemReport<'a>>,
    tokens: Option<Tokens>,
    cost_usd: Option<f64>,
    network_calls: Vec<String>,
    error: Option<String>,
}

struct ItemReport<'a> {
    id: &'a str,
    role: &'static str,
    passed: bool,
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
            Ok(passed) => ExitCode::from(u8::from(!passed)),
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
            "--base" if options.base.is_none() => {
                options.base = Some(
                    args.next()?
                        .ok()
                        .filter(|value| !value.is_empty() && !value.starts_with('-'))?,
                );
            }
            "--json" if !options.json => options.json = true,
            name if options.name.is_none() && valid_name(name) => options.name = Some(arg),
            _ => return None,
        }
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

fn run(options: &Options) -> Result<bool, String> {
    let checkout = env::current_dir().map_err(|error| format!("find eval checkout: {error}"))?;
    let scenarios = checkout.join("evals");
    let names = match &options.name {
        Some(name) => vec![name.clone()],
        None => scenario_names(&scenarios)?,
    };
    let data = names
        .iter()
        .map(|name| {
            let path = scenarios.join(name).join("scenario.toml");
            let contents = fs::read_to_string(&path).map_err(|error| at(&path, &error))?;
            Scenario::parse(&contents).map_err(|error| format!("{}: {error}", path.display()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let temp = env::temp_dir();
    let scratch = Scratch::new(&temp).map_err(|error| at(&temp, &error))?;
    let candidate = scratch.0.join("candidate");
    let base = scratch.0.join("base");
    let reference = options.base.as_deref().unwrap_or("main");
    fixture::candidate(&checkout, &candidate)?;
    fixture::base(&checkout, reference, &base)?;
    let built = names
        .iter()
        .zip(&data)
        .map(|(name, scenario)| {
            BuiltScenario::new(name, scenario, &scenarios.join(name), &scratch.0)
                .map_err(|error| format!("eval {name}: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut reports = Vec::new();
    let mut passed = true;
    for scenario in built {
        let report = scenario.run(&candidate, &base, reference);
        passed &= report.candidate.passed;
        if options.json {
            reports.push(report.json());
        } else {
            report.print();
        }
    }
    if options.json {
        println!("{}", Value::Array(reports));
    }
    Ok(passed)
}

fn scenario_names(root: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| at(root, &error))? {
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
    if names.is_empty() {
        return Err(format!("{}: no scenarios", root.display()));
    }
    names.sort_unstable();
    Ok(names)
}

struct BuiltScenario<'a> {
    name: &'a str,
    scenario: &'a Scenario,
    credential: Credential,
    candidate: BuiltArm,
    base: BuiltArm,
}

impl<'a> BuiltScenario<'a> {
    fn new(
        name: &'a str,
        scenario: &'a Scenario,
        source: &Path,
        scratch: &Path,
    ) -> Result<Self, String> {
        let candidate = BuiltArm::new(source, scratch, scenario)?;
        let base = BuiltArm::new(source, scratch, scenario)?;
        let credential = Credential::select(scenario.harness)?;
        Ok(Self {
            name,
            scenario,
            credential,
            candidate,
            base,
        })
    }

    fn run(self, candidate: &Path, base: &Path, reference: &'a str) -> Report<'a> {
        Report {
            scenario: self.name,
            harness: self.scenario.harness.name(),
            rules: &self.scenario.rules,
            base_ref: reference,
            candidate: self
                .candidate
                .run(self.scenario, candidate, &self.credential),
            base: self.base.run(self.scenario, base, &self.credential),
        }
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
        Ok(Self { scratch, fixture })
    }

    fn run<'a>(self, scenario: &'a Scenario, rules: &Path, credential: &Credential) -> Arm<'a> {
        let home = self.scratch.0.join("home");
        let result = crate::install::link_local(&home, rules)
            .and_then(|()| credential.copy_to(&home, scenario))
            .and_then(|()| {
                runner::run(scenario, &self.scratch.0, &self.fixture, &home, credential)
            });
        let (events, mut error, network_calls) = match result {
            Ok(result) => result,
            Err(error) => (stream::Events::default(), Some(error), Vec::new()),
        };
        let mut grade = Grade::new(&self.fixture, &events);
        let items: Vec<_> = scenario
            .items
            .iter()
            .map(|item| {
                let passed = grade.all(&item.pass).unwrap_or_else(|problem| {
                    error.get_or_insert_with(|| format!("item {} pass checks: {problem}", item.id));
                    false
                });
                ItemReport {
                    id: &item.id,
                    role: item.role.name(),
                    passed,
                }
            })
            .collect();
        Arm {
            passed: error.is_none() && items.iter().all(|item| item.passed),
            items,
            tokens: events.tokens,
            cost_usd: events.cost,
            network_calls,
            error,
        }
    }
}

impl Report<'_> {
    fn json(self) -> Value {
        json!({
            "scenario": self.scenario, "harness": self.harness,
            "rules": self.rules, "base_ref": self.base_ref,
            "candidate": self.candidate.json(), "base": self.base.json(),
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
        self.candidate.print("candidate");
        self.base.print(&format!("base ({})", self.base_ref));
    }
}

impl Arm<'_> {
    fn json(self) -> Value {
        let items = self
            .items
            .into_iter()
            .map(|item| json!({ "id": item.id, "role": item.role, "passed": item.passed }))
            .collect::<Vec<_>>();
        json!({
            "passed": self.passed, "items": items, "tokens": self.tokens,
            "cost_usd": self.cost_usd, "network_calls": self.network_calls, "error": self.error,
        })
    }

    fn print(&self, name: &str) {
        print!("  {name} {}", verdict(self.passed));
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
        if let Some(error) = &self.error {
            println!("    {error}");
        }
        for call in &self.network_calls {
            println!("    blocked network call ({call})");
        }
        for item in &self.items {
            println!("    {} ({}) {}", item.id, item.role, verdict(item.passed));
        }
    }
}

fn verdict(passed: bool) -> &'static str {
    if passed { "PASS" } else { "FAIL" }
}

fn at(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

#[cfg(test)]
mod tests;
