use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use toml_edit::DocumentMut;

pub(crate) const EVENT_LOG: &str = "events.jsonl";

pub(crate) fn state_dir() -> Option<PathBuf> {
    local_dir("XDG_STATE_HOME", ".local/state").map(|path| path.join("kaizen"))
}

pub(crate) fn create_state(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

pub(crate) fn lock_event_log(dir: &Path) -> io::Result<File> {
    lock_log(&dir.join(EVENT_LOG))
}

pub(crate) fn lock_log(path: &Path) -> io::Result<File> {
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    // Serialize writes including a possible short write on the append descriptor.
    log.lock()?;
    Ok(log)
}

pub(crate) fn read_lines(
    path: &Path,
    append_only: bool,
    mut read: impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let input = match File::open(path) {
        Ok(input) => input,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let context = |error| format!("{}: {error}", path.display());
    if append_only {
        // Take a snapshot boundary under the writer's lock and release it before parsing.
        input.lock_shared().map_err(context)?;
    }
    let length = input.metadata().map_err(context)?.len();
    if append_only {
        input.unlock().map_err(context)?;
    }
    for (index, line) in BufReader::new(input.take(length)).lines().enumerate() {
        let result = line
            .map_err(|error| error.to_string())
            .and_then(|line| read(&line));
        result.map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
    }
    Ok(true)
}

pub(crate) fn append_event(mut log: &File, record: &Value, line: &mut Vec<u8>) -> io::Result<()> {
    line.clear();
    serde_json::to_writer(&mut *line, record)?;
    line.push(b'\n');
    log.write_all(line)
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    config_home().map(|path| path.join("kaizen"))
}

pub(crate) fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.toml"))
}

pub(crate) fn read_config(path: &Path) -> Result<Option<DocumentMut>, String> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    contents
        .parse()
        .map(Some)
        .map_err(|_| format!("{}: invalid TOML", path.display()))
}

pub(crate) fn codex_home() -> Option<PathBuf> {
    local_dir("CODEX_HOME", ".codex")
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(crate) struct Tokens {
    pub input: u64,
    pub cached_input: u64,
    pub cache_creation_input: u64,
    pub output: u64,
    pub reasoning_output: u64,
}

impl Tokens {
    pub(crate) fn advance(&mut self, current: Self) -> Self {
        fn increase(previous: &mut u64, current: u64) -> u64 {
            let delta = current.saturating_sub(*previous);
            *previous = (*previous).max(current);
            delta
        }
        Self {
            input: increase(&mut self.input, current.input),
            cached_input: increase(&mut self.cached_input, current.cached_input),
            cache_creation_input: increase(
                &mut self.cache_creation_input,
                current.cache_creation_input,
            ),
            output: increase(&mut self.output, current.output),
            reasoning_output: increase(&mut self.reasoning_output, current.reasoning_output),
        }
    }

    pub(crate) fn from_claude(usage: &Value) -> Option<Self> {
        let optional_count = |field| match usage.get(field) {
            None | Some(Value::Null) => Some(0),
            Some(value) => value.as_u64(),
        };
        let cached_input = optional_count("cache_read_input_tokens")?;
        let cache_creation_input = optional_count("cache_creation_input_tokens")?;
        Some(Self {
            input: usage["input_tokens"]
                .as_u64()?
                .checked_add(cached_input)?
                .checked_add(cache_creation_input)?,
            cached_input,
            cache_creation_input,
            output: usage["output_tokens"].as_u64()?,
            reasoning_output: 0,
        })
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.cached_input = self.cached_input.saturating_add(other.cached_input);
        self.cache_creation_input = self
            .cache_creation_input
            .saturating_add(other.cache_creation_input);
        self.output = self.output.saturating_add(other.output);
        self.reasoning_output = self.reasoning_output.saturating_add(other.reasoning_output);
    }
}

pub(crate) fn config_home() -> Option<PathBuf> {
    local_dir("XDG_CONFIG_HOME", ".config")
}

fn local_dir(variable: &str, fallback: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            let home = PathBuf::from(env::var_os("HOME")?);
            home.is_absolute().then(|| home.join(fallback))
        })
}

pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = parent.canonicalize()?;
        loop {
            let path = parent.join(format!(
                ".kaizen-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
