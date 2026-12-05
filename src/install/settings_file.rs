use super::{check_parent, conflict, create_parent, missing_component, path_error};
use crate::local::Scratch;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(super) struct SettingsFile {
    pub path: PathBuf,
    pub original: Option<String>,
}

impl SettingsFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                // Replace the referent so account links continue to share a single config.
                let resolved = path
                    .canonicalize()
                    .map_err(|error| path_error(path, &error))?;
                if !resolved.is_file() {
                    return Err(conflict(path));
                }
                let original =
                    fs::read_to_string(&resolved).map_err(|error| path_error(path, &error))?;
                Ok(Self {
                    path: resolved,
                    original: Some(original),
                })
            }
            Err(error) if missing_component(&error) => {
                check_parent(path)?;
                Ok(Self {
                    path: path.to_owned(),
                    original: None,
                })
            }
            Err(error) => Err(path_error(path, &error)),
        }
    }

    pub fn apply(&self, contents: &str) -> Result<(), String> {
        create_parent(&self.path)?;
        let parent = self
            .path
            .parent()
            .ok_or("Settings file must have a parent directory.")?;
        let scratch = Scratch::new(parent).map_err(|error| path_error(parent, &error))?;
        let temporary = scratch.0.join("replacement");
        let metadata = fs::metadata(&self.path);
        write_new(&temporary, contents)?;
        if let Ok(metadata) = metadata {
            fs::set_permissions(&temporary, metadata.permissions())
                .map_err(|error| path_error(&temporary, &error))?;
        }

        let current = Self::read(&self.path)?;
        if current.original.as_deref() == Some(contents) {
            return Ok(());
        }
        if current.path != self.path || current.original != self.original {
            return Err(format!(
                "{} changed while installing. Retry the install.",
                self.path.display()
            ));
        }
        if let Some(original) = &self.original {
            let staged_backup = scratch.0.join("backup");
            write_new(&staged_backup, original)?;
            let backup = self.path.with_added_extension("kaizen.bak");
            match fs::hard_link(&staged_backup, &backup) {
                Ok(()) => (),
                Err(error)
                    if error.kind() == ErrorKind::AlreadyExists
                        && fs::symlink_metadata(&backup)
                            .is_ok_and(|metadata| metadata.is_file()) => {}
                Err(error) => return Err(path_error(&backup, &error)),
            }
            fs::rename(&temporary, &self.path).map_err(|error| path_error(&self.path, &error))
        } else {
            fs::hard_link(&temporary, &self.path).map_err(|error| path_error(&self.path, &error))
        }
    }
}

pub(super) fn write_new(path: &Path, contents: &str) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(contents.as_bytes()))
        .map_err(|error| path_error(path, &error))
}
