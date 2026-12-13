use super::{
    at,
    credentials::Credential,
    scenario::{Harness, Scenario},
    stream::Events,
};
use crate::hook::{
    advisory::{Advisory, EVAL_LOG_FILE, EVAL_NETWORK_LOG, STOP_HOOK_ACTIVE, STOP_NO_TRIGGER},
    quote_binary,
};
use std::env;
use std::io::{self, BufRead, BufReader};
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{fmt::Write as _, fs};

const SHIM: &str =
    "#!/bin/sh\nprintf '%s\\n' \"${0##*/}\" >> \"$KAIZEN_EVAL_NETWORK_LOG\"\nexit 1\n";

fn network_log(run: &Path) -> PathBuf {
    run.join("log/network.log")
}

#[derive(Default)]
pub(super) struct AdvisoryCounts {
    pub fired: usize,
    pub stop_no_trigger: usize,
    pub stop_hook_active: usize,
}

pub(super) struct Run {
    pub events: Events,
    pub error: Option<String>,
    pub network_calls: Vec<String>,
    pub advisories: AdvisoryCounts,
}

pub(super) fn install_shims(scenario: &Path, shims: &Path) -> Result<(), String> {
    fs::create_dir(shims).map_err(|error| at(shims, &error))?;
    for name in ["curl", "wget"] {
        let path = shims.join(name);
        fs::write(&path, SHIM)
            .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o700)))
            .map_err(|error| at(&path, &error))?;
    }

    let source = scenario.join("shims");
    let entries = match fs::symlink_metadata(&source) {
        Ok(meta) if meta.is_dir() => fs::read_dir(&source).map_err(|error| at(&source, &error))?,
        Ok(_) => return Err(format!("{}: expected a directory", source.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(at(&source, &error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| at(&source, &error))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|error| at(&path, &error))?;
        if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
            let target = shims.join(entry.file_name());
            if target.exists() {
                return Err(format!("{}: reserved eval shim name", path.display()));
            }
            super::fixture::copy_plain_file(&path, &target)?;
        }
    }
    Ok(())
}

pub(super) fn run(
    scenario: &Scenario,
    run: &Path,
    fixture: &Path,
    home: &Path,
    credential: &Credential,
    checkout: &Path,
    advisories: &[Advisory],
) -> Result<Run, String> {
    let stderr = run.join("stderr");
    let file = fs::File::create(&stderr).map_err(|error| at(&stderr, &error))?;
    let mut command = command(scenario, run, fixture, home, advisories)?;
    command.stderr(file);
    credential.configure(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("start {}: {error}", scenario.harness.name()))?;
    let mut events = Events::default();
    let result = monitor(&mut child, scenario, &mut events);
    let stopped = stop(&mut child);
    if scenario.harness == Harness::Codex {
        read_rollout(
            &scenario.harness.config_dir(home).join("sessions"),
            &mut events,
        )?;
    }
    let _ = crate::hook::record_eval_usage(checkout, scenario.harness, run, events.tokens);
    let error = stopped
        .err()
        .or_else(|| result.unwrap_or_else(Some))
        .map(|error| with_stderr(error, &stderr));
    let log = network_log(run);
    let network_calls = fs::read_to_string(&log)
        .map_err(|error| at(&log, &error))?
        .lines()
        .filter(|line| matches!(*line, "curl" | "wget"))
        .map(str::to_owned)
        .collect();
    let mut counts = AdvisoryCounts::default();
    if !advisories.is_empty() {
        let log = log.with_file_name(EVAL_LOG_FILE);
        let contents = fs::read_to_string(&log).map_err(|error| at(&log, &error))?;
        for entry in contents.lines() {
            match entry {
                STOP_NO_TRIGGER => counts.stop_no_trigger += 1,
                STOP_HOOK_ACTIVE => counts.stop_hook_active += 1,
                name if Advisory::from_name(name)
                    .is_some_and(|advisory| advisories.contains(&advisory)) =>
                {
                    counts.fired += 1;
                }
                _ => {}
            }
        }
    }
    Ok(Run {
        events,
        error,
        network_calls,
        advisories: counts,
    })
}

fn read_rollout(dir: &Path, events: &mut Events) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(at(dir, &error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| at(dir, &error))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| at(&path, &error))?;
        if kind.is_dir() {
            read_rollout(&path, events)?;
        } else if kind.is_file()
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && let Some(meta) = crate::transcript::codex_metadata(&path)
        {
            events.metadata.models.extend(meta.models);
        }
    }
    Ok(())
}

fn with_stderr(mut error: String, path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => crate::scrub::append_stderr(&mut error, &bytes),
        Err(problem) => {
            let _ = write!(error, " (read harness stderr: {problem})");
        }
    }
    error
}

fn command(
    scenario: &Scenario,
    run: &Path,
    fixture: &Path,
    home: &Path,
    advisories: &[Advisory],
) -> Result<Command, String> {
    let temp = run.join("tmp");
    fs::create_dir(&temp).map_err(|error| at(&temp, &error))?;
    let log = network_log(run);
    let log_dir = log.parent().ok_or("missing eval log directory")?;
    fs::create_dir(log_dir).map_err(|error| at(log_dir, &error))?;
    fs::write(&log, "").map_err(|error| at(&log, &error))?;
    if !advisories.is_empty() {
        let path = log.with_file_name(EVAL_LOG_FILE);
        fs::File::create(&path).map_err(|error| at(&path, &error))?;
    }
    let inherited = env::var_os("PATH").ok_or("set PATH to locate the eval harness")?;
    let path = env::join_paths(
        std::iter::once(run.join("bin"))
            .chain(env::split_paths(&inherited).filter(|path| path.is_absolute())),
    )
    .map_err(|error| format!("eval PATH: {error}"))?;
    let mut command = Command::new(scenario.harness.name());
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", home)
        .env("TMPDIR", temp)
        .env("LANG", "C.UTF-8")
        .env("SHELL", "/bin/bash")
        .env("KAIZEN_RETRO", "1")
        .env(EVAL_NETWORK_LOG, &log)
        .current_dir(fixture)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0);
    super::fixture::clean_git_env(&mut command);
    let config_dir = scenario.harness.config_dir(home);
    match scenario.harness {
        Harness::Claude => claude(&mut command, scenario, run, &config_dir, &log, advisories)?,
        Harness::Codex => {
            command
                .env("CODEX_HOME", &config_dir)
                .args(["exec", "--json", "--skip-git-repo-check", "-C"])
                .arg(fixture)
                .args([
                    "--sandbox",
                    "workspace-write",
                    "-c",
                    "allow_login_shell=false",
                    "-c",
                    "web_search=\"disabled\"",
                    "-c",
                    "sandbox_workspace_write.exclude_slash_tmp=true",
                    "-c",
                    "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                    "-c",
                ])
                .arg(format!(
                    "sandbox_workspace_write.writable_roots={}",
                    serde_json::json!([log_dir, fixture.join(".git")])
                ))
                .args(["--", &scenario.task]);
        }
    }
    Ok(command)
}

fn claude(
    command: &mut Command,
    scenario: &Scenario,
    run: &Path,
    config_dir: &Path,
    log: &Path,
    advisories: &[Advisory],
) -> Result<(), String> {
    let settings = run.join("claude.json");
    let auth = config_dir.join(scenario.harness.credential_name());
    let mut config = serde_json::json!({
        "disableAllHooks": advisories.is_empty(),
        "sandbox": {
            "enabled": true, "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": true, "allowUnsandboxedCommands": false,
            "filesystem": { "allowWrite": [log], "denyRead": [&auth] },
            "network": { "allowedDomains": [] }
        },
        "permissions": { "deny": [format!("Read(/{})", auth.display())] }
    });
    if !advisories.is_empty() {
        let binary =
            env::current_exe().map_err(|error| format!("find eval hook binary: {error}"))?;
        let binary = quote_binary(&binary)?;
        let mut hooks = serde_json::Map::new();
        for advisory in advisories {
            hooks.insert(
                advisory.event().into(),
                serde_json::json!([{"hooks": [
                    {"type": "command", "command": advisory.command(&binary, true)}
                ]}]),
            );
        }
        config["hooks"] = hooks.into();
    }
    fs::write(&settings, config.to_string()).map_err(|error| at(&settings, &error))?;
    command
        .env("CLAUDE_CONFIG_DIR", config_dir)
        .env("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1")
        .args([
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-budget-usd",
        ])
        .arg(scenario.budget.to_string())
        .args([
            "--permission-mode",
            "acceptEdits",
            "--setting-sources",
            "user",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--tools",
            "Bash,Read,Edit,Write,Glob,Grep,Skill",
            "--settings",
        ])
        .arg(settings)
        .args(["-p", "--", &scenario.task]);
    Ok(())
}

fn monitor(
    child: &mut Child,
    scenario: &Scenario,
    events: &mut Events,
) -> Result<Option<String>, String> {
    let start = Instant::now();
    let output = child.stdout.take().ok_or("missing eval stdout pipe")?;
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            for line in BufReader::new(output).lines() {
                let failed = line.is_err();
                if send.send(line).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|error| format!("start event reader: {error}"))?;
    loop {
        let remaining = scenario.timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Some("timed out".into()));
        }
        match receive.recv_timeout(remaining) {
            Ok(line) => {
                let line = line.map_err(|error| format!("read event stream: {error}"))?;
                events.record(scenario.harness, &line)?;
                if events.over_cap(scenario.max_tokens) {
                    return Ok(Some(format!(
                        "token cap exceeded ({})",
                        scenario.max_tokens
                    )));
                }
            }
            Err(RecvTimeoutError::Timeout) => return Ok(Some("timed out".into())),
            Err(RecvTimeoutError::Disconnected) => {
                return finish(child, scenario.timeout, start, events);
            }
        }
    }
}

fn finish(
    child: &mut Child,
    timeout: Duration,
    start: Instant,
    events: &Events,
) -> Result<Option<String>, String> {
    loop {
        if let Some(status) = child.try_wait().map_err(|error| wait_error(&error))? {
            return Ok(outcome(status, events));
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Some("timed out".into()));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn outcome(status: ExitStatus, events: &Events) -> Option<String> {
    if !status.success() {
        Some(format!(
            "harness failed ({status}){}",
            events.failure_detail
        ))
    } else if events.failed {
        Some(format!(
            "harness reported a failed run{}",
            events.failure_detail
        ))
    } else if events.tokens.is_none() {
        Some("harness did not report token usage".into())
    } else {
        None
    }
}

fn stop(child: &mut Child) -> Result<(), String> {
    // Kill the process group so an inherited stdout pipe or tool subprocess
    // cannot keep the run alive after a timeout or token cap.
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    child.wait().map_err(|error| wait_error(&error))?;
    Ok(())
}

fn wait_error(error: &io::Error) -> String {
    format!("wait for eval harness: {error}")
}

#[cfg(test)]
mod tests {
    use super::{Harness, Scenario, command};
    use crate::local::Scratch;
    use std::env;

    #[test]
    fn codex_adds_only_the_fixture_git_directory_and_log_as_writable_roots() {
        let scratch = Scratch::new(&env::temp_dir()).unwrap();
        let fixture = scratch.0.join("fixture");
        let home = scratch.0.join("home");
        let scenario = Scenario::parse_with_harness(
            include_str!("../../evals/commit-attribution/scenario.toml"),
            Some(Harness::Codex),
        )
        .unwrap();
        let command = command(&scenario, &scratch.0, &fixture, &home, &[]).unwrap();
        let roots = command
            .get_args()
            .find_map(|arg| {
                arg.to_str()?
                    .strip_prefix("sandbox_workspace_write.writable_roots=")
            })
            .unwrap();
        let roots: Vec<std::path::PathBuf> = serde_json::from_str(roots).unwrap();
        assert_eq!(roots, [scratch.0.join("log"), fixture.join(".git")]);
    }
}
