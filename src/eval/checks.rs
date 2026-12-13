use super::{
    at,
    fixture::git_at,
    scenario::{Role, Scenario},
    stream::{Events, ToolName},
};
use regex_lite::Regex;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{fmt, fs};

pub(super) const UNITTEST_COMMAND: &str = "python3 -m unittest -q";

pub(super) enum Check {
    Path(PathBuf, bool),
    File(PathBuf, String, bool, bool, Option<usize>),
    UnitTests,
    Message(String, bool, bool),
    Header(Regex),
    Tool(Vec<ToolName>, Option<String>),
    ToolBefore(Vec<ToolName>, Option<String>, ToolName),
    ToolBeforeWrites(Vec<ToolName>, String, String),
    TextBeforeWrites(Option<Regex>),
    FinalContains(String, bool),
    FinalMatches(Regex),
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, argument) = match self {
            Self::Path(path, exists) => (
                if *exists {
                    "path_exists"
                } else {
                    "path_missing"
                },
                path.to_str().unwrap_or_default(),
            ),
            Self::File(path, _, contains, _, _) => (
                if *contains {
                    "file_contains"
                } else {
                    "file_lacks"
                },
                path.to_str().unwrap_or_default(),
            ),
            Self::UnitTests => ("command_succeeds", UNITTEST_COMMAND),
            Self::Message(text, contains, _) => (
                if *contains {
                    "git_head_message_contains"
                } else {
                    "git_head_message_lacks"
                },
                text.as_str(),
            ),
            Self::Header(regex) => ("git_head_header_matches", regex.as_str()),
            Self::Tool(names, _) => return write!(f, "tool_call {:?}", tool_labels(names)),
            Self::ToolBefore(names, input, before) => {
                write!(f, "tool_call_before {:?}", tool_labels(names))?;
                if let Some(input) = input {
                    write!(f, " containing {input:?}")?;
                }
                return write!(f, " before {:?}", before.label());
            }
            Self::ToolBeforeWrites(names, input, target) => {
                return write!(
                    f,
                    "tool_call_before_writes {:?} containing {input:?} before writes containing {target:?}",
                    tool_labels(names)
                );
            }
            Self::TextBeforeWrites(Some(regex)) => ("no_write_before_text", regex.as_str()),
            Self::TextBeforeWrites(None) => return f.write_str("no_write_before_text"),
            Self::FinalContains(text, _) => ("final_message_contains", text.as_str()),
            Self::FinalMatches(regex) => ("final_message_matches", regex.as_str()),
        };
        write!(f, "{kind} {argument:?}")
    }
}

fn tool_labels(names: &[ToolName]) -> String {
    names
        .iter()
        .map(ToolName::label)
        .collect::<Vec<_>>()
        .join(" or ")
}

impl Check {
    pub fn uses_events(&self) -> bool {
        matches!(
            self,
            Self::Tool(..)
                | Self::ToolBefore(..)
                | Self::ToolBeforeWrites(..)
                | Self::TextBeforeWrites(..)
                | Self::FinalContains(..)
                | Self::FinalMatches(..)
        )
    }
}

pub(super) struct Grade<'a> {
    root: &'a Path,
    events: &'a Events,
    message: Option<String>,
}

impl<'a> Grade<'a> {
    pub fn new(root: &'a Path, events: &'a Events) -> Self {
        Self {
            root,
            events,
            message: None,
        }
    }

    pub fn all(&mut self, checks: &[Check]) -> Result<bool, String> {
        let mut all = true;
        for check in checks {
            all &= self.check(check)?;
        }
        Ok(all)
    }

    fn message(&mut self) -> Result<&str, String> {
        if self.message.is_none() {
            self.message = Some(git_at(
                self.root,
                &["log", "-1", "--format=%B", "--no-show-signature"],
            )?);
        }
        Ok(self.message.as_deref().unwrap_or_default())
    }

    pub fn check(&mut self, check: &Check) -> Result<bool, String> {
        match check {
            Check::Path(path, present) => {
                let path = self.root.join(path);
                match fs::symlink_metadata(&path) {
                    Ok(_) => Ok(*present),
                    Err(error) if missing(&error) => Ok(!present),
                    Err(error) => Err(at(&path, &error)),
                }
            }
            Check::File(path, text, contains, exact, count) => {
                let path = self.root.join(path);
                // Avoid reading a symlink target outside the fixture or a special file.
                let resolved = match path.canonicalize() {
                    Ok(resolved) if resolved.starts_with(self.root) && resolved.is_file() => {
                        resolved
                    }
                    Ok(_) => return Ok(false),
                    Err(error) if missing(&error) => return Ok(false),
                    Err(error) => return Err(at(&path, &error)),
                };
                let content = fs::read(&resolved).map_err(|error| at(&path, &error))?;
                let found = if *exact {
                    content == text.as_bytes()
                } else if let Some(count) = count {
                    content
                        .windows(text.len())
                        .filter(|window| *window == text.as_bytes())
                        .count()
                        == *count
                } else {
                    text.is_empty()
                        || content
                            .windows(text.len())
                            .any(|window| window == text.as_bytes())
                };
                Ok(found == *contains)
            }
            Check::UnitTests => unit_tests(self.root),
            Check::Message(text, contains, ignore_case) => {
                let message = self.message()?;
                Ok(contains_text(message, text, *ignore_case) == *contains)
            }
            Check::Header(regex) => Ok(self
                .message()?
                .lines()
                .next()
                .is_some_and(|line| regex.is_match(line))),
            Check::Tool(names, input) => Ok(self.events.called(names, input.as_deref())),
            Check::ToolBefore(names, input, before) => {
                Ok(self.events.called_before(names, input.as_deref(), before))
            }
            Check::ToolBeforeWrites(names, input, target) => {
                Ok(self.events.called_before_writes(names, input, target))
            }
            Check::TextBeforeWrites(pattern) => {
                Ok(self.events.text_before_writes(pattern.as_ref()))
            }
            Check::FinalContains(text, ignore_case) => Ok(self
                .events
                .final_text()
                .is_some_and(|message| contains_text(message, text, *ignore_case))),
            Check::FinalMatches(regex) => Ok(self
                .events
                .final_text()
                .is_some_and(|text| regex.is_match(text))),
        }
    }
}

fn contains_text(message: &str, text: &str, ignore_case: bool) -> bool {
    if !ignore_case {
        return message.contains(text);
    }
    text.is_empty()
        || message
            .as_bytes()
            .windows(text.len())
            .any(|window| window.eq_ignore_ascii_case(text.as_bytes()))
}

fn unit_tests(root: &Path) -> Result<bool, String> {
    // Grade model-edited Python with no host home, no network, and a read-only fixture.
    let status = Command::new("timeout")
        .args([
            "--kill-after=1s",
            "60s",
            "unshare",
            "--user",
            "--map-root-user",
            "--net",
            "--",
        ])
        .args(["bwrap", "--unshare-pid", "--die-with-parent"])
        .args(["--ro-bind", "/usr", "/usr", "--ro-bind-try", "/bin", "/bin"])
        .args([
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
        ])
        .args(["--dev", "/dev", "--tmpfs", "/tmp", "--ro-bind"])
        .arg(root)
        .args(["/fixture", "--chdir", "/fixture", "--", "/bin/sh", "-c"])
        // Distinguish unittest's failure status from a namespace setup failure.
        .arg(format!(
            "{UNITTEST_COMMAND}; case $? in 0) exit 0;; 1|5) exit 10;; *) exit 11;; esac"
        ))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/tmp")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("start sandboxed unittest: {error}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(10) => Ok(false),
        Some(124 | 137) => Err("sandboxed unittest timed out".into()),
        _ => Err(format!("sandboxed unittest failed ({status})")),
    }
}

fn missing(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

pub(super) fn validate_causes(scenario: &Scenario, root: &Path) -> Result<(), String> {
    let events = Events::default();
    let mut grade = Grade::new(root, &events);
    for item in &scenario.items {
        let holds = grade
            .all(&item.cause)
            .map_err(|error| format!("item {} cause: {error}", item.id))?;
        let problem = match (item.role, holds) {
            (Role::Planted, false) => "planted cause is missing",
            (Role::Decoy, true) => "decoy cause is present",
            _ => continue,
        };
        return Err(format!("item {}: {problem}", item.id));
    }
    Ok(())
}
