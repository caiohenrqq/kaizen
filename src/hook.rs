use crate::{check, local, scrub, transcript};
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
    Vote { rule_id: &'a str, value: i8 },
    Failure(&'a str),
    Reset,
    Compaction,
    Start,
    End,
}

pub(crate) fn run(selector: &str) {
    // Hook errors are local and must never alter the agent's session.
    let _ = capture(selector, io::stdin().lock());
}

fn capture(selector: &str, stdin: impl Read) -> Option<()> {
    let input = bounded_read(stdin).ok()?;
    let data: Value = serde_json::from_slice(&input).ok()?;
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

    // CLAUDECODE is also present in an owner Claude's own hooks. Inspect the
    // process chain for Claude-in-Claude after the launcher clears that variable.
    let delegated = std::env::var_os("KAIZEN_DELEGATED").is_some_and(|value| value == "1")
        || match harness {
            Harness::Claude => {
                std::env::var_os("CODEX_THREAD_ID").is_some_and(|id| !id.is_empty())
                    || nested_claude(Path::new("/proc"), std::process::id())
            }
            Harness::Codex => std::env::var_os("CLAUDECODE").is_some(),
        };
    let mut signals = if event == "UserPromptSubmit" && !delegated {
        prompt_signals(data["prompt"].as_str().unwrap_or_default())
    } else {
        Vec::new()
    };
    let signal = event_signal(event, &data);
    let dir = local::state_dir()?;
    // Avoid creating local state on a normal prompt.
    if signal.is_some() || !signals.is_empty() {
        local::create_state(&dir).ok()?;
    }
    let now = SystemTime::now();
    signals.extend(update_streak(&dir, now, harness, session, signal).ok()?);
    if signals.is_empty() {
        return None;
    }
    let tokens = (event == "SessionEnd")
        .then(|| session_tokens(harness, &data, session, now))
        .flatten();

    let common = event_fields(now, harness, event, session, cwd)?;
    let log = local::lock_event_log(&dir).ok()?;
    let mut line = Vec::new();
    for signal in signals {
        let mut record = common.clone();
        let name = match signal {
            Signal::Correction(snippet) => {
                record["snippet"] = json!(snippet);
                record["source"] = json!("hook");
                "correction"
            }
            Signal::Vote { rule_id, value } => {
                record["rule_id"] = json!(rule_id);
                record["value"] = json!(value);
                "vote"
            }
            Signal::Failure(_) => "failure_loop",
            Signal::Compaction => "compaction",
            Signal::Start => "session_start",
            Signal::End => {
                if !delegated {
                    record["cwd"] = json!(cwd);
                }
                if let Some(tokens) = tokens {
                    record["tokens"] = json!(tokens);
                }
                "session_end"
            }
            Signal::Reset => continue,
        };
        record["signal"] = json!(name);
        if delegated {
            record["delegated"] = json!(true);
        }
        local::append_event(&log, &record, &mut line).ok()?;
    }
    Some(())
}

fn nested_claude(procfs: &Path, mut pid: u32) -> bool {
    let mut child = false;
    while pid > 1 {
        let process = procfs.join(pid.to_string());
        if let Ok(exe) = fs::read_link(process.join("exe"))
            && (exe.file_name().is_some_and(|name| name == "claude")
                || exe
                    .parent()
                    .is_some_and(|dir| dir.ends_with("claude/versions")))
        {
            if child {
                return true;
            }
            child = true;
        }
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
    cwd: &Path,
) -> Option<Value> {
    Some(json!({
        "timestamp": now.duration_since(UNIX_EPOCH).ok()?.as_millis(),
        "harness": harness.name(),
        "event": event,
        "session_id": session,
        "repo": repo_name(cwd),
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
    let mut record = event_fields(SystemTime::now(), harness, "SessionEnd", session, cwd)?;
    record["signal"] = json!("session_usage");
    record[kind] = json!(true);
    record["delegated"] = json!(true);
    record["tokens"] = json!(tokens);
    let dir = local::state_dir()?;
    local::create_state(&dir).ok()?;
    let log = local::lock_event_log(&dir).ok()?;
    local::append_event(&log, &record, &mut Vec::new()).ok()
}

fn session_tokens(
    harness: Harness,
    data: &Value,
    session: &str,
    now: SystemTime,
) -> Option<local::Tokens> {
    let path = data["transcript_path"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute());
    match harness {
        Harness::Claude => transcript::claude_tokens(path?),
        Harness::Codex => {
            let path = path.map_or_else(
                || transcript::codex_rollout(session, now),
                |path| Some(path.into()),
            )?;
            transcript::codex_tokens(&path)
        }
    }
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

fn prompt_signals(prompt: &str) -> Vec<Signal<'_>> {
    let mut signals: Vec<_> = prompt.split_whitespace().filter_map(vote).collect();
    if is_correction(prompt)
        && let Some(snippet) = scrub::scrub(prompt)
    {
        signals.push(Signal::Correction(snippet.chars().take(200).collect()));
    }
    signals
}

fn vote(token: &str) -> Option<Signal<'_>> {
    let value = match token.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rule_id = token[1..]
        .split(|ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '_')
        .next()?;
    check::valid_id(rule_id).then_some(Signal::Vote { rule_id, value })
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

    #[test]
    fn detects_a_second_claude_across_shell_ancestors() {
        let procfs = Scratch::new(&env::temp_dir()).unwrap();
        for (pid, parent, exe) in [
            (9, 8, "/example/kaizen"),
            (8, 7, "/bin/sh"),
            (7, 6, "/usr/lib/claude-code/claude"),
            (6, 5, "/bin/sh"),
            (5, 1, "/example/codex"),
        ] {
            let process = procfs.0.join(pid.to_string());
            fs::create_dir(&process).unwrap();
            symlink(exe, process.join("exe")).unwrap();
            fs::write(
                process.join("stat"),
                format!("{pid} (test (name)) S {parent}"),
            )
            .unwrap();
        }
        assert!(!nested_claude(&procfs.0, 9));
        let outer = procfs.0.join("5/exe");
        fs::remove_file(&outer).unwrap();
        symlink("/example/claude/versions/2.1.337", outer).unwrap();
        assert!(nested_claude(&procfs.0, 9));
    }
}
