use super::{claude_entries, claude_usage, codex_usage, entries, prompt};
use crate::{date, hook::Harness, local::Tokens, scrub};
use serde_json::Value;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;
use std::rc::Rc;

const HALF_BUDGET: usize = 20_000;
const LINE_LIMIT: usize = 300;

#[derive(Default)]
pub(crate) struct Skeleton {
    head: Vec<Line>,
    tail: VecDeque<Line>,
    head_bytes: usize,
    tail_bytes: usize,
    next: usize,
    turns: Vec<(String, usize)>,
    entry_timestamp: Option<u64>,
    newest_timestamp: Option<u64>,
}

struct Line {
    number: usize,
    timestamp: Option<u64>,
    content: Content,
    bytes: usize,
}

enum Content {
    Text(String),
    Tool(String),
    Tokens(Rc<Cell<u64>>),
}

impl Skeleton {
    pub(crate) fn read(
        path: &Path,
        harness: Harness,
        seen: &mut prompt::PromptDedup,
    ) -> io::Result<Self> {
        let mut reader = Extractor::default();
        match harness {
            Harness::Claude => claude_entries(path, &mut |entry, subagent| {
                reader.skeleton.observe_timestamp(entry);
                reader.claude(entry, subagent, seen);
            })?,
            Harness::Codex => entries(path, &mut |entry| {
                reader.skeleton.observe_timestamp(entry);
                reader.codex(entry, seen);
            })?,
        }
        Ok(reader.skeleton)
    }

    fn observe_timestamp(&mut self, entry: &Value) {
        self.entry_timestamp = entry["timestamp"].as_str().and_then(date::parse_utc_time);
        self.newest_timestamp = self.newest_timestamp.max(self.entry_timestamp);
    }

    pub(crate) fn newest_timestamp(&self) -> Option<u64> {
        self.newest_timestamp
    }

    pub(crate) fn turn_contains(
        &self,
        harness: Harness,
        session: &str,
        turn: &str,
        [first, last]: [usize; 2],
    ) -> bool {
        self.turns.iter().enumerate().any(|(index, (id, start))| {
            *start <= first
                && self.turns.get(index + 1).is_none_or(|(_, end)| last < *end)
                && super::reply_id(harness, session, id) == turn
        })
    }

    fn start_turn(&mut self, id: Option<&str>) {
        if let Some(id) = id
            && self.turns.last().is_none_or(|(last, _)| last != id)
        {
            self.turns.push((id.into(), self.next + 1));
        }
    }

    fn lines(&self) -> impl Iterator<Item = &Line> {
        self.head.iter().chain(&self.tail)
    }

    pub(crate) fn text_lines(&self) -> impl Iterator<Item = &str> {
        self.lines().filter_map(|line| match &line.content {
            Content::Text(text) | Content::Tool(text) => Some(text.as_str()),
            Content::Tokens(_) => None,
        })
    }

    pub(crate) fn render(&self) -> String {
        self.render_range([1, usize::MAX])
    }

    pub(crate) fn render_range(&self, [first, last]: [usize; 2]) -> String {
        use std::fmt::Write;
        let mut output = String::new();
        for line in self
            .lines()
            .filter(|line| (first..=last).contains(&line.number))
        {
            let _ = write!(output, "{} ", line.number);
            match &line.content {
                Content::Text(text) | Content::Tool(text) => output.push_str(text),
                Content::Tokens(tokens) => {
                    if let Some(text) = scrub::scrub(&format!("tokens: {}", tokens.get())) {
                        output.push_str(&text);
                    }
                }
            }
            output.push('\n');
        }
        output
    }

    /// Return costs for a complete retained range that cites at least one unread line.
    pub(crate) fn cost(
        &self,
        [first, last]: [usize; 2],
        correction: bool,
        marker: Option<u64>,
    ) -> Option<(u64, u64)> {
        if first == 0 || last < first {
            return None;
        }
        let mut next = first;
        let (mut tools, mut tokens, mut owner) = (0, 0_u64, false);
        let mut unread = false;
        for line in self
            .lines()
            .filter(|line| (first..=last).contains(&line.number))
        {
            if line.number != next {
                return None;
            }
            next += 1;
            unread |= line.timestamp.is_none_or(|stamp| Some(stamp) > marker);
            match &line.content {
                Content::Tool(_) => tools += 1,
                Content::Tokens(count) => tokens = tokens.saturating_add(count.get()),
                Content::Text(text) => {
                    owner |= text
                        .strip_prefix("owner: ")
                        .is_some_and(|text| !text.replace("[pasted]", "").trim().is_empty());
                }
            }
        }
        (next > last && unread && (!correction || owner)).then_some((tools, tokens))
    }

    fn push(&mut self, make_content: impl FnOnce(usize) -> Content) {
        self.next += 1;
        let prefix = self.next.ilog10() as usize + 2;
        let content = make_content(LINE_LIMIT - prefix);
        let bytes = prefix
            + 1
            + match &content {
                Content::Text(text) | Content::Tool(text) => text.len(),
                Content::Tokens(_) => "tokens: ".len() + 20,
            };
        let line = Line {
            number: self.next,
            timestamp: self.entry_timestamp,
            content,
            bytes,
        };
        if self.tail.is_empty() && self.head_bytes + bytes <= HALF_BUDGET {
            self.head_bytes += bytes;
            self.head.push(line);
        } else {
            self.tail_bytes += bytes;
            self.tail.push_back(line);
            while self.tail_bytes > HALF_BUDGET {
                if let Some(removed) = self.tail.pop_front() {
                    self.tail_bytes -= removed.bytes;
                }
            }
        }
    }

    fn text(&mut self, label: &str, raw: &str) {
        let Some(clean) = scrub::scrub(raw) else {
            return;
        };
        self.clean_text(label, &clean);
    }

    fn clean_text(&mut self, label: &str, clean: &str) {
        if clean.trim().is_empty() {
            return;
        }
        self.push(|limit| {
            let mut text = format!("{label}:");
            text.extend(
                clean
                    .split_whitespace()
                    .flat_map(|word| std::iter::once(' ').chain(word.chars()))
                    .take(limit - text.len()),
            );
            if label == "tool" {
                Content::Tool(text)
            } else {
                Content::Text(text)
            }
        });
    }
}

#[derive(Default)]
struct Extractor {
    skeleton: Skeleton,
    seen: HashSet<u64>,
    claude_tokens: HashMap<String, Rc<Cell<u64>>>,
    codex_tokens: Tokens,
}

impl Extractor {
    fn claude(&mut self, entry: &Value, subagent: bool, seen: &mut prompt::PromptDedup) {
        let message = &entry["message"];
        let uuid = entry["uuid"].as_str();
        let blocks = message["content"].as_array().into_iter().flatten();
        match entry["type"].as_str() {
            Some("assistant") => {
                for block in blocks.filter(|block| block["type"] == "tool_use") {
                    let id = block["id"].as_str();
                    if self.first("tool", id, &(message["id"].as_str().or(uuid), block)) {
                        self.tool(&block["name"], &block["input"]);
                    }
                }
                if let Some((id, tokens)) = claude_usage(entry) {
                    let slot = self.claude_tokens.entry(id.into()).or_insert_with(|| {
                        let slot = Rc::new(Cell::new(0));
                        self.skeleton.push(|_| Content::Tokens(Rc::clone(&slot)));
                        slot
                    });
                    slot.set(total(tokens));
                }
            }
            Some("user") => {
                let owner = (!subagent).then(|| prompt::claude_owner(entry)).flatten();
                if owner.is_some() {
                    self.skeleton.start_turn(uuid);
                }
                for block in blocks
                    .filter(|block| block["type"] == "tool_result" && block["is_error"] == true)
                {
                    if self.first("error", block["tool_use_id"].as_str(), &(uuid, block)) {
                        self.error(&block["content"]);
                    }
                }
                if let Some(raw) = owner
                    && self.first("owner", uuid, entry)
                    && let Some(text) = seen.take(Harness::Claude, entry, &raw)
                {
                    self.skeleton.clean_text("owner", &text);
                }
            }
            Some("system")
                if entry["subtype"] == "compact_boundary" && self.first("compact", uuid, entry) =>
            {
                self.skeleton.text("compact", "context compacted");
            }
            _ => {}
        }
    }

    fn codex(&mut self, entry: &Value, seen: &mut prompt::PromptDedup) {
        if let Some(current) = codex_usage(entry) {
            // Rollout token counts are cumulative and can repeat between turns.
            let delta = total(self.codex_tokens.advance(current));
            if delta > 0 {
                self.skeleton
                    .push(|_| Content::Tokens(Rc::new(Cell::new(delta))));
            }
            return;
        }
        let payload = &entry["payload"];
        let call_id = payload["call_id"].as_str();
        match (entry["type"].as_str(), payload["type"].as_str()) {
            (Some("event_msg"), Some("task_started" | "turn_started")) => {
                self.skeleton.start_turn(payload["turn_id"].as_str());
            }
            (Some("event_msg"), Some("user_message" | "item_completed")) => {
                if let Some(raw) = prompt::codex_owner(entry)
                    && self.first("owner", None, entry)
                    && let Some(text) = seen.take(Harness::Codex, entry, &raw)
                {
                    self.skeleton.clean_text("owner", &text);
                }
            }
            (Some("compacted"), _)
            | (Some("response_item"), Some("compaction"))
            | (Some("event_msg"), Some("context_compacted")) => {
                // The compacted record and context_compacted notification can describe the same event.
                if !matches!(self.skeleton.lines().last().map(|line| &line.content),
                    Some(Content::Text(text)) if text.starts_with("compact:"))
                    && self.first("compact", None, entry)
                {
                    self.skeleton.text("compact", "context compacted");
                }
            }
            (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                if self.first("tool", call_id, entry) {
                    let input = payload.get("arguments").unwrap_or(&payload["input"]);
                    let parsed = input
                        .as_str()
                        .and_then(|raw| serde_json::from_str(raw).ok());
                    self.tool(&payload["name"], parsed.as_ref().unwrap_or(input));
                }
            }
            (
                Some("event_msg"),
                Some("exec_command_end" | "patch_apply_end" | "mcp_tool_call_end"),
            ) => {
                if (payload["exit_code"].as_i64().is_some_and(|code| code != 0)
                    || payload["success"] == false
                    || payload["result"].get("Err").is_some())
                    && self.first("error", call_id, entry)
                {
                    self.error(
                        payload
                            .get("aggregated_output")
                            .filter(|value| {
                                value.as_str().is_some_and(|text| !text.trim().is_empty())
                            })
                            .unwrap_or(&payload["result"]),
                    );
                }
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                let output = &payload["output"];
                if failed_output(output) && self.first("error", call_id, entry) {
                    self.error(output);
                }
            }
            _ => {}
        }
    }

    fn first(&mut self, kind: &str, id: Option<&str>, fallback: &impl Hash) -> bool {
        let mut hash = DefaultHasher::new();
        kind.hash(&mut hash);
        match id.filter(|id| !id.is_empty()) {
            Some(id) => id.hash(&mut hash),
            None => fallback.hash(&mut hash),
        }
        self.seen.insert(hash.finish())
    }

    fn tool(&mut self, name: &Value, input: &Value) {
        let Some(name) = name.as_str() else { return };
        let detail = [
            "command",
            "cmd",
            "file_path",
            "path",
            "pattern",
            "query",
            "description",
        ]
        .into_iter()
        .find_map(|key| input[key].as_str())
        .or_else(|| input.as_str());
        let text = match detail {
            Some(detail) => format!("{name} {detail}"),
            None if input.is_null() => name.into(),
            None => format!("{name} {input}"),
        };
        self.skeleton.text("tool", &text);
    }

    fn error(&mut self, output: &Value) {
        let text = text_blocks(output);
        let text = text.trim();
        self.skeleton
            .text("error", if text.is_empty() { "tool failed" } else { text });
    }
}

fn total(tokens: Tokens) -> u64 {
    tokens.input.saturating_add(tokens.output)
}

fn failed_output(output: &Value) -> bool {
    output["is_error"] == true
        || output.as_str().is_some_and(|text| {
            text.lines().take(8).any(|line| {
                line.strip_prefix("Process exited with code ")
                    .or_else(|| line.strip_prefix("Exit code: "))
                    .and_then(|code| code.trim_end_matches('.').parse::<i64>().ok())
                    .is_some_and(|code| code != 0)
            })
        })
}

pub(crate) fn text_blocks(value: &Value) -> String {
    if let Some(text) = value.as_str().or_else(|| value["text"].as_str()) {
        return text.into();
    }
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| matches!(block["type"].as_str(), Some("text" | "input_text")))
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn owner_text(mut raw: &str) -> String {
    const TAGS: &[&str] = &[
        "system-reminder",
        "task-notification",
        "pasted_content",
        "command-name",
        "command-message",
        "command-args",
        "local-command-caveat",
        "local-command-stdout",
        "local-command-stderr",
    ];
    let mut output = String::new();
    let mut wrappers = Vec::new();
    while let Some((before, after)) = raw.split_once('<') {
        if wrappers.is_empty() {
            output.push_str(before);
        }
        let Some((tag, body)) = after.split_once('>') else {
            if wrappers.is_empty() && !TAGS.iter().any(|tag| after.starts_with(tag)) {
                output.push('<');
                output.push_str(after);
            }
            return output;
        };
        let name = tag
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        if let Some(closing) = name.strip_prefix('/').filter(|name| TAGS.contains(name)) {
            if wrappers.last() == Some(&closing) {
                wrappers.pop();
            }
            raw = body;
        } else if TAGS.contains(&name) {
            if wrappers.is_empty() {
                output.push_str(if name == "pasted_content" {
                    " [pasted] "
                } else {
                    " "
                });
            }
            if !tag.ends_with('/') {
                wrappers.push(name);
            }
            raw = body;
        } else {
            if wrappers.is_empty() {
                output.push('<');
            }
            raw = after;
        }
    }
    if wrappers.is_empty() {
        output.push_str(raw);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{LINE_LIMIT, Skeleton, owner_text};
    use crate::{hook::Harness, local::Scratch, transcript::PromptDedup};
    use serde_json::json;
    use std::fs;
    use std::io::Write;

    #[test]
    fn suppresses_nested_and_incomplete_wrappers() {
        let prompt = "Keep <pasted_content index='1'>one <system-reminder>two</system-reminder> three</pasted_content> here <task-notification>four";
        assert_eq!(
            owner_text(prompt).split_whitespace().collect::<Vec<_>>(),
            ["Keep", "[pasted]", "here"]
        );
    }

    #[test]
    fn keeps_numbered_ends_with_character_and_byte_limits() {
        let mut skeleton = Skeleton::default();
        let long = "é".repeat(400);
        for number in 1..=200 {
            let timestamp = (number == 100).then_some("2026-01-01T00:00:00Z");
            skeleton.observe_timestamp(&json!({"timestamp": timestamp}));
            skeleton.text("owner", &long);
        }
        let text = skeleton.render();
        assert!(text.len() <= 40_000);
        assert!(text.lines().all(|line| line.chars().count() <= LINE_LIMIT));
        assert!(text.starts_with("1 owner: "));
        assert!(
            text.lines()
                .last()
                .is_some_and(|line| line.starts_with("200 owner: "))
        );
        assert!(!text.lines().any(|line| line.starts_with("100 owner: ")));
        assert_eq!(skeleton.cost([1, 200], false, None), None);
        assert_eq!(skeleton.newest_timestamp(), Some(1_767_225_600_000));
    }

    #[test]
    fn reopening_moves_subagent_lines_but_preserves_their_read_status() {
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        let path = scratch.0.join("session.jsonl");
        let subagents = path.with_extension("").join("subagents");
        fs::create_dir_all(&subagents).unwrap();
        fs::write(
            subagents.join("worker.jsonl"),
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"example"}}]}}"#,
        )
        .unwrap();
        let mut main = fs::File::create(&path).unwrap();
        main.write_all(
            br#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"Initial prompt."}}
"#,
        ).unwrap();
        let read = || Skeleton::read(&path, Harness::Claude, &mut PromptDedup::default()).unwrap();
        let first = read();
        let marker = first.newest_timestamp().unwrap();
        assert_eq!(marker, 1_767_225_601_000);
        assert!(first.render_range([2, 2]).starts_with("2 tool:"));

        for (timestamp, content) in [
            (Some("2026-01-01T00:00:02Z"), "Later prompt."),
            (None, "Undated prompt."),
        ] {
            writeln!(
                main,
                "{}",
                json!({"type":"user","timestamp":timestamp,"message":{"content":content}})
            )
            .unwrap();
        }
        let reopened = read();
        assert!(reopened.render_range([4, 4]).starts_with("4 tool:"));
        let cost = |line| reopened.cost([line, line], false, Some(marker));
        assert_eq!(cost(1), None);
        assert_eq!(cost(2), Some((0, 0)));
        assert_eq!(cost(3), Some((0, 0)));
        assert_eq!(cost(4), None);
    }
}
