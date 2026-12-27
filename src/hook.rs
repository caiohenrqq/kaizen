pub(crate) mod advisory;
pub(crate) mod config;
mod stamp;

use crate::{local, scrub, transcript};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_INPUT: u64 = 4 * 1024 * 1024;
const STREAK_TTL: Duration = Duration::from_hours(24);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Harness {
    Claude,
    Codex,
}

impl Harness {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub(crate) fn bindings(self) -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
        let common = [
            ("UserPromptSubmit", None),
            ("PreCompact", None),
            ("SessionStart", None),
            ("SessionEnd", None),
        ];
        let bash = [
            ("PostToolUseFailure", Some("Bash")),
            ("PostToolUse", Some("Bash")),
        ];
        common
            .into_iter()
            .chain(bash.into_iter().filter(move |_| self == Self::Claude))
    }
}

enum Signal<'a> {
    Correction(String),
    Failure(&'a str),
    Reset,
    Compaction,
    Start,
    End,
}

pub(crate) fn run(selector: Option<&str>) {
    // Consume the payload before dispatch so silent hooks cannot close the writer's pipe early.
    let Ok(input) = bounded_read(io::stdin().lock()) else {
        return;
    };
    let Some(selector) = selector else {
        return;
    };
    let retro = std::env::var_os("KAIZEN_RETRO").is_some_and(|value| value == "1");
    if let Some(name) = selector.strip_prefix(if retro {
        advisory::EVAL_SELECTOR
    } else {
        advisory::INSTALLED_SELECTOR
    }) {
        let _ = advisory::run(name, retro, &input, io::stdout().lock());
    } else if !retro {
        let _ = capture(selector, &input);
    }
}

pub(crate) fn quote_binary(binary: &Path) -> Result<String, String> {
    let binary = binary
        .to_str()
        .ok_or("The hook binary path must be UTF-8.")?;
    Ok(format!("'{}'", binary.replace('\'', "'\\''")))
}

fn capture(selector: &str, input: &[u8]) -> Option<()> {
    let data: Value = serde_json::from_slice(input).ok()?;
    let actual_event = data["hook_event_name"].as_str()?;
    let (harness, event) = match selector.split_once(':') {
        Some(("claude", event)) => (Harness::Claude, event),
        Some(("codex", event)) => (Harness::Codex, event),
        Some(_) => return None,
        // Installed hooks identify their harness explicitly. Bare events are accepted for Claude.
        None => (Harness::Claude, selector),
    };
    if event != actual_event || !harness.bindings().any(|(name, _)| name == event) {
        return None;
    }
    let session = data["session_id"].as_str()?;
    if !valid_session_id(session) {
        return None;
    }
    let cwd = Path::new(data["cwd"].as_str()?);
    if !cwd.is_absolute() {
        return None;
    }

    let delegated = is_delegated(harness);
    let signal = if event == "UserPromptSubmit" && !delegated {
        prompt_signal(data["prompt"].as_str().unwrap_or_default())
    } else {
        event_signal(event, &data)
    };
    let dir = local::state_dir()?;
    // Avoid creating local state on a normal prompt.
    if signal.is_some() {
        local::create_state(&dir).ok()?;
    }
    let now = SystemTime::now();
    let signal = update_streak(&dir, now, harness, session, signal).ok()??;
    let lifecycle = matches!(signal, Signal::Start | Signal::End);
    let path = lifecycle
        .then(|| transcript_path(harness, &data, session, now))
        .flatten();
    let metadata = path
        .as_deref()
        .filter(|_| matches!(signal, Signal::End))
        .and_then(|path| match harness {
            Harness::Claude => transcript::claude_metadata(path),
            Harness::Codex => transcript::codex_metadata(path),
        });
    let mut record = event_fields(
        now,
        harness,
        event,
        session,
        (!lifecycle).then(|| repo_name(cwd)).flatten().as_deref(),
    )?;
    if lifecycle {
        stamp::record(
            &mut record,
            harness,
            cwd,
            &data,
            path.as_deref(),
            metadata.as_ref(),
        );
    }
    let name = match signal {
        Signal::Correction(snippet) => {
            record["snippet"] = json!(snippet);
            record["source"] = json!("hook");
            "correction"
        }
        Signal::Failure(command) => {
            if let Some(snippet) = scrub::scrub(command) {
                record["snippet"] = json!(snippet.chars().take(200).collect::<String>());
            }
            "failure_loop"
        }
        Signal::Compaction => "compaction",
        Signal::Start => "session_start",
        Signal::End => {
            if !delegated {
                record["cwd"] = json!(cwd);
            }
            if let Some(tokens) = metadata.as_ref().and_then(|meta| meta.tokens) {
                record["tokens"] = json!(tokens);
            }
            "session_end"
        }
        Signal::Reset => return None,
    };
    record["signal"] = json!(name);
    if delegated {
        record["delegated"] = json!(true);
    }
    let log = local::lock_event_log(&dir).ok()?;
    if lifecycle {
        stamp::link(&dir, harness, session, &mut record);
    }
    local::append_event(&log, &record, &mut Vec::new()).ok()
}

/// Reports whether an agent, rather than the owner, launched this session.
///
/// `KAIZEN_DELEGATED=1` marks a delegated session. `0` skips only the process check, so tests don't
/// depend on what runs them.
fn is_delegated(harness: Harness) -> bool {
    let marker = std::env::var_os("KAIZEN_DELEGATED");
    if marker.as_ref().is_some_and(|value| value == "1") {
        return true;
    }
    match harness {
        // CLAUDECODE is also present in an owner Claude's own hooks. Inspect the
        // process chain for Claude-in-Claude after the launcher clears that variable.
        Harness::Claude => {
            std::env::var_os("CODEX_THREAD_ID").is_some_and(|id| !id.is_empty())
                || marker.is_none_or(|value| value != "0")
                    && nested_claude(Path::new("/proc"), std::process::id())
        }
        Harness::Codex => std::env::var_os("CLAUDECODE").is_some(),
    }
}

/// Reports whether another Claude session launched this one.
///
/// One session can run as several directly nested Claude processes. An agent's session starts from
/// a shell, so only a separate group of Claude processes is another session.
fn nested_claude(procfs: &Path, mut pid: u32) -> bool {
    let mut child = false;
    let mut in_group = false;
    while pid > 1 {
        let process = procfs.join(pid.to_string());
        let claude = fs::read_link(process.join("exe")).is_ok_and(|exe| {
            exe.file_name().is_some_and(|name| name == "claude")
                || exe
                    .parent()
                    .is_some_and(|dir| dir.ends_with("claude/versions"))
        });
        if claude && !in_group {
            if child {
                return true;
            }
            child = true;
        }
        in_group = claude;
        // The comm field can contain spaces or parentheses. PPID follows its final ')'.
        let Some(parent) = fs::read_to_string(process.join("stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')?
                    .1
                    .split_whitespace()
                    .nth(1)?
                    .parse::<u32>()
                    .ok()
            })
        else {
            return false;
        };
        if parent == pid {
            return false;
        }
        pid = parent;
    }
    false
}

pub(crate) fn valid_session_id(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 128
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn event_fields(
    now: SystemTime,
    harness: Harness,
    event: &str,
    session: &str,
    repo: Option<&str>,
) -> Option<Value> {
    Some(json!({
        "timestamp": now.duration_since(UNIX_EPOCH).ok()?.as_millis(),
        "harness": harness.name(),
        "event": event,
        "session_id": session,
        "repo": repo,
    }))
}

pub(crate) fn record_retro_usage(cwd: &Path, result: &Value) -> Option<()> {
    let session = result["session_id"]
        .as_str()
        .filter(|id| valid_session_id(id))?;
    let tokens = local::Tokens::from_claude(&result["usage"])?;
    record_agent_usage(cwd, Harness::Claude, session, Some(tokens), "retro")
}

pub(crate) fn record_eval_usage(
    cwd: &Path,
    harness: Harness,
    run: &Path,
    tokens: Option<local::Tokens>,
) -> Option<()> {
    let session = run.file_name()?.to_str()?.strip_prefix('.')?;
    record_agent_usage(cwd, harness, session, tokens, "eval")
}

fn record_agent_usage(
    cwd: &Path,
    harness: Harness,
    session: &str,
    tokens: Option<local::Tokens>,
    kind: &str,
) -> Option<()> {
    let mut record = event_fields(
        SystemTime::now(),
        harness,
        "SessionEnd",
        session,
        repo_name(cwd).as_deref(),
    )?;
    record["signal"] = json!("session_usage");
    record[kind] = json!(true);
    record["delegated"] = json!(true);
    record["tokens"] = json!(tokens);
    let dir = local::state_dir()?;
    local::create_state(&dir).ok()?;
    let log = local::lock_event_log(&dir).ok()?;
    local::append_event(&log, &record, &mut Vec::new()).ok()
}

fn transcript_path(
    harness: Harness,
    data: &Value,
    session: &str,
    now: SystemTime,
) -> Option<std::path::PathBuf> {
    let path = data["transcript_path"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute());
    path.map(Path::to_owned).or_else(|| {
        (harness == Harness::Codex)
            .then(|| transcript::codex_rollout(session, now))
            .flatten()
    })
}

fn bounded_read(input: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "input exceeds read limit",
        ));
    }
    Ok(bytes)
}

fn prompt_signal(prompt: &str) -> Option<Signal<'_>> {
    if !is_correction(prompt) {
        return None;
    }
    Some(Signal::Correction(
        scrub::scrub(prompt)?.chars().take(200).collect(),
    ))
}

fn event_signal<'a>(event: &str, data: &'a Value) -> Option<Signal<'a>> {
    match event {
        "PostToolUse" | "PostToolUseFailure" if data["tool_name"] == "Bash" => {
            let command = data["tool_input"]["command"].as_str()?;
            if event == "PostToolUse" || data["is_interrupt"] == true {
                Some(Signal::Reset)
            } else if command.trim().is_empty() {
                None
            } else {
                Some(Signal::Failure(command))
            }
        }
        "PreCompact" => Some(Signal::Compaction),
        "SessionStart" if data["source"] != "compact" => Some(Signal::Start),
        "SessionEnd" => Some(Signal::End),
        _ => None,
    }
}

fn is_correction(prompt: &str) -> bool {
    let mut previous = "";
    let lower = prompt.to_lowercase();
    let words = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(15);
    for word in words {
        if matches!(word, "no" | "wrong" | "again" | "não" | "errado" | "errada")
            || matches!((previous, word), ("i", "said") | ("de", "novo"))
        {
            return true;
        }
        previous = word;
    }
    false
}

fn repo_name(cwd: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "rev-parse",
            "--is-bare-repository",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut lines = output
        .stdout
        .strip_suffix(b"\n")?
        .splitn(2, |&byte| byte == b'\n');
    let bare = lines.next()?;
    let path = Path::new(std::ffi::OsStr::from_bytes(lines.next()?));
    let name = match bare {
        b"true" => path.file_name()?.to_str()?,
        b"false" => return path.parent()?.file_name()?.to_str().map(str::to_owned),
        _ => return None,
    };
    Some(name.strip_suffix(".git").unwrap_or(name).to_owned())
}

fn update_streak<'a>(
    dir: &Path,
    now: SystemTime,
    harness: Harness,
    session: &str,
    signal: Option<Signal<'a>>,
) -> io::Result<Option<Signal<'a>>> {
    let state = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(".failures.lock"))?;
    state.lock()?;
    let path = dir.join(format!("failure-{}-{session}.state", harness.name()));
    for entry in fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b"failure-")
            && name.as_encoded_bytes().ends_with(b".state")
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| {
                    now.duration_since(modified)
                        .is_ok_and(|age| age >= STREAK_TTL)
                })
        {
            remove_streak(&entry.path())?;
        }
    }
    match signal {
        Some(Signal::Failure(command)) => {
            let mut hasher = DefaultHasher::new();
            command.hash(&mut hasher);
            let id = hasher.finish();
            let previous = match File::open(&path).and_then(bounded_read) {
                Ok(bytes) => std::str::from_utf8(&bytes).ok().and_then(|text| {
                    let (hash, count) = text.split_once(' ')?;
                    if hash.parse::<u64>().ok()? != id {
                        return None;
                    }
                    count.parse::<u8>().ok()
                }),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            let count = previous.unwrap_or(0).saturating_add(1);
            let temporary = dir.join(".failure.next");
            // The lock gives this staging file a single writer, even after a crash.
            remove_streak(&temporary)?;
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&temporary)?;
            write!(file, "{id} {count}")?;
            fs::rename(temporary, path)?;
            Ok(signal.filter(|_| count == 3))
        }
        Some(Signal::Reset | Signal::End | Signal::Start) => {
            remove_streak(&path)?;
            Ok(signal.filter(|value| !matches!(value, Signal::Reset)))
        }
        _ => Ok(signal),
    }
}

fn remove_streak(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::is_correction;

    #[test]
    fn matches_corrections_as_words_in_english_and_portuguese() {
        for prompt in [
            "No, use tabs",
            "That's WRONG.",
            "I said tabs.",
            "Try again",
            "NÃO, use abas",
            "Isso está errado",
            "Faça de novo",
        ] {
            assert!(is_correction(prompt), "{prompt}");
        }
        for prompt in [
            "Use node with a longer timeout",
            "Try againish",
            "O aldeão escreveu um texto",
            "Please implement the requested change and include tests that cover all of the supported cases with no external dependencies",
        ] {
            assert!(!is_correction(prompt), "{prompt}");
        }
    }
}

#[cfg(test)]
mod delegation_tests {
    use super::nested_claude;
    use crate::local::Scratch;
    use std::{env, fs, os::unix::fs::symlink};

    const CLAUDE: &str = "/usr/lib/claude-code/claude";

    /// Builds a process chain from the outermost executable to the hook. Returns the hook's pid.
    fn chain(executables: &[&str]) -> (Scratch, u32) {
        let procfs = Scratch::new(&env::temp_dir()).unwrap();
        let mut pid = 1;
        for exe in executables {
            let parent = pid;
            pid += 1;
            let process = procfs.0.join(pid.to_string());
            fs::create_dir(&process).unwrap();
            symlink(exe, process.join("exe")).unwrap();
            fs::write(
                process.join("stat"),
                format!("{pid} (test (name)) S {parent}"),
            )
            .unwrap();
        }
        (procfs, pid)
    }

    fn nested(executables: &[&str]) -> bool {
        let (procfs, pid) = chain(executables);
        nested_claude(&procfs.0, pid)
    }

    #[test]
    fn detects_a_second_claude_across_shell_ancestors() {
        let versioned = "/example/claude/versions/2.1.337";
        for (outer, expected) in [("/example/codex", false), (versioned, true)] {
            let chain = [outer, "/bin/sh", CLAUDE, "/bin/sh", "/example/kaizen"];
            assert_eq!(nested(&chain), expected, "{outer}");
        }
    }

    #[test]
    fn counts_directly_nested_claude_processes_as_one_session() {
        let owner = ["/bin/bash", CLAUDE, CLAUDE, CLAUDE, CLAUDE, "/bin/sh"];
        assert!(!nested(&[&owner[..], &["/example/kaizen"]].concat()));
        assert!(nested(
            &[&owner[..], &[CLAUDE, "/bin/sh", "/example/kaizen"]].concat()
        ));
    }
}
