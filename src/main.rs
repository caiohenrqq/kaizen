mod check;

use std::env;
use std::process::ExitCode;

const HELP: &str = concat!(
    env!("CARGO_PKG_DESCRIPTION"),
    "\n\nUsage: kaizen [OPTIONS] [COMMAND]

Commands:
  check <FILE>   Validate a shared rules file

Options:
  -h, --help     Print help
  -V, --version  Print version"
);

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let option = args.next().unwrap_or_else(|| "--help".into());
    match (option.to_str(), args.next(), args.next()) {
        (Some("-h" | "--help"), None, None) => println!("{HELP}"),
        (Some("-V" | "--version"), None, None) => println!("kaizen {}", env!("CARGO_PKG_VERSION")),
        (Some("check"), Some(path), None) => {
            if let Err(error) = check::run(&path) {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
        _ => {
            eprintln!("Unexpected arguments. Run 'kaizen --help' for usage.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
