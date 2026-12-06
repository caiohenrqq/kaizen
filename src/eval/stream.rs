use super::scenario::Harness;
use crate::local::Tokens;
use serde_json::Value;
use std::collections::HashMap;

enum Event {
    Text {
        text: String,
        message_id: Option<String>,
    },
    Tool {
        name: String,
        input: Option<String>,
    },
}

impl Event {
    fn matches_tool(&self, names: &[impl AsRef<str>], input_contains: Option<&str>) -> bool {
        matches!(self, Self::Tool { name, input: Some(input) }
            if names.iter().any(|candidate| candidate.as_ref() == name)
                && input_contains.is_none_or(|text| input.contains(text)))
    }

    fn is_write(&self) -> bool {
        matches!(self, Self::Tool { name, .. }
            if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
                | "file_change" | "apply_patch"))
    }
}

#[derive(Default)]
pub(super) struct Events {
    pub metadata: crate::transcript::Metadata,
    pub tokens: Option<Tokens>,
    pub cost: Option<f64>,
    pub failed: bool,
    ordered: Vec<Event>,
    pending: HashMap<String, (usize, Option<String>)>,
}

impl Events {
    pub fn record(&mut self, harness: Harness, line: &str) -> Result<(), String> {
        if line.trim().is_empty() {
            return Ok(());
        }
        let event: Value = serde_json::from_str(line).map_err(|error| {
            format!(
                "invalid {} event JSON at column {}",
                harness.name(),
                error.column()
            )
        })?;
        self.metadata.observe(harness, &event);
        match harness {
            Harness::Claude => self.claude(&event),
            Harness::Codex => self.codex(&event),
        }
        Ok(())
    }

    pub fn over_cap(&self, cap: u64) -> bool {
        self.tokens.is_some_and(|tokens| {
            tokens
                .input
                .saturating_sub(tokens.cached_input)
                .checked_add(tokens.output)
                .is_none_or(|total| total > cap)
        })
    }

    pub fn called(&self, names: &[impl AsRef<str>], input: Option<&str>) -> bool {
        self.ordered
            .iter()
            .any(|event| event.matches_tool(names, input))
    }

    pub fn called_before(&self, names: &[String], input: Option<&str>, before: &str) -> bool {
        let mut events = self.ordered.iter();
        events.any(|event| event.matches_tool(names, input))
            && events.any(|event| event.matches_tool(&[before], None))
    }

    pub fn text_before_writes(&self) -> bool {
        self.ordered
            .iter()
            .find(|event| matches!(event, Event::Text { .. }) || event.is_write())
            .is_some_and(|event| matches!(event, Event::Text { .. }))
    }

    pub fn final_text(&self) -> Option<&str> {
        match self.ordered.last()? {
            Event::Text { text, .. } => Some(text),
            Event::Tool { .. } => None,
        }
    }

    fn text(&mut self, text: &Value, message_id: Option<&str>, same_envelope: bool) {
        let Some(text) = text.as_str().filter(|text| !text.trim().is_empty()) else {
            return;
        };
        // Claude can deliver blocks from the same message in separate stream envelopes.
        if let Some(Event::Text {
            text: previous,
            message_id: previous_id,
        }) = self.ordered.last_mut()
            && (same_envelope || message_id.is_some_and(|id| previous_id.as_deref() == Some(id)))
        {
            previous.push('\n');
            previous.push_str(text);
        } else {
            self.ordered.push(Event::Text {
                text: text.into(),
                message_id: message_id.map(str::to_owned),
            });
        }
    }

    fn tool(&mut self, name: String, input: Option<String>, id: Option<&str>) {
        let input = match id {
            Some(id) => {
                self.pending.insert(id.into(), (self.ordered.len(), input));
                None
            }
            None => input,
        };
        self.ordered.push(Event::Tool { name, input });
    }

    fn claude(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some(kind @ ("assistant" | "user")) => {
                self.claude_blocks(&event["message"], kind == "assistant");
            }
            Some("result") => {
                self.tokens = Tokens::from_claude(&event["usage"]).or(self.tokens);
                self.cost = event["total_cost_usd"].as_f64().filter(|cost| *cost >= 0.0);
                self.failed |= event["is_error"] == true
                    || event["subtype"]
                        .as_str()
                        .is_some_and(|subtype| subtype != "success");
            }
            _ => (),
        }
    }

    fn claude_blocks(&mut self, message: &Value, assistant: bool) {
        let Some(blocks) = message["content"].as_array() else {
            return;
        };
        let mut same_envelope = false;
        for block in blocks {
            match block["type"].as_str() {
                Some("text") if assistant => {
                    self.text(&block["text"], message["id"].as_str(), same_envelope);
                    same_envelope |= block["text"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty());
                }
                Some("tool_use") => match block["name"].as_str() {
                    Some("Skill") => {
                        if let Some(id) = block["id"].as_str() {
                            // Keep the input pending until the skill's tool result confirms it.
                            self.tool("Skill".into(), Some(block["input"].to_string()), Some(id));
                        }
                    }
                    Some(name) => self.tool(name.into(), Some(block["input"].to_string()), None),
                    None => (),
                },
                Some("tool_result") => {
                    if let Some(id) = block["tool_use_id"].as_str()
                        && let Some((index, args)) = self.pending.remove(id)
                        && block["is_error"] != true
                        && let Event::Tool { input, .. } = &mut self.ordered[index]
                    {
                        *input = args;
                    }
                }
                _ => (),
            }
        }
    }

    fn codex(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("turn.completed") => self.codex_usage(&event["usage"]),
            Some("token_count") => self.codex_usage(&event["info"]["total_token_usage"]),
            Some("event_msg") if event["payload"]["type"] == "token_count" => {
                self.codex_usage(&event["payload"]["info"]["total_token_usage"]);
            }
            Some("turn.failed") => self.failed = true,
            Some("item.started") => self.codex_started(&event["item"]),
            Some("item.completed") => self.codex_completed(&event["item"]),
            _ => (),
        }
    }

    fn codex_usage(&mut self, usage: &Value) {
        if let (Some(input), Some(output)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            let tokens = Tokens {
                input,
                cached_input: usage["cached_input_tokens"].as_u64().unwrap_or_default(),
                output,
                reasoning_output: usage["reasoning_output_tokens"]
                    .as_u64()
                    .unwrap_or_default(),
                ..Tokens::default()
            };
            let totals = self.tokens.get_or_insert_with(Tokens::default);
            totals.advance(tokens);
        }
    }

    fn codex_started(&mut self, item: &Value) {
        if let (Some(kind), Some(id)) = (item["type"].as_str(), item["id"].as_str())
            && matches!(
                kind,
                "command_execution" | "mcp_tool_call" | "web_search" | "file_change"
            )
        {
            self.tool(kind.into(), None, Some(id));
        }
    }

    fn codex_completed(&mut self, item: &Value) {
        let Some(kind) = item["type"].as_str() else {
            return;
        };
        if kind == "agent_message" {
            self.text(&item["text"], None, false);
            return;
        }
        let started = item["id"].as_str().and_then(|id| self.pending.remove(id));
        let (name, input) = match kind {
            "command_execution" if item["exit_code"] == 0 => (
                kind.into(),
                Some(item["command"].as_str().unwrap_or_default().into()),
            ),
            "mcp_tool_call" if item["status"] == "completed" => {
                let (Some(server), Some(tool)) = (item["server"].as_str(), item["tool"].as_str())
                else {
                    return;
                };
                (
                    format!("mcp__{server}__{tool}"),
                    Some(item["arguments"].to_string()),
                )
            }
            "web_search" => (
                kind.into(),
                Some(item["query"].as_str().unwrap_or_default().into()),
            ),
            "file_change" => (
                kind.into(),
                (item["status"] == "completed").then(|| item["changes"].to_string()),
            ),
            _ => return,
        };
        if let Some((index, _)) = started {
            self.ordered[index] = Event::Tool { name, input };
        } else {
            self.tool(name, input, None);
        }
    }
}
