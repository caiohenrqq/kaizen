use super::scenario::Harness;
use crate::local::Tokens;
use serde_json::Value;

#[derive(Default)]
pub(super) struct Events {
    pub metadata: crate::transcript::Metadata,
    pub tokens: Option<Tokens>,
    pub cost: Option<f64>,
    pub failed: bool,
    calls: Vec<(String, String)>,
    skills: Vec<(String, String)>,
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

    pub fn called(&self, name: &str, input: Option<&str>) -> bool {
        self.calls
            .iter()
            .any(|(tool, args)| tool == name && input.is_none_or(|text| args.contains(text)))
    }

    fn claude(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("assistant" | "user") => self.claude_calls(&event["message"]["content"]),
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

    fn claude_calls(&mut self, content: &Value) {
        let Some(blocks) = content.as_array() else {
            return;
        };
        for block in blocks {
            match block["type"].as_str() {
                Some("tool_use") => match block["name"].as_str() {
                    Some("Skill") => {
                        if let Some(id) = block["id"].as_str() {
                            self.skills.push((id.into(), block["input"].to_string()));
                        }
                    }
                    Some(name) => self.calls.push((name.into(), block["input"].to_string())),
                    None => (),
                },
                Some("tool_result") if block["is_error"] != true => {
                    if let Some(index) = self
                        .skills
                        .iter()
                        .position(|(id, _)| block["tool_use_id"] == id.as_str())
                    {
                        let (_, input) = self.skills.swap_remove(index);
                        self.calls.push(("Skill".into(), input));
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
            Some("item.completed") => self.codex_call(&event["item"]),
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

    fn codex_call(&mut self, item: &Value) {
        let Some(kind) = item["type"].as_str() else {
            return;
        };
        let (name, input) = match kind {
            "command_execution" if item["exit_code"] == 0 => (
                kind.into(),
                item["command"].as_str().unwrap_or_default().into(),
            ),
            "mcp_tool_call" if item["status"] == "completed" => {
                let (Some(server), Some(tool)) = (item["server"].as_str(), item["tool"].as_str())
                else {
                    return;
                };
                (
                    format!("mcp__{server}__{tool}"),
                    item["arguments"].to_string(),
                )
            }
            "web_search" => (
                kind.into(),
                item["query"].as_str().unwrap_or_default().into(),
            ),
            "file_change" if item["status"] == "completed" => {
                (kind.into(), item["changes"].to_string())
            }
            _ => return,
        };
        self.calls.push((name, input));
    }
}
