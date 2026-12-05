use super::{command, evidence::Evidence};
use crate::{git, hook, scrub};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Noise,
    Covered,
    ModelHandles,
    ProjectSpecific,
    NewLesson,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Noise => "noise",
            Self::Covered => "covered",
            Self::ModelHandles => "model_handles",
            Self::ProjectSpecific => "project_specific",
            Self::NewLesson => "new_lesson",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Classification {
    pub hash: String,
    pub verdict: Verdict,
    pub rule_id: Option<String>,
    pub project: Option<String>,
    pub summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Classifications {
    events: Vec<Classification>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Add,
    Reword,
    ToProbation,
    DeleteFromProbation,
    Renew,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Reword => "reword",
            Self::ToProbation => "to_probation",
            Self::DeleteFromProbation => "delete_from_probation",
            Self::Renew => "renew",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    pub op: Kind,
    pub id: String,
    pub text: Option<String>,
    pub review_by: Option<String>,
    pub evidence: Vec<String>,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposals {
    operations: Vec<Proposal>,
}

fn list_schema(key: &str, required: &[&str], properties: &Value) -> Value {
    json!({
        "type": "object", "additionalProperties": false, "required": [key],
        "properties": {(key): {
            "type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": required, "properties": properties
            }
        }}
    })
}

pub(super) fn librarian(
    cwd: &Path,
    program: &str,
    rules: &str,
    evidence: &Evidence,
) -> Result<Vec<Classification>, String> {
    let events: Vec<_> = evidence.events.iter().map(|(hash, event)| json!({
        "hash": hash, "signal": event.signal, "project": event.project, "snippet": event.snippet,
    })).collect();
    let schema = list_schema(
        "events",
        &["hash", "verdict", "summary"],
        &json!({
            "hash": {"type": "string"},
            "verdict": {"enum": ["noise", "covered", "model_handles", "project_specific", "new_lesson"]},
            "rule_id": {"type": ["string", "null"]},
            "project": {"type": ["string", "null"]},
            "summary": {"type": "string", "maxLength": 120}
        }),
    );
    let prompt = format!(
        "{program}\n<rules-data>\n{rules}\n</rules-data>\n<event-data>\n{}\n</event-data>\n",
        enclosed_json(&json!(events))
    );
    claude::<Classifications>(cwd, "sonnet", &schema, &prompt).map(|response| response.events)
}

pub(super) fn editor(
    cwd: &Path,
    program: &str,
    rules: &str,
    input: &Value,
) -> Result<Vec<Proposal>, String> {
    let schema = list_schema(
        "operations",
        &["op", "id", "evidence", "reason"],
        &json!({
            "op": {"enum": ["add", "reword", "to_probation", "delete_from_probation", "renew"]},
            "id": {"type": "string"},
            "text": {"type": ["string", "null"]},
            "review_by": {"type": ["string", "null"]},
            "evidence": {"type": "array", "minItems": 2, "items": {"type": "string"}},
            "reason": {"type": "string"}
        }),
    );
    let prompt = format!(
        "{program}\n<rules-data>\n{rules}\n</rules-data>\n<editor-data>\n{}\n</editor-data>\n",
        enclosed_json(input)
    );
    claude::<Proposals>(cwd, "opus", &schema, &prompt).map(|response| response.operations)
}

fn enclosed_json(value: &Value) -> String {
    // Escaping angle brackets prevents evidence from closing the surrounding delimiter.
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

fn claude<T: DeserializeOwned>(
    cwd: &Path,
    model: &str,
    schema: &Value,
    prompt: &str,
) -> Result<T, String> {
    let label = format!("Claude {model}");
    let output = git::input(
        command("claude", cwd).args([
            "-p",
            "--safe-mode",
            "--tools",
            "",
            "--no-session-persistence",
            "--model",
            model,
            "--output-format",
            "json",
            "--json-schema",
            &schema.to_string(),
        ]),
        &label,
        prompt.as_bytes(),
    )?;
    let envelope = serde_json::from_slice(&output.stdout);
    // Retro disables its hooks and Claude's transcript persistence.
    if let Ok(envelope) = &envelope {
        let _ = hook::record_retro_usage(cwd, envelope);
    }
    if !output.status.success() {
        // The error stays local, but scrub it and keep one short line in case it echoes the prompt.
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .and_then(scrub::scrub)
            .map_or_default(|line| format!(": {}", line.chars().take(200).collect::<String>()));
        return Err(format!("{label} failed ({}){detail}", output.status));
    }
    // Claude's error and result strings may include prompt excerpts.
    let mut envelope = envelope.map_err(|_| format!("{label} returned invalid JSON"))?;
    if envelope["is_error"] != false || envelope["subtype"] != "success" {
        return Err(format!("{label} did not complete successfully"));
    }
    serde_json::from_value(envelope["structured_output"].take())
        .map_err(|_| format!("{label} returned invalid structured JSON"))
}

pub(super) fn one_line(text: &str, limit: usize) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.chars().count() <= limit
        && !text
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        && scrub::scrub(text).as_deref() == Some(text)
}
