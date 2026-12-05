use super::{
    at,
    fixture::git_at,
    scenario::{Role, Scenario},
    stream::Events,
};
use regex_lite::Regex;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{fmt, fs};

pub(super) enum Check {
    Path(PathBuf, bool),
    File(PathBuf, String, bool, bool),
    Message(String, bool, bool),
    Header(Regex),
    Tool(String, Option<String>),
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
            Self::File(path, _, contains, _) => (
                if *contains {
                    "file_contains"
                } else {
                    "file_lacks"
                },
                path.to_str().unwrap_or_default(),
            ),
            Self::Message(text, contains, _) => (
                if *contains {
                    "git_head_message_contains"
                } else {
                    "git_head_message_lacks"
                },
                text.as_str(),
            ),
            Self::Header(regex) => ("git_head_header_matches", regex.as_str()),
            Self::Tool(name, _) => ("tool_call", name.as_str()),
        };
        write!(f, "{kind} {argument:?}")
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
            Check::File(path, text, contains, exact) => {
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
                } else {
                    text.is_empty()
                        || content
                            .windows(text.len())
                            .any(|window| window == text.as_bytes())
                };
                Ok(found == *contains)
            }
            Check::Message(text, contains, ignore_case) => {
                let message = self.message()?;
                let found = if *ignore_case {
                    text.is_empty()
                        || message
                            .as_bytes()
                            .windows(text.len())
                            .any(|window| window.eq_ignore_ascii_case(text.as_bytes()))
                } else {
                    message.contains(text)
                };
                Ok(found == *contains)
            }
            Check::Header(regex) => Ok(self
                .message()?
                .lines()
                .next()
                .is_some_and(|line| regex.is_match(line))),
            Check::Tool(name, input) => Ok(self.events.called(name, input.as_deref())),
        }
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
