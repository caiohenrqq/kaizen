use super::{check_parent, conflict, create_parent, path_error};
use crate::git;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const TIMER: &str = "kaizen-retro.timer";
const CALENDAR: &str = "Fri *-*-* 17:00:00";

pub(super) struct Timer {
    units: [(PathBuf, String); 2],
}

impl Timer {
    pub(super) fn prepare(checkout: &Path) -> Result<Self, String> {
        let dir = crate::local::config_home()
            .ok_or("cannot locate the systemd user configuration")?
            .join("systemd/user");
        let checkout = checkout
            .to_str()
            .filter(|path| !path.chars().any(char::is_control) && path.trim_end() == *path)
            .ok_or("checkout path cannot be represented in a systemd unit")?
            .replace('%', "%%");
        let service = format!(
            "[Unit]\nDescription=Kaizen Friday retro\n\n[Service]\nType=oneshot\nWorkingDirectory={checkout}\nExecStart=%h/.local/bin/kaizen retro\n"
        );
        let timer = format!(
            "[Unit]\nDescription=Run the Kaizen Friday retro\n\n[Timer]\nOnCalendar={CALENDAR}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
        );
        let units = [
            (dir.join("kaizen-retro.service"), service),
            (dir.join(TIMER), timer),
        ];
        for (path, contents) in &units {
            missing(path, contents)?;
        }
        Ok(Self { units })
    }

    pub(super) fn run(&self, plan: bool) -> Result<bool, String> {
        let mut changed = false;
        for (path, contents) in &self.units {
            if missing(path, contents)? {
                changed = true;
                println!("Install {}", path.display());
                if !plan {
                    create_parent(path)?;
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .and_then(|mut file| file.write_all(contents.as_bytes()))
                        .map_err(|error| path_error(path, &error))?;
                }
            }
        }
        // A plan can run without a user bus. A real install also repairs an interrupted enable.
        if changed || (!plan && (!systemctl_state("is-enabled")? || !systemctl_state("is-active")?))
        {
            println!("Enable {TIMER} ({CALENDAR}, persistent)");
            if !plan {
                for args in [&["daemon-reload"][..], &["enable", "--now", TIMER]] {
                    git::output(
                        Command::new("systemctl").arg("--user").args(args),
                        &format!("systemctl --user {}", args[0]),
                    )?;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn missing(path: &Path, contents: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            let current = fs::read(path).map_err(|error| path_error(path, &error))?;
            if current == contents.as_bytes() {
                Ok(false)
            } else {
                Err(conflict(path))
            }
        }
        Ok(_) => Err(conflict(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            check_parent(path)?;
            Ok(true)
        }
        Err(error) => Err(path_error(path, &error)),
    }
}

fn systemctl_state(action: &str) -> Result<bool, String> {
    let result = Command::new("systemctl")
        .args(["--user", action, "--quiet", TIMER])
        .output()
        .map_err(|error| format!("systemctl --user {action}: {error}"))?;
    Ok(result.status.success())
}
