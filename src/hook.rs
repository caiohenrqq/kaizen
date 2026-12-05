use crate::{check, local, scrub};
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_INPUT: u64 = 4 * 1024 * 1024;
const STREAK_TTL: Duration = Duration::from_hours(24);

#[derive(Clone, Copy, PartialEq, Eq)]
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
    let mut input = Vec::new();
    stdin.take(MAX_INPUT + 1).read_to_end(&mut input).ok()?;
    if input.len() as u64 > MAX_INPUT {
        return None;
    }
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
    if session.is_empty()
        || session.len() > 128
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return None;
    }
    let cwd = Path::new(data["cwd"].as_str()?);
    if !cwd.is_absolute() {
        return None;
    }

    // Claude hooks inherit CLAUDECODE from their own top-level session.
    let delegated = harness == Harness::Codex && std::env::var_os("CLAUDECODE").is_some();
    let mut signals = if event == "UserPromptSubmit" && !delegated {
        prompt_signals(data["prompt"].as_str().unwrap_or_default())
    } else {
        Vec::new()
    };
    let signal = event_signal(event, &data);
    let dir = local::state_dir()?;
    // Avoid creating local state on a normal prompt.
    if signal.is_some() || !signals.is_empty() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .ok()?;
    }
    let now = SystemTime::now();
    signals.extend(update_streak(&dir, now, harness, session, signal).ok()?);
    if signals.is_empty() {
        return None;
    }

    let common = json!({
        "timestamp": now.duration_since(UNIX_EPOCH).ok()?.as_millis(),
        "harness": harness.name(),
        "event": event,
        "session_id": session,
        "repo": repo_name(cwd),
    });
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join(local::EVENT_LOG))
        .ok()?;
    // Serialize writes including a possible short write on the append descriptor.
    log.lock().ok()?;
    let mut line = Vec::new();
    for signal in signals {
        let mut record = common.clone();
        let name = match signal {
            Signal::Correction(snippet) => {
                record["snippet"] = json!(snippet);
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
            Signal::End => "session_end",
            Signal::Reset => continue,
        };
        record["signal"] = json!(name);
        if delegated {
            record["delegated"] = json!(true);
        }
        line.clear();
        serde_json::to_writer(&mut line, &record).ok()?;
        line.push(b'\n');
        (&log).write_all(&line).ok()?;
    }
    Some(())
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
            let previous = match fs::read_to_string(&path) {
                Ok(text) => text.split_once(' ').and_then(|(hash, count)| {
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
