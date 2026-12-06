mod prompt;
mod reply;
mod skeleton;

pub(crate) use prompt::{PromptDedup, claude_owner, prompts};
pub(crate) use reply::{replies, reply_id};
pub(crate) use skeleton::{Skeleton, text_blocks};

use crate::{date, local};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LINE: u64 = 4 * 1024 * 1024;

pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    File::open(path)
}

fn entries(path: &Path, observe: &mut dyn FnMut(&Value)) -> io::Result<()> {
    let mut reader = BufReader::new(open_regular(path)?);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        if (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buffer)?
            == 0
        {
            return Ok(());
        }
        let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
        if line.len() as u64 > MAX_LINE {
            // A bounded read stopped inside this line. Discard its tail without allocating.
            reader.skip_until(b'\n')?;
        } else if let Ok(entry) = serde_json::from_slice(line) {
            observe(&entry);
        }
    }
}

fn claude_entries(path: &Path, observe: &mut dyn FnMut(&Value, bool)) -> io::Result<()> {
    entries(path, &mut |entry| observe(entry, false))?;
    let paths = match fs::read_dir(path.with_extension("").join("subagents")) {
        Ok(paths) => paths,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in paths {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "jsonl") && path.is_file() {
            files.push(path);
        }
    }
    files.sort_unstable();
    for path in files {
        entries(&path, &mut |entry| observe(entry, true))?;
    }
    Ok(())
}

fn claude_usage(entry: &Value) -> Option<(&str, local::Tokens)> {
    let message = &entry["message"];
    (entry["type"] == "assistant")
        .then(|| {
            let id = message["id"].as_str().filter(|id| !id.is_empty())?;
            Some((id, local::Tokens::from_claude(&message["usage"])?))
        })
        .flatten()
}

#[derive(Default)]
pub(crate) struct Metadata {
    pub models: BTreeSet<String>,
    pub versions: BTreeSet<String>,
    pub tokens: Option<local::Tokens>,
    pub loaded_skills: BTreeMap<String, String>,
    pub changed_skill: bool,
}

impl Metadata {
    pub fn observe(&mut self, harness: crate::hook::Harness, entry: &Value) {
        use crate::hook::Harness::{Claude, Codex};
        let (model, version) = match (harness, entry["type"].as_str()) {
            (Claude, Some("system")) if entry["subtype"] == "init" => {
                (&entry["model"], &entry["claude_code_version"])
            }
            (Claude, Some("attachment")) if entry["attachment"]["type"] == "model" => (
                &entry["attachment"]["identity"]["modelId"],
                &entry["version"],
            ),
            (Claude, Some("attachment")) if entry["attachment"]["type"] == "invoked_skills" => {
                for skill in entry["attachment"]["skills"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let (Some(path), Some(content)) =
                        (skill["path"].as_str(), skill["content"].as_str())
                    {
                        let hash = crate::hook::config::digest(content);
                        self.changed_skill |= self
                            .loaded_skills
                            .insert(path.into(), hash.clone())
                            .is_some_and(|previous| previous != hash);
                    }
                }
                (&Value::Null, &entry["version"])
            }
            (Claude, _) => (&entry["message"]["model"], &entry["version"]),
            (Codex, Some("turn_context")) => (&entry["payload"]["model"], &Value::Null),
            (Codex, Some("session_meta")) => (&Value::Null, &entry["payload"]["cli_version"]),
            _ => return,
        };
        if let Some(model) = model
            .as_str()
            .filter(|name| !name.is_empty() && *name != "<synthetic>")
        {
            self.models.insert(model.into());
        }
        if let Some(version) = version.as_str().filter(|version| !version.is_empty()) {
            self.versions.insert(version.into());
        }
    }
}

pub(crate) fn initial_version(path: &Path, harness: crate::hook::Harness) -> Option<String> {
    let mut metadata = Metadata::default();
    let reader = BufReader::new(open_regular(path).ok()?).take(64 * 1024);
    for line in reader.lines().take(8).map_while(Result::ok) {
        if let Ok(entry) = serde_json::from_str(&line) {
            metadata.observe(harness, &entry);
            if let Some(version) = metadata.versions.pop_first() {
                return Some(version);
            }
        }
    }
    None
}

pub(crate) fn claude_metadata(path: &Path) -> Option<Metadata> {
    let mut metadata = Metadata::default();
    let mut messages = HashMap::new();
    claude_entries(path, &mut |entry, _| {
        metadata.observe(crate::hook::Harness::Claude, entry);
        if let Some((id, tokens)) = claude_usage(entry) {
            // The final block can carry a newer usage count for the same message.
            messages.insert(id.to_owned(), tokens);
        }
    })
    .ok()?;
    if !messages.is_empty() {
        metadata.tokens = Some(messages.into_values().fold(
            local::Tokens::default(),
            |mut total, tokens| {
                total.add(tokens);
                total
            },
        ));
    }
    Some(metadata)
}

pub(crate) fn claude_transcript(session: &str) -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let name = format!("{session}.jsonl");
    fs::read_dir(home.join(".claude/projects"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(&name))
        .filter(|path| path.is_file())
        .min()
}

pub(crate) fn codex_rollout(session: &str, now: SystemTime) -> Option<PathBuf> {
    let sessions = local::codex_home()?.join("sessions");
    let today = date::day_from_millis(
        u64::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()?,
    );
    // UUIDv7 IDs carry the creation date, including for sessions resumed much later.
    let created = (session.as_bytes().get(14) == Some(&b'7'))
        .then(|| {
            let high = u64::from_str_radix(session.get(..8)?, 16).ok()?;
            let low = u16::from_str_radix(session.get(9..13)?, 16).ok()?;
            Some(date::day_from_millis((high << 16) | u64::from(low)))
        })
        .flatten();
    let mut days = vec![today, today.saturating_sub(1), today + 1];
    if let Some(day) = created {
        // Rollout filenames may use the local date while the ID uses UTC.
        days.extend([day, day.saturating_sub(1), day + 1]);
    }
    days.sort_unstable();
    days.dedup();
    let suffix = format!("-{session}.jsonl");
    days.into_iter().find_map(|day| {
        let directory = sessions.join(date::iso_date(day).replace('-', "/"));
        fs::read_dir(directory).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.starts_with("rollout-") && name.ends_with(&suffix)).then(|| entry.path())
        })
    })
}

fn codex_usage(entry: &Value) -> Option<local::Tokens> {
    let payload = &entry["payload"];
    if entry["type"] != "event_msg" || payload["type"] != "token_count" {
        return None;
    }
    let usage = &payload["info"]["total_token_usage"];
    Some(local::Tokens {
        input: usage["input_tokens"].as_u64()?,
        cached_input: usage["cached_input_tokens"].as_u64().unwrap_or_default(),
        cache_creation_input: 0,
        output: usage["output_tokens"].as_u64()?,
        reasoning_output: usage["reasoning_output_tokens"]
            .as_u64()
            .unwrap_or_default(),
    })
}

pub(crate) fn codex_metadata(path: &Path) -> Option<Metadata> {
    let mut metadata = Metadata::default();
    entries(path, &mut |entry| {
        metadata.observe(crate::hook::Harness::Codex, entry);
        if let Some(tokens) = codex_usage(entry) {
            metadata.tokens = Some(tokens);
        }
    })
    .ok()?;
    Some(metadata)
}
