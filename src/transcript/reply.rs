use super::{entries, prompt, skeleton};
use crate::hook::{self, Harness};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

pub(crate) fn reply_id(harness: Harness, session: &str, turn: &str) -> String {
    hook::config::digest((harness.name(), session, turn))
}

pub(crate) fn replies(
    path: &Path,
    harness: Harness,
    mut emit: impl FnMut(&str, u64, String),
) -> io::Result<()> {
    match harness {
        Harness::Claude => {
            let mut turn = ClaudeTurn::default();
            entries(path, &mut |entry| turn.observe(entry, &mut emit))?;
            turn.finish(&mut emit);
            Ok(())
        }
        Harness::Codex => {
            let mut turn = CodexTurn::default();
            entries(path, &mut |entry| turn.observe(entry, &mut emit))
        }
    }
}

#[derive(Default)]
struct ClaudeTurn {
    owner: Option<String>,
    message: String,
    blocks: BTreeMap<u64, String>,
    timestamp: Option<u64>,
}

impl ClaudeTurn {
    fn finish(&mut self, emit: &mut impl FnMut(&str, u64, String)) {
        if let (Some(owner), Some(stamp)) = (self.owner.take(), self.timestamp.take()) {
            let text = std::mem::take(&mut self.blocks)
                .into_values()
                .collect::<Vec<_>>()
                .join("\n");
            emit(&owner, stamp, text);
        }
        *self = Self::default();
    }

    fn observe(&mut self, entry: &Value, emit: &mut impl FnMut(&str, u64, String)) {
        if entry["isSidechain"] == true || entry["isMeta"] == true {
            return;
        }
        if prompt::claude_owner(entry).is_some() {
            if self.owner.as_deref().is_some() && self.owner.as_deref() == entry["uuid"].as_str() {
                return;
            }
            self.finish(emit);
            self.owner = entry["uuid"].as_str().map(str::to_owned);
        }
        if self.owner.is_none() || entry["type"] != "assistant" {
            return;
        }
        let message = &entry["message"];
        let id = message["id"].as_str().or_else(|| entry["uuid"].as_str());
        if self.timestamp.is_some() && id.is_some_and(|id| id != self.message) {
            self.finish(emit);
            return;
        }
        if message["stop_reason"] == "end_turn"
            && let (Some(id), Some(stamp)) = (id, prompt::timestamp(entry))
        {
            let text = skeleton::text_blocks(&message["content"]);
            if !text.trim().is_empty() {
                self.message = id.into();
                self.timestamp.get_or_insert(stamp);
                self.blocks
                    .insert(entry["apiBlockIndex"].as_u64().unwrap_or_default(), text);
            }
        }
    }
}

#[derive(Default)]
struct CodexTurn {
    id: String,
    owner: bool,
    accepts_user: bool,
    reply: Option<(u64, String)>,
}

impl CodexTurn {
    fn observe(&mut self, entry: &Value, emit: &mut impl FnMut(&str, u64, String)) {
        let payload = &entry["payload"];
        let id = payload["turn_id"].as_str();
        match (entry["type"].as_str(), payload["type"].as_str()) {
            (Some("event_msg"), Some("task_started" | "turn_started")) => {
                let trigger = &payload["turn_attribution"]["turn_trigger"];
                *self = Self {
                    id: id.unwrap_or_default().into(),
                    accepts_user: payload["root_turn_id"]
                        .as_str()
                        .is_none_or(|root| Some(root) == id)
                        && (trigger.is_null() || trigger == "user"),
                    ..Self::default()
                };
            }
            (Some("event_msg"), Some("task_complete" | "turn_complete"))
                if id == Some(&self.id) && !self.id.is_empty() =>
            {
                if self.owner
                    && let Some((stamp, text)) = self.reply.take()
                {
                    emit(&self.id, stamp, text);
                }
                *self = Self::default();
            }
            (Some("event_msg"), Some("turn_aborted")) => *self = Self::default(),
            _ if self.accepts_user && (id.is_none() || id == Some(&self.id)) => {
                if prompt::codex_owner(entry).is_some() {
                    self.owner = true;
                }
                if self.owner
                    && let Some(text) = codex_final(entry)
                    && let Some(stamp) = prompt::timestamp(entry)
                {
                    self.reply = Some((stamp, text));
                }
            }
            _ => {}
        }
    }
}

fn codex_final(entry: &Value) -> Option<String> {
    let payload = &entry["payload"];
    let text = match (entry["type"].as_str(), payload["type"].as_str()) {
        (Some("response_item"), Some("message"))
            if payload["role"] == "assistant" && payload["phase"] == "final_answer" =>
        {
            payload["content"]
                .as_array()?
                .iter()
                .filter(|block| block["type"] == "output_text")
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        }
        (Some("event_msg"), Some("item_completed"))
            if payload["item"]["type"] == "AgentMessage"
                && payload["item"]["phase"] == "final_answer" =>
        {
            skeleton::text_blocks(&payload["item"]["content"])
        }
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}
