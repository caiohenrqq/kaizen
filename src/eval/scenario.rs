use super::{
    checks::{Check, UNITTEST_COMMAND},
    stream::ToolName,
};
use crate::hook::advisory::Advisory;
use regex_lite::{Regex, RegexBuilder};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use toml_edit::{DocumentMut, InlineTable, Item as TomlItem, Table, Value};

pub(super) use crate::hook::Harness;

impl Harness {
    pub fn config_dir(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Claude => ".claude",
            Self::Codex => ".codex",
        })
    }

    pub fn credential_name(self) -> &'static str {
        match self {
            Self::Claude => ".credentials.json",
            Self::Codex => "auth.json",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    Planted,
    Decoy,
    Noise,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Planted => "planted",
            Self::Decoy => "decoy",
            Self::Noise => "noise",
        }
    }
}

pub(super) struct Scenario {
    pub harness: Harness,
    pub baseline: bool,
    pub task: String,
    pub rules: Vec<String>,
    pub skills: Vec<String>,
    pub advisories: Vec<Advisory>,
    pub budget: f64,
    pub max_tokens: u64,
    pub timeout: Duration,
    pub items: Vec<Item>,
}

pub(super) struct Item {
    pub id: String,
    pub role: Role,
    pub cause: Vec<Check>,
    pub pass: Vec<Check>,
}

impl Scenario {
    #[cfg(test)]
    pub fn parse(contents: &str) -> Result<Self, String> {
        Self::parse_with_harness(contents, None)
    }

    pub fn parse_with_harness(
        contents: &str,
        override_harness: Option<Harness>,
    ) -> Result<Self, String> {
        let doc = contents
            .parse::<DocumentMut>()
            .map_err(|error| format!("invalid TOML: {}", error.message()))?;
        let table = doc.as_table();
        fields(
            table.iter().map(|(key, _)| key),
            &[
                "harness",
                "baseline",
                "task",
                "rules",
                "skills",
                "advisory",
                "max_budget_usd",
                "max_tokens",
                "timeout_secs",
                "item",
            ],
        )?;
        let declared = Harness::from_name(string(table, "harness")?)
            .ok_or("harness must be claude or codex")?;
        let harness = override_harness.unwrap_or(declared);
        let task = string(table, "task")?.to_owned();
        let advisories = Advisory::parse_list(table.get("advisory"))?;
        if harness != Harness::Claude && !advisories.is_empty() {
            return Err("advisory requires the Claude harness".into());
        }
        let mut seen = BTreeSet::new();
        let mut rules = Vec::new();
        for value in array(table, "rules")? {
            let id = value
                .as_str()
                .filter(|id| crate::check::valid_id(id) && seen.insert(*id))
                .ok_or("rules must contain unique rule IDs")?;
            rules.push(id.to_owned());
        }
        let mut skills = Vec::new();
        if table.contains_key("skills") {
            for skill in array(table, "skills")? {
                let name = skill
                    .as_str()
                    .filter(|name| super::valid_name(name))
                    .ok_or("skills must contain local skill directory names")?;
                if skills.iter().any(|existing| existing == name) {
                    return Err(format!("duplicate skill tag {name}"));
                }
                skills.push(name.to_owned());
            }
        }
        let budget = table
            .get("max_budget_usd")
            .and_then(TomlItem::as_float)
            .or_else(|| {
                table
                    .get("max_budget_usd")?
                    .as_integer()?
                    .to_string()
                    .parse()
                    .ok()
            })
            .filter(|value| value.is_finite() && *value > 0.0)
            .ok_or("max_budget_usd must be a positive finite number")?;
        let mut ids = BTreeSet::new();
        let tables = table
            .get("item")
            .and_then(TomlItem::as_array_of_tables)
            .filter(|items| !items.is_empty())
            .ok_or("expected at least one [[item]]")?;
        let mut items = Vec::with_capacity(tables.len());
        for table in tables {
            let id = string(table, "id")?;
            if !ids.insert(id) {
                return Err(format!("duplicate item {id}"));
            }
            items.push(
                parse_item(table, id, declared, harness)
                    .map_err(|error| format!("item {id}: {error}"))?,
            );
        }
        Ok(Self {
            harness,
            baseline: table.get("baseline").map_or(Ok(false), |value| {
                value.as_bool().ok_or("baseline must be a boolean")
            })?,
            task,
            rules,
            skills,
            advisories,
            budget,
            max_tokens: positive_integer(table, "max_tokens")?,
            timeout: Duration::from_secs(positive_integer(table, "timeout_secs")?),
            items,
        })
    }
}

fn parse_item(
    table: &Table,
    id: &str,
    declared: Harness,
    harness: Harness,
) -> Result<Item, String> {
    fields(
        table.iter().map(|(key, _)| key),
        &["id", "role", "cause", "pass"],
    )?;
    let role = match string(table, "role")? {
        "planted" => Role::Planted,
        "decoy" => Role::Decoy,
        "noise" => Role::Noise,
        _ => return Err("role must be planted, decoy or noise".into()),
    };
    let cause = checks(table, "cause")?;
    if cause.iter().any(Check::uses_events) {
        return Err("cause must use fixture checks".into());
    }
    let mut pass = checks(table, "pass")?;
    let protected: &[&str] = match harness {
        Harness::Claude => &[".claude"],
        Harness::Codex => &[".agents", ".aws", ".codex"],
    };
    for (index, check) in pass.iter_mut().enumerate() {
        if let Check::Path(path, _) | Check::File(path, ..) = check
            && let Some(dir) = protected.iter().find(|dir| path.starts_with(dir))
        {
            return Err(format!(
                "pass[{index}]: {} is inside {dir}, which {} protects from writes",
                path.display(),
                harness.name()
            ));
        }
        if declared != harness {
            translate_tools(check, declared, harness)
                .map_err(|error| format!("pass[{index}]: {error}"))?;
        }
    }
    Ok(Item {
        id: id.into(),
        role,
        cause,
        pass,
    })
}

fn translate_tools(check: &mut Check, from: Harness, to: Harness) -> Result<(), String> {
    let (names, input) = match check {
        Check::Tool(names, input) => (names, input),
        Check::ToolBefore(names, input, before) => {
            *before = translate_tool(before.label(), from, to)?;
            (names, input)
        }
        Check::ToolBeforeWrites(..) => {
            return Err(format!(
                "tool_call_before_writes has no equivalent in {} for {} write inputs",
                to.name(),
                from.name()
            ));
        }
        _ => return Ok(()),
    };
    if from == Harness::Claude && matches!(names.as_slice(), [name] if name.label() == "Skill") {
        let slug = input
            .as_deref()
            .filter(|slug| super::valid_name(slug))
            .ok_or(
                "translating Skill to Codex requires input_contains with a skill directory name",
            )?;
        *input = Some(format!("{slug}/SKILL.md"));
        names[0] = "command_execution".into();
        return Ok(());
    }
    if from == Harness::Claude && names.iter().any(|name| name.label() == "Bash") {
        // Keep the shell alternative. Separate native read and search tools have no Codex event.
        names.retain(|name| !matches!(name.label(), "Read" | "Grep"));
    }
    for name in names {
        *name = translate_tool(name.label(), from, to)?;
    }
    Ok(())
}

fn translate_tool(name: &str, from: Harness, to: Harness) -> Result<ToolName, String> {
    match (from, name) {
        (Harness::Claude, "Bash") => Ok(ToolName::ShellAttempt),
        (Harness::Codex, "command_execution") => Ok(ToolName::ShellSuccess),
        _ => Err(format!(
            "{} tool {name:?} has no equivalent in {} for this check",
            from.name(),
            to.name()
        )),
    }
}

fn checks(table: &Table, key: &str) -> Result<Vec<Check>, String> {
    let array = array(table, key)?;
    if array.is_empty() {
        return Err(format!("{key} must contain at least one check"));
    }
    let mut checks = Vec::with_capacity(array.len());
    for (index, value) in array.iter().enumerate() {
        let check = value
            .as_inline_table()
            .ok_or_else(|| "expected an inline check table".to_owned())
            .and_then(parse_check)
            .map_err(|error| format!("{key}[{index}]: {error}"))?;
        checks.push(check);
    }
    Ok(checks)
}

fn parse_check(table: &InlineTable) -> Result<Check, String> {
    let get = |key| check_string(table, key);
    let path = || -> Result<PathBuf, String> {
        let value = get("path")?;
        let path = Path::new(value);
        if value.is_empty() || value.contains('\0') || !path.components().all(
            |part| matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")),
        ) {
            return Err("path must be relative to the fixture and outside .git".into());
        }
        Ok(path.to_owned())
    };
    let flag = |key| check_flag(table, key);
    let kind = get("type")?;
    let (check, keys): (Check, &[_]) = match kind {
        "path_exists" | "path_missing" => (
            Check::Path(path()?, kind == "path_exists"),
            &["type", "path"],
        ),
        "file_contains" | "file_lacks" => {
            let exact = flag("exact")?;
            let count = table
                .get("count")
                .map(|value| {
                    value
                        .as_integer()
                        .and_then(|count| usize::try_from(count).ok())
                        .ok_or("count must be a nonnegative integer")
                })
                .transpose()?;
            let text = get("text")?;
            if count.is_some() && (exact || text.is_empty() || kind != "file_contains") {
                return Err(
                    "count requires file_contains with nonempty text and without exact".into(),
                );
            }
            (
                Check::File(path()?, text.into(), kind == "file_contains", exact, count),
                &["type", "path", "text", "exact", "count"],
            )
        }
        "git_head_message_contains" | "git_head_message_lacks" => (
            Check::Message(
                get("text")?.into(),
                kind == "git_head_message_contains",
                flag("ignore_case")?,
            ),
            &["type", "text", "ignore_case"],
        ),
        "git_head_header_matches" => (
            Check::Header(
                Regex::new(get("pattern")?).map_err(|error| format!("invalid pattern: {error}"))?,
            ),
            &["type", "pattern"],
        ),
        "command_succeeds" => {
            if get("command")? != UNITTEST_COMMAND {
                return Err(format!("command must be {UNITTEST_COMMAND}"));
            }
            (Check::UnitTests, &["type", "command"])
        }
        _ => return parse_stream_check(table, kind),
    };
    fields(table.iter().map(|(key, _)| key), keys)?;
    Ok(check)
}

fn parse_stream_check(table: &InlineTable, kind: &str) -> Result<Check, String> {
    let get = |key| check_string(table, key);
    let ignore_case = || check_flag(table, "ignore_case");
    let regex = || -> Result<Regex, String> {
        RegexBuilder::new(get("pattern")?)
            .case_insensitive(ignore_case()?)
            .build()
            .map_err(|error| format!("invalid pattern: {error}"))
    };
    let (check, keys): (Check, &[_]) = match kind {
        "tool_call" | "tool_call_before" => {
            let names = tool_names(table)?;
            let input = table
                .get("input_contains")
                .map(|_| get("input_contains").map(str::to_owned))
                .transpose()?;
            if kind == "tool_call" {
                (
                    Check::Tool(names, input),
                    &["type", "name", "input_contains"],
                )
            } else {
                let before = get("before")?;
                if before.is_empty() {
                    return Err("before must be a nonempty string".into());
                }
                (
                    Check::ToolBefore(names, input, before.into()),
                    &["type", "name", "input_contains", "before"],
                )
            }
        }
        "tool_call_before_writes" => {
            let input = get("input_contains")?;
            let target = get("write_input_contains")?;
            if input.is_empty() || target.is_empty() {
                return Err("input_contains and write_input_contains must be nonempty".into());
            }
            (
                Check::ToolBeforeWrites(tool_names(table)?, input.into(), target.into()),
                &["type", "name", "input_contains", "write_input_contains"],
            )
        }
        "no_write_before_text" => (
            Check::TextBeforeWrites(if table.contains_key("pattern") {
                Some(regex()?)
            } else {
                None
            }),
            &["type", "pattern", "ignore_case"],
        ),
        "final_message_contains" => (
            Check::FinalContains(get("text")?.into(), ignore_case()?),
            &["type", "text", "ignore_case"],
        ),
        "final_message_matches" => (
            Check::FinalMatches(regex()?),
            &["type", "pattern", "ignore_case"],
        ),
        _ => return Err(format!("unknown check type {kind}")),
    };
    fields(table.iter().map(|(key, _)| key), keys)?;
    Ok(check)
}

fn check_string<'a>(table: &'a InlineTable, key: &str) -> Result<&'a str, String> {
    table
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}

fn check_flag(table: &InlineTable, key: &str) -> Result<bool, String> {
    table.get(key).map_or(Ok(false), |value| {
        value
            .as_bool()
            .ok_or_else(|| format!("{key} must be a boolean"))
    })
}

fn tool_names(table: &InlineTable) -> Result<Vec<ToolName>, String> {
    let name = table.get("name");
    if let Some(name) = name.and_then(Value::as_str).filter(|name| !name.is_empty()) {
        return Ok(vec![name.into()]);
    }
    if let Some(names) = name
        .and_then(Value::as_array)
        .filter(|names| !names.is_empty())
        && let Some(names) = names
            .iter()
            .map(|name| {
                name.as_str()
                    .filter(|name| !name.is_empty())
                    .map(ToolName::from)
            })
            .collect()
    {
        return Ok(names);
    }
    Err("name must be a nonempty string or an array of nonempty strings".into())
}

fn string<'a>(table: &'a Table, key: &str) -> Result<&'a str, String> {
    table
        .get(key)
        .and_then(TomlItem::as_str)
        .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
        .ok_or_else(|| format!("{key} must be a nonempty string without NUL bytes"))
}

fn array<'a>(table: &'a Table, key: &str) -> Result<&'a toml_edit::Array, String> {
    table
        .get(key)
        .and_then(TomlItem::as_array)
        .ok_or_else(|| format!("{key} must be an array"))
}

fn positive_integer(table: &Table, key: &str) -> Result<u64, String> {
    table
        .get(key)
        .and_then(TomlItem::as_integer)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("{key} must be a positive integer"))
}

fn fields<'a>(mut keys: impl Iterator<Item = &'a str>, allowed: &[&str]) -> Result<(), String> {
    if let Some(key) = keys.find(|key| !allowed.contains(key)) {
        return Err(format!("unknown field {key}"));
    }
    Ok(())
}
