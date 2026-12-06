use super::codex_trust::{self, TrustFile};
use super::hook_settings::{self, Binding};
use super::settings_file::SettingsFile;
use super::{Link, refers_to};
use crate::hook::{
    Harness,
    advisory::{self, Advisory},
};
use std::env;
use std::path::Path;

pub(super) struct Hooks {
    links: Vec<Link>,
    json_files: Vec<(SettingsFile, String)>,
    codex_json: String,
    codex_bindings: Vec<Binding>,
    trust: Vec<TrustFile>,
}

impl Hooks {
    pub fn prepare(home: &Path) -> Result<Self, String> {
        let source =
            env::current_exe().map_err(|error| format!("Cannot find kaizen binary: {error}"))?;
        let binary = home.join(".local/bin/kaizen");
        let mut links = Vec::new();
        if !refers_to(&binary, &source) {
            let link = Link::new(&source, binary.clone());
            if link.is_missing()? {
                links.push(link);
            }
        }
        let claude = merge(
            &home.join(".claude/settings.json"),
            Harness::Claude,
            &binary,
            &advisory::installed()?,
        )?;
        let (codex_file, codex_json, codex_bindings) = merge(
            &home.join(".codex/hooks.json"),
            Harness::Codex,
            &binary,
            &[],
        )?;
        let trust = codex_trust::trust_files(home, &codex_bindings)?;
        let json_files = [(claude.0, claude.1), (codex_file, codex_json.clone())]
            .into_iter()
            .filter(|(file, contents)| file.original.as_deref() != Some(contents))
            .collect();
        Ok(Self {
            links,
            json_files,
            codex_json,
            codex_bindings,
            trust,
        })
    }

    pub fn run(self, plan: bool) -> Result<bool, String> {
        let Self {
            links,
            json_files,
            codex_json,
            codex_bindings,
            mut trust,
        } = self;
        let mut changes = !links.is_empty() || !json_files.is_empty();
        let mut trust_pending = false;
        for target in &mut trust {
            trust_pending |= target.changes_needed()?;
        }
        let hashes = if plan {
            None
        } else {
            codex_trust::probe(&codex_json, &codex_bindings)?
        };
        let mut trust_changes = Vec::new();
        for mut target in trust {
            if let Some(hashes) = &hashes {
                target.update(hashes)?;
            }
            let updated = target.document.to_string();
            if hashes.is_some() && target.file.original.as_deref() != Some(&updated) {
                trust_changes.push((target.file, updated));
            } else if plan && target.changes_needed()? {
                changes = true;
                println!("Record Codex hook trust in {}", target.file.path.display());
            }
        }

        for link in links {
            println!(
                "Link {} -> {}",
                link.target.display(),
                link.source.display()
            );
            if !plan {
                link.create()?;
            }
        }
        for (file, contents) in json_files {
            println!("Merge hooks into {}", file.path.display());
            if !plan {
                file.apply(&contents)?;
            }
        }
        for (file, contents) in trust_changes {
            changes = true;
            println!("Record Codex hook trust in {}", file.path.display());
            file.apply(&contents)?;
        }
        if !plan && trust_pending && hashes.is_none() {
            println!(
                "Codex was unavailable. Run kaizen install again with Codex on PATH to record hook trust."
            );
        }
        Ok(changes)
    }
}

fn merge(
    path: &Path,
    harness: Harness,
    binary: &Path,
    advisories: &[Advisory],
) -> Result<(SettingsFile, String, Vec<Binding>), String> {
    let file = SettingsFile::read(path)?;
    let (contents, bindings) =
        hook_settings::merge(file.original.as_deref(), harness, binary, advisories)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok((file, contents, bindings))
}
