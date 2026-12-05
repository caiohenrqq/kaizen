mod prompt;
mod skeleton;

pub(crate) use prompt::{PromptDedup, prompts};
pub(crate) use skeleton::Skeleton;

use crate::{date, local};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LINE: u64 = 4 * 1024 * 1024;

fn open_regular(path: &Path) -> io::Result<File> {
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

pub(crate) fn claude_tokens(path: &Path) -> Option<local::Tokens> {
    let mut messages = HashMap::new();
    claude_entries(path, &mut |entry, _| {
        if let Some((id, tokens)) = claude_usage(entry) {
            // The final block can carry a newer usage count for the same message.
            messages.insert(id.to_owned(), tokens);
        }
    })
    .ok()?;
    (!messages.is_empty()).then(|| {
        messages
            .into_values()
            .fold(local::Tokens::default(), |mut total, tokens| {
                total.add(tokens);
                total
            })
    })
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

pub(crate) fn codex_tokens(path: &Path) -> Option<local::Tokens> {
    let mut latest = None;
    entries(path, &mut |entry| {
        if let Some(tokens) = codex_usage(entry) {
            latest = Some(tokens);
        }
    })
    .ok()?;
    latest
}
