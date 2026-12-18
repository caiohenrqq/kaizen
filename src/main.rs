mod check;
mod claude_result;
mod corrections;
mod date;
mod eval;
mod git;
mod hook;
mod hotfix;
mod install;
mod ledger;
mod local;
mod release_binary;
mod retro;
mod scrub;
mod self_mistakes;
mod stats;
mod transcript;

use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

const HELP: &str = concat!(
    env!("CARGO_PKG_DESCRIPTION"),
    "\n\nUsage: kaizen [OPTIONS] [COMMAND]

Commands:
  check <FILE>                             Validate a shared rules file
  check --skills                           Validate local skills and check upstream names
  check --core-unchanged <BASE>            Validate rules and compare Core with BASE
  eval [<scenario>] [--harness claude|codex] [--base <ref>] [--runs <1-5>] [--budget-usd <amount>] [--json] Compare agent behavior with a base ref
  eval --corrections [--runs <1-5>] [--json] Score the correction classifier
  eval --self-mistakes [--runs <1-5>] [--budget-usd <amount>] [--json] Score the self-mistake classifier
  eval --baseline [--control none | --scheduled] [--runs <1-5>] [--json] Run the weekly benchmark
  hook <EVENT>                             Capture a local hook signal from stdin
  hotfix --rule <ID> --evidence <SUMMARY>  Submit a rule trial from this checkout
  install [--plan]                         Set up shared rules, skills, hooks, and timers
  record --pr <n> --signal <key>            Record a manual change for the retro to grade
  retro [--dry-run | --daily]               Review evidence and release weekly rule changes
  stats [--weeks N] [--json]               Count weekly friction from local events and GitHub

Options:
  -h, --help     Print help
  -V, --version  Print version"
);

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let option = args.next().unwrap_or_else(|| "--help".into());
    if option == "hook" {
        let selector = args.next().filter(|_| args.next().is_none());
        hook::run(selector.as_deref().and_then(OsStr::to_str));
        return ExitCode::SUCCESS;
    }
    let result = match option.to_str() {
        Some("eval") => return eval::command(args),
        Some("hotfix") => hotfix::run(args),
        Some("record") => retro::record(args),
        Some("stats") => {
            let Some(options) = stats::parse(args) else {
                return unexpected_arguments();
            };
            stats::run(&options)
        }
        _ => {
            let Some(result) = fixed_command(option.to_str(), args) else {
                return unexpected_arguments();
            };
            result
        }
    };
    if let Err(error) = result {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn unexpected_arguments() -> ExitCode {
    eprintln!("Unexpected arguments. Run 'kaizen --help' for usage.");
    ExitCode::from(2)
}

fn fixed_command(
    option: Option<&str>,
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<Result<(), String>> {
    let argument = args.next();
    Some(match (option, argument.as_deref(), args.next()) {
        (Some("-h" | "--help"), None, None) => {
            println!("{HELP}");
            Ok(())
        }
        (Some("-V" | "--version"), None, None) => {
            println!("kaizen {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        (Some("check"), Some(flag), None) if flag == "--skills" => check::skills::run(),
        (Some("check"), Some(path), None) if path != "--core-unchanged" => check::run(path),
        (Some("check"), Some(flag), Some(base))
            if flag == "--core-unchanged" && args.next().is_none() =>
        {
            base.to_str()
                .ok_or_else(|| "invalid Core comparison ref".into())
                .and_then(check::run_core)
        }
        (Some("retro"), None, None) => retro::run(retro::Mode::Publish),
        (Some("retro"), Some(flag), None) if flag == "--dry-run" => retro::run(retro::Mode::DryRun),
        (Some("retro"), Some(flag), None) if flag == "--daily" => retro::run(retro::Mode::Daily),
        (Some("retro"), Some(flag), None) if flag == "-h" || flag == "--help" => {
            println!("Usage: kaizen retro [--dry-run | --daily]");
            Ok(())
        }
        (Some("install"), None, None) => install::run(false),
        (Some("install"), Some(flag), None) if flag == "--plan" => install::run(true),
        (Some("install"), Some(flag), None) if flag == "-h" || flag == "--help" => {
            println!(
                "Usage: kaizen install [--plan]\n\nRun from the checkout root.\n\n  --plan  Show changes without applying them"
            );
            Ok(())
        }
        _ => return None,
    })
}
