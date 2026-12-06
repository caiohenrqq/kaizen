use super::{bounded_read, valid_session_id};
use crate::{local, transcript};
use regex_lite::Regex;
use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use toml_edit::Item;

const TRANSCRIPT_TAIL: u64 = 64 * 1024;
pub(super) const INSTALLED_SELECTOR: &str = "claude:advisory:";
pub(super) const EVAL_SELECTOR: &str = "claude:eval-advisory:";
pub(crate) const EVAL_NETWORK_LOG: &str = "KAIZEN_EVAL_NETWORK_LOG";
pub(crate) const EVAL_LOG_FILE: &str = "advisories.log";
pub(crate) const STOP_NO_TRIGGER: &str = "stop_no_trigger";
pub(crate) const STOP_HOOK_ACTIVE: &str = "stop_hook_active";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Advisory {
    StopContinue,
    WhoImplements,
}

impl Advisory {
    fn name(self) -> &'static str {
        match self {
            Self::StopContinue => "stop-continue",
            Self::WhoImplements => "who-implements",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::StopContinue, Self::WhoImplements]
            .into_iter()
            .find(|advisory| advisory.name() == name)
    }

    pub(crate) fn event(self) -> &'static str {
        match self {
            Self::StopContinue => "Stop",
            Self::WhoImplements => "UserPromptSubmit",
        }
    }

    pub(crate) fn command(self, quoted_binary: &str, eval: bool) -> String {
        let selector = if eval {
            EVAL_SELECTOR
        } else {
            INSTALLED_SELECTOR
        };
        format!("{quoted_binary} hook {selector}{}", self.name())
    }

    pub(crate) fn parse_list(item: Option<&Item>) -> Result<Vec<Self>, String> {
        let Some(item) = item else {
            return Ok(Vec::new());
        };
        let mut advisories = Vec::new();
        for value in item
            .as_array()
            .ok_or("advisory must be an array of names")?
        {
            let name = value.as_str().ok_or("advisory must contain names")?;
            let advisory =
                Self::from_name(name).ok_or_else(|| format!("unknown advisory {name:?}"))?;
            if advisories.contains(&advisory) {
                return Err(format!("duplicate advisory {name:?}"));
            }
            advisories.push(advisory);
        }
        Ok(advisories)
    }
}

pub(crate) fn installed() -> Result<Vec<Advisory>, String> {
    let path = local::config_path().ok_or("set XDG_CONFIG_HOME or HOME to locate kaizen config")?;
    let Some(config) = local::read_config(&path)? else {
        return Ok(Vec::new());
    };
    Advisory::parse_list(config.get("advisory"))
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub(super) fn run(name: &str, eval: bool, stdin: impl Read, stdout: impl Write) -> Option<()> {
    let advisory = Advisory::from_name(name)?;
    if !eval && !installed().ok()?.contains(&advisory) {
        return None;
    }
    let input: Value = serde_json::from_slice(&bounded_read(stdin).ok()?).ok()?;
    let session = input["session_id"]
        .as_str()
        .filter(|id| valid_session_id(id))?;
    if input["hook_event_name"] != advisory.event()
        || !Path::new(input["cwd"].as_str()?).is_absolute()
    {
        return None;
    }
    let reminder = match advisory {
        Advisory::StopContinue => {
            if input[STOP_HOOK_ACTIVE].as_bool()? {
                if eval {
                    let _ = record_eval(STOP_HOOK_ACTIVE);
                }
                return None;
            }
            // Detached evals have one owner prompt and no persisted transcript.
            let transcript_message;
            let (message, turn) = if eval {
                (input["last_assistant_message"].as_str()?, 0)
            } else {
                let path = Path::new(input["transcript_path"].as_str()?);
                if !path.is_absolute() {
                    return None;
                }
                let (message, turn) = last_turn(path)?;
                transcript_message = message;
                (transcript_message.as_str(), turn)
            };
            if !owner_free_work(message)? {
                if eval {
                    let _ = record_eval(STOP_NO_TRIGGER);
                }
                return None;
            }
            if !claim_turn(session, turn).ok()? {
                return None;
            }
            "Start the listed work that needs no owner decision now. Put any open question in the report."
        }
        Advisory::WhoImplements => {
            if !implementation_request(input["prompt"].as_str()?)? {
                return None;
            }
            "Before the first write, say who will implement and why. AGENT-004 defaults to Codex."
        }
    };
    serde_json::to_writer(
        stdout,
        &json!({
            "hookSpecificOutput": {"hookEventName": advisory.event(), "additionalContext": reminder}
        }),
    )
    .ok()?;
    if eval {
        let _ = record_eval(advisory.name());
    }
    Some(())
}

fn record_eval(entry: &str) -> Option<()> {
    let network_log = std::env::var_os(EVAL_NETWORK_LOG)?;
    let path = Path::new(&network_log).with_file_name(EVAL_LOG_FILE);
    let mut log = OpenOptions::new().append(true).open(path).ok()?;
    log.write_all(format!("{entry}\n").as_bytes()).ok()
}

fn last_turn(path: &Path) -> Option<(String, u64)> {
    let mut file = transcript::open_regular(path).ok()?;
    let end = file.metadata().ok()?.len();
    let start = end.saturating_sub(TRANSCRIPT_TAIL);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != end - start {
        return None;
    }
    let lines = if start == 0 {
        bytes.as_slice()
    } else {
        // The seek may land inside a record.
        &bytes[bytes.iter().position(|byte| *byte == b'\n')? + 1..]
    };
    let mut message = None;
    let mut offset = end;
    for line in lines.rsplit(|byte| *byte == b'\n') {
        offset -= line.len() as u64;
        if !line.is_empty() {
            let entry: Value = serde_json::from_slice(line).ok()?;
            if entry["type"] == "assistant" && entry["isSidechain"] != true && message.is_none() {
                let text = transcript::text_blocks(&entry["message"]["content"]);
                if text.trim().is_empty() {
                    return None;
                }
                message = Some(text);
            } else if transcript::claude_owner(&entry).is_some_and(|text| !text.trim().is_empty()) {
                return Some((message?, offset));
            }
        }
        offset = offset.saturating_sub(1);
    }
    None
}

fn claim_turn(session: &str, turn: u64) -> io::Result<bool> {
    let dir =
        local::state_dir().ok_or_else(|| io::Error::other("missing kaizen state directory"))?;
    local::create_state(&dir)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("stop-continue-{session}")))?;
    file.lock()?;
    if file.metadata()?.len() != 0 {
        let mut previous = [0; 8];
        file.read_exact(&mut previous)?;
        if u64::from_le_bytes(previous) >= turn {
            return Ok(false);
        }
        file.rewind()?;
    }
    file.write_all(&turn.to_le_bytes())?;
    Ok(true)
}

fn owner_free_work(message: &str) -> Option<bool> {
    let ending =
        message.trim_end_matches(|ch: char| ch.is_whitespace() || "*_`\"')]}".contains(ch));
    if ending.ends_with('?') {
        return Some(false);
    }
    let action = Regex::new(concat!(
        r"(?im)(?:^|[.!][ \t]+)[ \t]*(?:[-*#]+[ \t]*|\d+[.)][ \t]+)?",
        r"(?:(?:next(?: steps?)?[:,]?|(?:the )?next step is to|after that[:,]?|",
        r"(?:(?:work|tasks?) )?queued[:,]?|i(?:['’]ll| will|(?:['’]m| am) going to)(?: now)?)[ \t]+",
        r"(?:i(?:['’]ll| will)[ \t]+)?(?:start|begin|run|check|watch|monitor|finish|implement|fix|",
        r"build|add|update|change|remove|write|review|test|verify|continue|apply|open|merge|rebase|",
        r"ship|inspect|wait for)[ \t]+[^.!?\n]+",
        r"|(?:i(?:['’]m| am) |we(?:['’]re| are) |still )?waiting (?:on|for) (?:the )?(?:ci|checks|build|tests)\b[^.!?\n]*",
        r"|(?:next steps?|queued work):\s*\n[ \t]*(?:[-*]|\d+[.)])[ \t]+[^.!?\n]+)",
    )).ok()?;
    let dependency = Regex::new(concat!(
        r"(?i)\b(?:if|unless|(?:once|when|after) you|waiting (?:for|on) you|",
        r"(?:your|owner(?:['’]s)?|pending|needs?) (?:approval|decision|confirmation|permission|go-ahead))\b",
    )).ok()?;
    Some(action.find_iter(message).any(|matched| {
        let tail = message[matched.end()..].trim_start_matches([' ', '\t']);
        !tail.starts_with('?') && !dependency.is_match(matched.as_str())
    }))
}

fn implementation_request(prompt: &str) -> Option<bool> {
    let directive = Regex::new(
        r"(?im)(?:^|[.!?][ \t]+)[ \t]*(?:owner:[ \t]*)?(?:please[ \t]+)?(?:proceed|go (?:on|ahead)|continue|implement|fix|build|add|finish|update|change|remove|write|create)\b[^\n]*",
    ).ok()?;
    Some(directive.find_iter(prompt).any(|matched| {
        let clause = matched.as_str().trim_start_matches(['.', '!', '?']);
        // A question can follow a separate directive in the same prompt.
        let first = clause.split_once(". ").map_or(clause, |(first, _)| first);
        !first.contains('?')
    }))
}
