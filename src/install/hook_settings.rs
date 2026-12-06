use crate::hook::{Harness, advisory::Advisory, quote_binary};
use serde::Serialize as _;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

pub(super) struct Binding {
    pub key_suffix: String,
    pub command: String,
}

pub(super) fn merge(
    original: Option<&str>,
    harness: Harness,
    binary: &Path,
    advisories: &[Advisory],
) -> Result<(String, Vec<Binding>), String> {
    let quoted = quote_binary(binary)?;
    let mut contents = original.unwrap_or("{\n}\n").to_owned();
    let mut bindings = Vec::new();
    let capture = harness.bindings().map(|(event, matcher)| {
        (
            event,
            matcher,
            format!("{quoted} hook {}:{event}", harness.name()),
        )
    });
    let advisory = advisories
        .iter()
        .map(|advisory| (advisory.event(), None, advisory.command(&quoted, false)));
    for (event, matcher, command) in capture.chain(advisory) {
        let handler = json!({"type": "command", "command": command});
        let mut group = json!({"hooks": [handler]});
        if let Some(matcher) = matcher {
            group["matcher"] = json!(matcher);
        }

        let root: &RawValue = serde_json::from_str(&contents).map_err(|error| error.to_string())?;
        let top = object(root)?;
        let (at, nonempty, key, addition, index) = if let Some(hooks_node) = top.get("hooks") {
            let hooks = object(hooks_node)?;
            if let Some(groups_node) = hooks.get(event) {
                let groups: Vec<&RawValue> =
                    serde_json::from_str(groups_node.get()).map_err(|error| {
                        format!("{event} must be an array of hook groups ({error})")
                    })?;
                if let Some((group_index, handler_index)) =
                    find_binding(&groups, matcher, &handler)?
                {
                    bindings.push(binding(event, group_index, handler_index, command));
                    continue;
                }
                (
                    span(&contents, groups_node),
                    !groups.is_empty(),
                    None,
                    group,
                    groups.len(),
                )
            } else {
                (
                    span(&contents, hooks_node),
                    !hooks.is_empty(),
                    Some(event),
                    json!([group]),
                    0,
                )
            }
        } else {
            (
                span(&contents, root),
                !top.is_empty(),
                Some("hooks"),
                json!({event: [group]}),
                0,
            )
        };
        insert(&mut contents, at, nonempty, key, &addition)?;
        bindings.push(binding(event, index, 0, command));
    }
    Ok((contents, bindings))
}

fn binding(event: &str, group: usize, handler: usize, command: String) -> Binding {
    let mut label = String::new();
    for (index, ch) in event.chars().enumerate() {
        if index > 0 && ch.is_ascii_uppercase() {
            label.push('_');
        }
        label.push(ch.to_ascii_lowercase());
    }
    Binding {
        key_suffix: format!(":{label}:{group}:{handler}"),
        command,
    }
}

fn object(raw: &RawValue) -> Result<HashMap<String, &RawValue>, String> {
    serde_json::from_str(raw.get()).map_err(|error| format!("expected a JSON object ({error})"))
}

fn find_binding(
    groups: &[&RawValue],
    matcher: Option<&str>,
    handler: &Value,
) -> Result<Option<(usize, usize)>, String> {
    for (index, raw) in groups.iter().enumerate() {
        let group: Value = serde_json::from_str(raw.get()).map_err(|error| error.to_string())?;
        if group["matcher"].as_str() == matcher
            && let Some(items) = group["hooks"].as_array()
            && let Some(handler_index) = items.iter().position(|item| item == handler)
        {
            return Ok(Some((index, handler_index)));
        }
    }
    Ok(None)
}

fn span(document: &str, raw: &RawValue) -> (usize, usize) {
    // RawValue borrows the complete value from this document, including its delimiters.
    (
        raw.get().as_ptr().addr() - document.as_ptr().addr(),
        raw.get().len(),
    )
}

fn insert(
    document: &mut String,
    (start, length): (usize, usize),
    nonempty: bool,
    key: Option<&str>,
    value: &Value,
) -> Result<(), String> {
    let close = start + length - 1;
    let offset = document[..close].trim_end().len();
    let raw = &document[start..close];
    let multiline = raw.contains('\n');
    let newline = if document.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let spaced = multiline || raw.contains(": ") || raw.contains(", ");
    let comma = if nonempty { "," } else { "" };

    let mut addition = String::from(comma);
    let mut indentation = String::new();
    let indent = document
        .lines()
        .filter_map(|line| {
            let stripped = line.trim_start_matches([' ', '\t']);
            (!stripped.is_empty() && stripped.len() < line.len())
                .then_some(&line[..line.len() - stripped.len()])
        })
        .min_by_key(|prefix| prefix.len())
        .unwrap_or("  ");
    if multiline {
        let closing_line = raw.rsplit_once('\n').map_or("", |(_, line)| line);
        indentation.push_str(
            &closing_line
                [..closing_line.len() - closing_line.trim_start_matches([' ', '\t']).len()],
        );
        indentation.push_str(indent);
        addition.push_str(newline);
        addition.push_str(&indentation);
    } else if nonempty && spaced {
        addition.push(' ');
    }

    if let Some(key) = key {
        addition.push_str(&json!(key).to_string());
        addition.push(':');
        if spaced {
            addition.push(' ');
        }
    }
    if multiline {
        let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
        let mut bytes = Vec::new();
        let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
        value
            .serialize(&mut serializer)
            .map_err(|error| error.to_string())?;
        let rendered = String::from_utf8(bytes).map_err(|error| error.to_string())?;
        for (index, line) in rendered.split('\n').enumerate() {
            if index > 0 {
                addition.push_str(newline);
                addition.push_str(&indentation);
            }
            addition.push_str(line);
        }
    } else {
        addition.push_str(&value.to_string());
    }
    document.insert_str(offset, &addition);
    Ok(())
}
