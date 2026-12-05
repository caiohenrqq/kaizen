use super::checks::Check;
use regex_lite::Regex;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use toml_edit::{DocumentMut, InlineTable, Item as TomlItem, Table, Value};

#[derive(Clone, Copy)]
pub(super) enum Harness {
    Claude,
    Codex,
}

impl Harness {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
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
    pub task: String,
    pub rules: Vec<String>,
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
    pub fn parse(contents: &str) -> Result<Self, String> {
        let doc = contents
            .parse::<DocumentMut>()
            .map_err(|error| format!("invalid TOML: {}", error.message()))?;
        let table = doc.as_table();
        fields(
            table.iter().map(|(key, _)| key),
            &[
                "harness",
                "task",
                "rules",
                "max_budget_usd",
                "max_tokens",
                "timeout_secs",
                "item",
            ],
        )?;
        let harness = match string(table, "harness")? {
            "claude" => Harness::Claude,
            "codex" => Harness::Codex,
            _ => return Err("harness must be claude or codex".into()),
        };
        let task = string(table, "task")?.to_owned();
        let mut seen = HashSet::new();
        let rules = array(table, "rules")?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .filter(|id| crate::check::valid_id(id) && seen.insert(*id))
                    .map(str::to_owned)
                    .ok_or("rules must contain unique rule IDs")
            })
            .collect::<Result<_, _>>()?;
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
        let mut ids = HashSet::new();
        let items = table
            .get("item")
            .and_then(TomlItem::as_array_of_tables)
            .filter(|items| !items.is_empty())
            .ok_or("expected at least one [[item]]")?
            .iter()
            .map(|table| {
                let id = string(table, "id")?;
                if !ids.insert(id) {
                    return Err(format!("duplicate item {id}"));
                }
                parse_item(table, id).map_err(|error| format!("item {id}: {error}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            harness,
            task,
            rules,
            budget,
            max_tokens: positive_integer(table, "max_tokens")?,
            timeout: Duration::from_secs(positive_integer(table, "timeout_secs")?),
            items,
        })
    }
}

fn parse_item(table: &Table, id: &str) -> Result<Item, String> {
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
    if cause.iter().any(|check| matches!(check, Check::Tool(..))) {
        return Err("cause must use fixture checks".into());
    }
    Ok(Item {
        id: id.into(),
        role,
        cause,
        pass: checks(table, "pass")?,
    })
}

fn checks(table: &Table, key: &str) -> Result<Vec<Check>, String> {
    let array = array(table, key)?;
    if array.is_empty() {
        return Err(format!("{key} must contain at least one check"));
    }
    array
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_inline_table()
                .ok_or_else(|| "expected an inline check table".to_owned())
                .and_then(parse_check)
                .map_err(|error| format!("{key}[{index}]: {error}"))
        })
        .collect()
}

fn parse_check(table: &InlineTable) -> Result<Check, String> {
    let get = |key| {
        table
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{key} must be a string"))
    };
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
    let flag = |key| {
        table.get(key).map_or(Ok(false), |value| {
            value
                .as_bool()
                .ok_or_else(|| format!("{key} must be a boolean"))
        })
    };
    let kind = get("type")?;
    let (check, keys): (Check, &[_]) = match kind {
        "path_exists" | "path_missing" => (
            Check::Path(path()?, kind == "path_exists"),
            &["type", "path"],
        ),
        "file_contains" | "file_lacks" => {
            let exact = flag("exact")?;
            (
                Check::File(path()?, get("text")?.into(), kind == "file_contains", exact),
                &["type", "path", "text", "exact"],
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
        "tool_call" => (
            Check::Tool(
                Some(get("name")?)
                    .filter(|name| !name.is_empty())
                    .ok_or("name must be a nonempty string")?
                    .into(),
                table
                    .get("input_contains")
                    .map(|_| get("input_contains").map(str::to_owned))
                    .transpose()?,
            ),
            &["type", "name", "input_contains"],
        ),
        _ => return Err(format!("unknown check type {kind}")),
    };
    fields(table.iter().map(|(key, _)| key), keys)?;
    Ok(check)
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
