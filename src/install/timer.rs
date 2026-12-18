use super::{check_parent, conflict, create_parent, path_error};
use crate::git;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Schedule {
    name: &'static str,
    description: &'static str,
    calendar: &'static str,
    command: &'static str,
}

const FRIDAY: Schedule = Schedule {
    name: "kaizen-retro.timer",
    description: "Kaizen Friday retro",
    calendar: "Fri *-*-* 17:00:00",
    command: "retro",
};

const DAILY: Schedule = Schedule {
    name: "kaizen-retro-daily.timer",
    description: "Kaizen daily retro",
    calendar: "*-*-* 18:00:00",
    command: "retro --daily",
};

const BASELINE: Schedule = Schedule {
    name: "kaizen-baseline.timer",
    description: "Kaizen weekly baseline",
    calendar: "Sat *-*-* 17:00:00 UTC",
    command: "eval --baseline --scheduled",
};

pub(super) struct Timers([Timer; 3]);

impl Timers {
    pub(super) fn prepare(checkout: &Path) -> Result<Self, String> {
        let dir = crate::local::config_home()
            .ok_or("cannot locate the systemd user configuration")?
            .join("systemd/user");
        let checkout = checkout
            .to_str()
            .filter(|path| !path.chars().any(char::is_control) && path.trim_end() == *path)
            .ok_or("checkout path cannot be represented in a systemd unit")?
            .replace('%', "%%");
        Ok(Self([
            Timer::prepare(&dir, &checkout, &FRIDAY)?,
            Timer::prepare(&dir, &checkout, &DAILY)?,
            Timer::prepare(&dir, &checkout, &BASELINE)?,
        ]))
    }

    pub(super) fn install(&self, plan: bool) -> Result<bool, String> {
        let mut enable = vec!["--now"];
        for timer in &self.0 {
            let changed = timer.write_units(plan)?;
            let Schedule { name, calendar, .. } = *timer.schedule;
            // A plan needs no user bus. A real install also repairs an interrupted enable.
            if changed
                || (!plan
                    && (!systemctl_state("is-enabled", name)?
                        || !systemctl_state("is-active", name)?))
            {
                println!("Enable {name} ({calendar}, persistent)");
                enable.push(name);
            }
        }
        let changed = enable.len() > 1;
        if !plan && changed {
            systemctl("daemon-reload", &[])?;
            systemctl("enable", &enable)?;
        }
        Ok(changed)
    }
}

struct Timer {
    schedule: &'static Schedule,
    units: [(PathBuf, String); 2],
}

impl Timer {
    fn prepare(dir: &Path, checkout: &str, schedule: &'static Schedule) -> Result<Self, String> {
        let Schedule {
            name,
            description,
            calendar,
            command,
        } = *schedule;
        let service = format!(
            "[Unit]\nDescription={description}\n\n[Service]\nType=oneshot\nWorkingDirectory={checkout}\nExecStart=%h/{} {command}\n",
            crate::release_binary::BINARY
        );
        let timer = format!(
            "[Unit]\nDescription=Run the {description}\n\n[Timer]\nOnCalendar={calendar}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
        );
        let units = [
            (dir.join(name).with_extension("service"), service),
            (dir.join(name), timer),
        ];
        for (path, contents) in &units {
            missing(path, contents)?;
        }
        Ok(Self { schedule, units })
    }

    fn write_units(&self, plan: bool) -> Result<bool, String> {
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
        Ok(changed)
    }
}

fn systemctl(action: &str, args: &[&str]) -> Result<(), String> {
    git::output(
        Command::new("systemctl")
            .args(["--user", action])
            .args(args),
        &format!("systemctl --user {action}"),
    )?;
    Ok(())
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

fn systemctl_state(action: &str, timer: &str) -> Result<bool, String> {
    let result = Command::new("systemctl")
        .args(["--user", action, "--quiet", timer])
        .output()
        .map_err(|error| format!("systemctl --user {action}: {error}"))?;
    Ok(result.status.success())
}
