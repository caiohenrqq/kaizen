use std::env;
use std::path::PathBuf;

pub(crate) const EVENT_LOG: &str = "events.jsonl";

pub(crate) fn state_dir() -> Option<PathBuf> {
    local_dir("XDG_STATE_HOME", ".local/state").map(|path| path.join("kaizen"))
}

pub(crate) fn config_dir() -> Option<PathBuf> {
    config_home().map(|path| path.join("kaizen"))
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
