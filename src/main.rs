use std::env;
use std::process::ExitCode;

const HELP: &str = concat!(
    env!("CARGO_PKG_DESCRIPTION"),
    "\n\nUsage: kaizen [OPTIONS]

Options:
  -h, --help     Print help
  -V, --version  Print version"
);

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let option = args.next().unwrap_or_else(|| "--help".into());
    match (option.to_str(), args.next()) {
        (Some("-h" | "--help"), None) => println!("{HELP}"),
        (Some("-V" | "--version"), None) => println!("kaizen {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("Unexpected arguments. Run 'kaizen --help' for usage.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
