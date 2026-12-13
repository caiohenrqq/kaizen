use super::scenario::Harness;
use crate::claude_result::api_error;
use crate::local::Tokens;
use regex_lite::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

pub(super) enum ToolName {
    Native(String),
    ShellAttempt,
    ShellSuccess,
}

impl From<&str> for ToolName {
    fn from(name: &str) -> Self {
        Self::Native(name.into())
    }
}

impl ToolName {
    pub fn label(&self) -> &str {
        match self {
            Self::Native(name) => name,
            Self::ShellAttempt => "command_execution",
            Self::ShellSuccess => "Bash",
        }
    }
}

enum Event {
    Text {
        text: String,
        message_id: Option<String>,
    },
    Tool {
        name: String,
        input: Option<String>,
        shell_write: bool,
        shell_input: Option<String>,
    },
    // A failed completion without a start event was invisible to native checks.
    CodexAttempt(String),
}

impl Event {
    fn matches_tool(&self, names: &[ToolName], input_contains: Option<&str>) -> bool {
        names.iter().any(|candidate| {
            let input = match (candidate, self) {
                (ToolName::Native(tool), Self::Tool { name, input, .. }) if tool == name => {
                    input.as_deref()
                }
                (
                    ToolName::ShellAttempt | ToolName::ShellSuccess,
                    Self::Tool {
                        name, shell_input, ..
                    },
                ) if name == candidate.label() => shell_input.as_deref(),
                (ToolName::ShellAttempt, Self::CodexAttempt(input)) => Some(input.as_str()),
                _ => None,
            };
            input.is_some_and(|input| input_contains.is_none_or(|text| input.contains(text)))
        })
    }

    fn is_edit(&self) -> bool {
        matches!(self, Self::Tool { name, .. }
            if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
                | "file_change" | "apply_patch"))
    }

    fn is_write(&self) -> bool {
        self.is_edit()
            || matches!(
                self,
                Self::Tool {
                    shell_write: true,
                    ..
                }
            )
    }
}

fn shell_writes(command: &str) -> bool {
    shell_writes_inner(command, true)
}

fn shell_writes_inner(command: &str, unwrap_shell: bool) -> bool {
    // Keep quoted arguments together so operators in prose do not look like shell syntax.
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        #[expect(clippy::unwrap_used, reason = "constant shell token pattern")]
        Regex::new(
            r#"#[^\n]*|'[^']*'|"(?:\\.|[^"\\])*"|[0-9]*>&[ \t]*(?:[0-9]+|-)|[0-9]*(?:>\||&?>>|&?>)|<+|[;\n&|()]|(?:\\.|[^ \t\r\n'"<>;&|()\\])+"#,
        )
        .unwrap()
    });
    let mut tokens = TOKENS.find_iter(command).map(|token| token.as_str());
    let mut program = "";
    while let Some(token) = tokens.next() {
        let operator = token.trim_start_matches(|c: char| c.is_ascii_digit());
        match operator {
            ">" | ">>" | "&>" | "&>>" | ">|" => {
                if tokens
                    .next()
                    .is_some_and(|path| unquote(path) != "/dev/null")
                {
                    return true;
                }
            }
            ";" | "\n" | "&" | "|" | "(" | ")" => program = "",
            _ if program.is_empty() => {
                let name = unquote(token).rsplit('/').next().unwrap_or_default();
                match name {
                    "tee" | "mv" | "cp" | "rm" | "patch" => return true,
                    "!" | "{" | "command" | "env" | "if" | "then" | "else" | "do" => (),
                    _ if operator.starts_with(['<', '>', '#']) || token.contains('=') => {}
                    _ => program = name,
                }
            }
            _ if program == "sed" => {
                let flag = unquote(token);
                if flag == "--in-place"
                    || flag.starts_with("--in-place=")
                    || flag
                        .strip_prefix('-')
                        .is_some_and(|short| !short.starts_with('-') && short.contains('i'))
                {
                    return true;
                }
            }
            _ if program == "git" => match token {
                "apply" | "mv" => return true,
                "-C" | "-c" | "--git-dir" | "--work-tree" => {
                    tokens.next();
                }
                _ if token.starts_with('-') => (),
                _ => program = "git-subcommand",
            },
            _ if unwrap_shell
                && matches!(program, "bash" | "sh")
                && token.starts_with('-')
                && token.contains('c')
                && tokens
                    .next()
                    .is_some_and(|body| shell_writes_inner(unquote(body), false)) =>
            {
                return true;
            }
            _ => (),
        }
    }
    false
}

fn unquote(token: &str) -> &str {
    token.trim_matches(['\'', '"'])
}

#[derive(Default)]
pub(super) struct Events {
    pub metadata: crate::transcript::Metadata,
    pub tokens: Option<Tokens>,
    pub cost: Option<f64>,
    pub failed: bool,
    pub failure_detail: String,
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

    pub fn called(&self, names: &[ToolName], input: Option<&str>) -> bool {
        self.ordered
            .iter()
            .any(|event| event.matches_tool(names, input))
    }

    pub fn loaded_any_skill(&self, skills: &[String]) -> bool {
        !skills.is_empty()
            && self.ordered.iter().any(|event| match event {
                Event::Tool {
                    name,
                    input: Some(input),
                    ..
                } if name == "Skill" => serde_json::from_str::<Value>(input).is_ok_and(|args| {
                    args["skill"]
                        .as_str()
                        .is_some_and(|name| skills.iter().any(|skill| skill == name))
                }),
                _ => false,
            })
    }

    pub fn called_before(
        &self,
        names: &[ToolName],
        input: Option<&str>,
        before: &ToolName,
    ) -> bool {
        let mut events = self.ordered.iter();
        events.any(|event| event.matches_tool(names, input))
            && events.any(|event| event.matches_tool(std::slice::from_ref(before), None))
    }

    pub fn called_before_writes(&self, names: &[ToolName], input: &str, target: &str) -> bool {
        self.ordered
            .iter()
            .take_while(|event| {
                !(event.is_edit()
                    && matches!(event, Event::Tool { input: Some(input), .. } if input.contains(target)))
            })
            .any(|event| event.matches_tool(names, Some(input)))
    }

    pub fn text_before_writes(&self, pattern: Option<&Regex>) -> bool {
        self.ordered
            .iter()
            .take_while(|event| !event.is_write())
            .any(|event| {
                matches!(event, Event::Text { text, .. }
                if pattern.is_none_or(|regex| regex.is_match(text)))
            })
    }

    pub fn final_text(&self) -> Option<&str> {
        match self
            .ordered
            .iter()
            .rfind(|event| !matches!(event, Event::CodexAttempt(_)))?
        {
            Event::Text { text, .. } => Some(text),
            Event::Tool { .. } | Event::CodexAttempt(_) => None,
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

    fn tool(&mut self, name: String, input: Option<String>, id: Option<&str>, shell_write: bool) {
        let input = match id {
            Some(id) => {
                self.pending.insert(id.into(), (self.ordered.len(), input));
                None
            }
            None => input,
        };
        self.ordered.push(Event::Tool {
            name,
            input,
            shell_write,
            shell_input: None,
        });
    }

    fn claude(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some(kind @ ("assistant" | "user")) => {
                self.claude_blocks(&event["message"], kind == "assistant");
            }
            Some("result") => {
                self.tokens = Tokens::from_claude(&event["usage"]).or(self.tokens);
                self.cost = event["total_cost_usd"].as_f64().filter(|cost| *cost >= 0.0);
                let subtype = event["subtype"].as_str();
                self.failed |= event["is_error"] == true
                    || subtype.is_some_and(|subtype| subtype != "success");
                let mut detail = match subtype {
                    Some(
                        subtype @ ("error_during_execution"
                        | "error_max_turns"
                        | "error_max_budget_usd"
                        | "error_max_structured_output_retries"),
                    ) => format!(". Claude result: {subtype}"),
                    _ => String::new(),
                };
                detail.push_str(&api_error(event));
                if !detail.is_empty() {
                    self.failure_detail = detail;
                }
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
                            self.tool(
                                "Skill".into(),
                                Some(block["input"].to_string()),
                                Some(id),
                                false,
                            );
                        }
                    }
                    Some("Bash") => {
                        let command = block["input"]["command"].as_str();
                        if let (Some(id), Some(command)) = (block["id"].as_str(), command) {
                            self.pending
                                .insert(id.into(), (self.ordered.len(), Some(command.into())));
                        }
                        self.tool(
                            "Bash".into(),
                            Some(block["input"].to_string()),
                            None,
                            command.is_some_and(shell_writes),
                        );
                    }
                    Some(name) => {
                        self.tool(name.into(), Some(block["input"].to_string()), None, false);
                    }
                    None => (),
                },
                Some("tool_result") => {
                    if let Some(id) = block["tool_use_id"].as_str()
                        && let Some((index, args)) = self.pending.remove(id)
                        && block["is_error"] != true
                        && let Event::Tool {
                            name,
                            input,
                            shell_input,
                            ..
                        } = &mut self.ordered[index]
                    {
                        if name == "Bash" {
                            *shell_input = args;
                        } else {
                            *input = args;
                        }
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
            self.tool(
                kind.into(),
                None,
                Some(id),
                kind == "command_execution" && item["command"].as_str().is_some_and(shell_writes),
            );
            if kind == "command_execution"
                && let Some(Event::Tool { shell_input, .. }) = self.ordered.last_mut()
            {
                *shell_input = codex_shell_input(item);
            }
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
        let shell_write =
            kind == "command_execution" && item["command"].as_str().is_some_and(shell_writes);
        let translated = if kind == "command_execution" {
            codex_shell_input(item)
        } else {
            None
        };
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
            "command_execution" if shell_write => (kind.into(), None),
            "command_execution" => {
                if let Some(input) = translated {
                    let event = started.and_then(|(index, _)| self.ordered.get_mut(index));
                    if let Some(Event::Tool { shell_input, .. }) = event {
                        shell_input.get_or_insert(input);
                    } else {
                        self.ordered.push(Event::CodexAttempt(input));
                    }
                }
                return;
            }
            _ => return,
        };
        if let Some((index, _)) = started {
            if let Event::Tool {
                name: old_name,
                input: old_input,
                shell_input,
                shell_write: old_write,
            } = &mut self.ordered[index]
            {
                *old_name = name;
                *old_input = input;
                *old_write |= shell_write;
                *shell_input = translated.or_else(|| shell_input.take());
            }
        } else {
            self.tool(name, input, None, shell_write);
            if let Some(Event::Tool { shell_input, .. }) = self.ordered.last_mut() {
                *shell_input = translated;
            }
        }
    }
}

fn codex_shell_input(item: &Value) -> Option<String> {
    let command = item["command"].as_str()?;
    Some(serde_json::json!({"command": command}).to_string())
}
