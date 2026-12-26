use std::process::{Command, Output};
use std::{thread, time::Duration};

pub(crate) fn run(args: &[&str]) -> Result<String, String> {
    output(Command::new("git").args(args), &format!("git {}", args[0]))
}

pub(crate) fn output(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("{label}: {error}"))?;
    checked_stdout(command, label, output)
}

pub(crate) fn checked_stdout(
    command: &Command,
    label: &str,
    output: Output,
) -> Result<String, String> {
    ensure_success(command, label, &output)?;
    String::from_utf8(output.stdout).map_err(|error| format!("{label}: {error}"))
}

pub(crate) fn ensure_success(
    command: &Command,
    label: &str,
    output: &Output,
) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut error = format!("{label} failed ({})", output.status);
    let detail = if command.get_program() == "gh" {
        without_gh_hints(&stderr)
    } else {
        stderr.into_owned()
    };
    if !detail.trim().is_empty() {
        error.push_str(": ");
        error.push_str(detail.trim());
    }
    Err(error)
}

fn without_gh_hints(stderr: &str) -> String {
    let mut detail = String::new();
    let mut lines = stderr.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("hint:") {
            // gh has no hint opt-out. Its event hint adds a command and indented bullets.
            if lines
                .next_if(|line| line.starts_with("    gh event listen "))
                .is_some()
            {
                while lines.next_if(|line| line.starts_with("  - ")).is_some() {}
            }
        } else {
            detail.push_str(line);
            detail.push('\n');
        }
    }
    detail
}

pub(crate) fn rules(revision: &str) -> Result<String, String> {
    run(&[
        "show",
        "--end-of-options",
        &format!("{revision}:{}", crate::check::RULES),
    ])
}

/// Reports whether a failed command only lost the network, so the caller may retry it.
pub(crate) fn network_lost(error: &str) -> bool {
    const REASONS: [&str; 7] = [
        "Could not resolve host",
        "Temporary failure in name resolution",
        "Network is unreachable",
        "No route to host",
        "TLS handshake timeout",
        "i/o timeout",
        "connection reset by peer",
    ];
    REASONS.iter().any(|reason| error.contains(reason))
}

/// Waits up to four minutes for the network, because systemd starts missed timers at boot.
pub(crate) fn when_online<T>(attempt: impl Fn() -> Result<T, String>) -> Result<T, String> {
    for seconds in [1, 2, 4, 8, 15, 30, 60, 60, 60] {
        match attempt() {
            Err(error) if network_lost(&error) => {
                eprintln!("Network is not ready. Retrying in {seconds}s.");
                thread::sleep(Duration::from_secs(seconds));
            }
            result => return result,
        }
    }
    attempt()
}

pub(crate) fn package_repository() -> Result<&'static str, String> {
    let path = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .into_iter()
    .find_map(|prefix| env!("CARGO_PKG_REPOSITORY").strip_prefix(prefix))
    .unwrap_or_default()
    .trim_end_matches('/');
    let repo = path.strip_suffix(".git").unwrap_or(path);
    if !valid_repo(repo) {
        return Err("Expected the package repository to point to a GitHub owner/repository".into());
    }
    Ok(repo)
}

pub(crate) fn valid_repo(repo: &str) -> bool {
    repo.split_once('/')
        .is_some_and(|(owner, name)| valid_name(owner) && valid_name(name))
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

pub(crate) fn gh() -> Command {
    let mut command = Command::new("gh");
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("KAIZEN_RETRO", "1");
    command
}

pub(crate) fn input(command: &mut Command, label: &str, input: &[u8]) -> Result<Output, String> {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{label}: {error}"))?;
    let write = child
        .stdin
        .take()
        .ok_or("child stdin missing")?
        .write_all(input);
    let output = child
        .wait_with_output()
        .map_err(|error| format!("{label}: {error}"))?;
    if output.status.success() {
        write.map_err(|error| format!("{label}: cannot write stdin: {error}"))?;
    }
    Ok(output)
}
