use super::{Harness, config};
use crate::transcript::{self, Metadata};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) fn record(
    record: &mut Value,
    harness: Harness,
    cwd: &Path,
    input: &Value,
    transcript: Option<&Path>,
    metadata: Option<&Metadata>,
) {
    if input["source"] == "resume" {
        record["resumed"] = json!(true);
    }
    let version = input["version"]
        .as_str()
        .or_else(|| input["harness_version"].as_str())
        .map(str::to_owned)
        .or_else(|| metadata.and_then(|meta| meta.versions.last().cloned()))
        .or_else(|| transcript.and_then(|path| transcript::initial_version(path, harness)))
        .or_else(|| running_version(harness));
    record["harness_version"] = json!(version);
    if let Some(metadata) = metadata {
        record["models"] = json!(metadata.models);
        record["mixed"] = json!(metadata.versions.len() > 1 || metadata.changed_skill);
        if !metadata.loaded_skills.is_empty() {
            record["loaded_skills_hash"] = json!(config::digest(&metadata.loaded_skills));
        }
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let repo = config::git(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
            "HEAD",
        ],
    );
    let details = repo
        .as_deref()
        .and_then(|text| {
            let mut lines = text.lines();
            Some((
                Path::new(lines.next()?),
                Path::new(lines.next()?),
                lines.next()?,
            ))
        })
        .filter(|(common, root, commit)| {
            common.is_absolute()
                && root.is_absolute()
                && matches!(commit.len(), 40 | 64)
                && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
    let (root, memory_root, commit) = details.map_or_else(
        || (cwd, cwd, None),
        |(common, root, commit)| (root, common.parent().unwrap_or(root), Some(commit)),
    );
    let name = details
        .and_then(|_| memory_root.file_name()?.to_str().map(str::to_owned))
        .or_else(|| super::repo_name(cwd));
    record["repo"] = json!(name);
    record["repo_commit"] = json!(commit);
    record["repo_key"] = commit.map_or(Value::Null, |_| json!(config::digest(memory_root)));
    if let Ok(snapshot) = config::snapshot(
        harness,
        &home,
        &config::home(harness, &home),
        cwd,
        root,
        Some((memory_root, commit)),
    ) {
        record["config_hash"] = json!(snapshot.hash);
        record["context_hash"] = json!(snapshot.context);
        record["rules_hash"] = json!(snapshot.shared);
        record["rules_commit"] = json!(snapshot.rules_commit);
    }
}

// Called under the event-log lock so a resumed session cannot race the previous end.
pub(super) fn link(dir: &Path, harness: Harness, session: &str, record: &mut Value) {
    let path = dir.join(format!("stamp-{}-{session}.json", harness.name()));
    if record["signal"] == "session_start" {
        if let Ok(mut file) = super::OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .mode(0o600)
            .open(&path)
            && serde_json::to_writer(&mut file, record).is_err()
        {
            let _ = fs::remove_file(path);
        }
    } else if let Ok(bytes) = fs::read(&path) {
        if let Ok(start) = serde_json::from_slice::<Value>(&bytes) {
            record["start_timestamp"] = start["timestamp"].clone();
            record["mixed"] = json!(
                record["mixed"] == true
                    || start["config_hash"] != record["config_hash"]
                    || start["harness_version"] != record["harness_version"]
                    || start["repo_key"] != record["repo_key"]
            );
        }
        let _ = fs::remove_file(path);
    }
}

fn running_version(harness: Harness) -> Option<String> {
    let mut pid = std::process::id();
    while pid > 1 {
        let proc = PathBuf::from("/proc").join(pid.to_string());
        if let Ok(exe) = fs::read_link(proc.join("exe"))
            && let Some(name) = exe.file_name().and_then(|name| name.to_str())
        {
            if harness == Harness::Claude
                && exe
                    .parent()
                    .is_some_and(|dir| dir.ends_with("claude/versions"))
            {
                return Some(name.into());
            }
            if name == harness.name()
                || (harness == Harness::Codex
                    && name.starts_with("codex-")
                    && name.contains("linux"))
            {
                let output = Command::new(exe)
                    .arg("--version")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .ok()?;
                let version = String::from_utf8(output.stdout).ok()?;
                return output
                    .status
                    .success()
                    .then(|| {
                        version
                            .split_whitespace()
                            .find(|part| part.starts_with(|ch: char| ch.is_ascii_digit()))
                            .map(str::to_owned)
                    })
                    .flatten();
            }
        }
        let stat = fs::read_to_string(proc.join("stat")).ok()?;
        let parent = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        if parent == pid {
            break;
        }
        pid = parent;
    }
    None
}
