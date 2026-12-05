use std::process::Command;

pub(crate) fn run(args: &[&str]) -> Result<String, String> {
    output(Command::new("git").args(args), &format!("git {}", args[0]))
}

pub(crate) fn output(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("{label}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("{label}: {error}"))
}

pub(crate) fn rules(revision: &str) -> Result<String, String> {
    run(&[
        "show",
        "--end-of-options",
        &format!("{revision}:{}", crate::check::RULES),
    ])
}

pub(crate) fn gh() -> Command {
    let mut command = Command::new("gh");
    command.env("GH_PROMPT_DISABLED", "1");
    command
}
