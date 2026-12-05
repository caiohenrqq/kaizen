mod check;
mod date;
mod git;
mod hook;
mod hotfix;
mod install;
mod local;
mod scrub;

use std::env;
use std::process::ExitCode;

const HELP: &str = concat!(
    env!("CARGO_PKG_DESCRIPTION"),
    "\n\nUsage: kaizen [OPTIONS] [COMMAND]

Commands:
  check <FILE>                             Validate a shared rules file
  check --core-unchanged <BASE>            Validate rules and compare Core with BASE
  hook <EVENT>                             Capture a local hook signal from stdin
  hotfix --rule <ID> --evidence <SUMMARY>  Submit a rule trial from this checkout
  install [--plan]                         Set up shared rules, skills, and capture hooks

Options:
  -h, --help     Print help
  -V, --version  Print version"
);

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let option = args.next().unwrap_or_else(|| "--help".into());
    if option == "hook" {
        if let (Some(event), None) = (args.next(), args.next())
            && let Some(event) = event.to_str()
        {
            hook::run(event);
        }
        return ExitCode::SUCCESS;
    }
    let argument = args.next();
    let result = match (option.to_str(), argument.as_deref(), args.next()) {
        (Some("-h" | "--help"), None, None) => {
            println!("{HELP}");
            Ok(())
        }
        (Some("-V" | "--version"), None, None) => {
            println!("kaizen {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        (Some("check"), Some(path), None) if path != "--core-unchanged" => check::run(path),
        (Some("check"), Some(flag), Some(base))
            if flag == "--core-unchanged" && args.next().is_none() =>
        {
            base.to_str()
                .ok_or_else(|| "invalid Core comparison ref".into())
                .and_then(check::run_core)
        }
        (Some("hotfix"), _, next) => hotfix::run(argument.into_iter().chain(next).chain(args)),
        (Some("install"), None, None) => install::run(false),
        (Some("install"), Some(flag), None) if flag == "--plan" => install::run(true),
        (Some("install"), Some(flag), None) if flag == "-h" || flag == "--help" => {
            println!(
                "Usage: kaizen install [--plan]\n\nRun from the checkout root.\n\n  --plan  Show changes without applying them"
            );
            Ok(())
        }
        _ => {
            eprintln!("Unexpected arguments. Run 'kaizen --help' for usage.");
            return ExitCode::from(2);
        }
    };
    if let Err(error) = result {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
