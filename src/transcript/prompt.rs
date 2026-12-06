use super::{entries, skeleton};
use crate::{date, hook::Harness, scrub};
use serde_json::Value;
use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::Path;

#[derive(Default)]
pub(crate) struct PromptDedup {
    ids: HashSet<(Harness, String)>,
    texts: HashSet<(u64, String)>,
}

impl PromptDedup {
    pub(super) fn take(&mut self, harness: Harness, entry: &Value, raw: &str) -> Option<String> {
        let id = match harness {
            Harness::Claude => entry["uuid"].as_str(),
            Harness::Codex => entry["payload"]["item"]["id"].as_str(),
        };
        let clean = scrub::scrub(&skeleton::owner_text(raw))?;
        let text = clean.trim();
        if text.replace("[pasted]", "").trim().is_empty()
            || id
                .filter(|id| !id.is_empty())
                .is_some_and(|id| !self.ids.insert((harness, id.into())))
            || timestamp(entry).is_some_and(|stamp| {
                !self
                    .texts
                    .insert((date::monday(date::day_from_millis(stamp)), text.into()))
            })
        {
            return None;
        }
        Some(clean.trim().to_owned())
    }
}

pub(super) fn timestamp(entry: &Value) -> Option<u64> {
    entry["payload"]["started_at_ms"]
        .as_u64()
        .or_else(|| date::parse_utc_time(entry["timestamp"].as_str()?))
}

pub(crate) fn prompts(
    path: &Path,
    harness: Harness,
    window: &Range<u64>,
    seen: &mut PromptDedup,
    mut observe: impl FnMut(u64, String),
) -> io::Result<()> {
    entries(path, &mut |entry| {
        let Some(stamp) = timestamp(entry).filter(|stamp| window.contains(stamp)) else {
            return;
        };
        let raw = match harness {
            Harness::Claude => claude_owner(entry),
            Harness::Codex => codex_owner(entry),
        };
        if let Some(text) = raw.and_then(|raw| seen.take(harness, entry, &raw)) {
            observe(stamp, text);
        }
    })
}

pub(crate) fn claude_owner(entry: &Value) -> Option<String> {
    let content = &entry["message"]["content"];
    (entry["type"] == "user"
        && entry["isSidechain"] != true
        && entry["isMeta"] != true
        && entry["isCompactSummary"] != true
        && entry["promptSource"] != "system"
        && entry.get("toolUseResult").is_none()
        && !content
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result")))
    .then(|| skeleton::text_blocks(content))
}

pub(super) fn codex_owner(entry: &Value) -> Option<String> {
    let payload = &entry["payload"];
    if entry["type"] != "event_msg" {
        return None;
    }
    match payload["type"].as_str()? {
        "user_message" => payload["message"].as_str().map(str::to_owned),
        "item_completed" if payload["item"]["type"] == "UserMessage" => {
            Some(skeleton::text_blocks(&payload["item"]["content"]))
        }
        _ => None,
    }
}
