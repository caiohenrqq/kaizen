use super::hook_settings::Binding;
use super::settings_file::{SettingsFile, write_new};
use crate::local::Scratch;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use toml_edit::{DocumentMut, Item, Table, TableLike, value};

pub(super) struct TrustFile {
    pub file: SettingsFile,
    pub keys: Vec<(String, usize)>,
    pub document: DocumentMut,
}

pub(super) fn trust_files(home: &Path, bindings: &[Binding]) -> Result<Vec<TrustFile>, String> {
    let shared = home.join(".codex");
    let mut targets = vec![TrustFile::read(SettingsFile::read(
        &shared.join("config.toml"),
    )?)?];
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let accounts = data.join("codex-cli-accounts");
    let mut homes = vec![shared];
    match fs::read_dir(&accounts) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| super::path_error(&accounts, &error))?;
                if !entry.file_name().as_encoded_bytes().starts_with(b".") && entry.path().is_dir()
                {
                    homes.push(entry.path());
                }
            }
            homes[1..].sort_unstable();
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(super::path_error(&accounts, &error)),
    }
    for home in homes {
        let file = SettingsFile::read(&home.join("config.toml"))?;
        let hooks = home.join("hooks.json");
        let hooks = hooks
            .to_str()
            .ok_or("The Codex hooks path must be UTF-8.")?;
        let keys: Vec<_> = bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| (format!("{hooks}{}", binding.key_suffix), index))
            .collect();
        // The launcher links missing account configs back to the shared file.
        targets[0].keys.extend(keys.iter().cloned());
        if file.path != targets[0].file.path && file.original.is_some() {
            if let Some(target) = targets
                .iter_mut()
                .skip(1)
                .find(|target| target.file.path == file.path)
            {
                target.keys.extend(keys);
            } else {
                let mut target = TrustFile::read(file)?;
                target.keys = keys;
                targets.push(target);
            }
        }
    }
    Ok(targets)
}

fn trust_table(document: &mut DocumentMut) -> Result<&mut dyn TableLike, String> {
    descend(descend(document.as_table_mut(), "hooks")?, "state")
}

fn descend<'a>(table: &'a mut dyn TableLike, key: &str) -> Result<&'a mut dyn TableLike, String> {
    if !table.contains_key(key) {
        let mut child = Table::new();
        child.set_implicit(true);
        table.insert(key, Item::Table(child));
    }
    table
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("Codex hook trust: {key} must be a TOML table."))
}

impl TrustFile {
    fn read(file: SettingsFile) -> Result<Self, String> {
        let mut document = file
            .original
            .as_deref()
            .unwrap_or("")
            .parse::<DocumentMut>()
            .map_err(|error| {
                format!(
                    "{}: invalid TOML ({})",
                    file.path.display(),
                    error.message()
                )
            })?;
        trust_table(&mut document)?;
        Ok(Self {
            file,
            keys: Vec::new(),
            document,
        })
    }

    pub fn changes_needed(&mut self) -> Result<bool, String> {
        let table = trust_table(&mut self.document)?;
        Ok(self.keys.iter().any(|(key, _)| {
            table
                .get(key)
                .and_then(Item::as_table_like)
                .and_then(|entry| entry.get("trusted_hash"))
                .and_then(Item::as_str)
                .is_none()
        }))
    }

    pub fn update(&mut self, hashes: &[String]) -> Result<(), String> {
        let table = trust_table(&mut self.document)?;
        for (key, index) in &self.keys {
            let entry = descend(table, key)?;
            if entry.get("trusted_hash").and_then(Item::as_str) != Some(&hashes[*index]) {
                entry.insert("trusted_hash", value(&hashes[*index]));
            }
        }
        Ok(())
    }
}

pub(super) fn probe(contents: &str, bindings: &[Binding]) -> Result<Option<Vec<String>>, String> {
    // Codex computes the normalized hash. Ask its inventory in an isolated home
    // before publishing settings, without starting a thread or running any hooks.
    let temp = env::temp_dir();
    let scratch = Scratch::new(&temp).map_err(|error| super::path_error(&temp, &error))?;
    let hooks_path = scratch.0.join("hooks.json");
    write_new(&hooks_path, contents)?;
    write_new(
        &scratch.0.join("config.toml"),
        "[features]\nhooks = true\nplugins = false\n",
    )?;
    let mut child = match Command::new("codex")
        .arg("app-server")
        .current_dir(&scratch.0)
        .env("CODEX_HOME", &scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot start Codex to inspect hook trust: {error}")),
    };

    let result = (|| {
        let mut input = child
            .stdin
            .take()
            .ok_or("Codex app-server stdin is unavailable.")?;
        let output = child
            .stdout
            .take()
            .ok_or("Codex app-server stdout is unavailable.")?;
        let requests = [
            json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"clientInfo":{"name":"kaizen", "version":env!("CARGO_PKG_VERSION")}}}),
            json!({"jsonrpc":"2.0", "method":"initialized"}),
            json!({"jsonrpc":"2.0", "id":2, "method":"hooks/list", "params":{"cwds":[scratch.0]}}),
        ];
        for request in requests {
            writeln!(input, "{request}")
                .map_err(|error| format!("Cannot request Codex hook trust: {error}"))?;
        }
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let response = BufReader::new(output)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
                .find(|message| message["id"] == 2);
            let _ = send.send(response);
        });
        let response = receive
            .recv_timeout(Duration::from_secs(10))
            .map_err(|error| format!("Codex hook trust probe failed: {error}"))?
            .ok_or("Codex closed the hook trust probe without a response.")?;
        // Keep stdin open until the reply, as app-server shuts down on EOF.
        drop(input);
        trusted_hashes(&response, &hooks_path, bindings)
    })();
    let _ = child.kill();
    child
        .wait()
        .map_err(|error| format!("Cannot reap the Codex hook trust probe: {error}"))?;
    result.map(Some)
}

fn trusted_hashes(
    response: &Value,
    hooks: &Path,
    bindings: &[Binding],
) -> Result<Vec<String>, String> {
    let inventory = response["result"]["data"][0]["hooks"]
        .as_array()
        .ok_or("Codex did not return a hooks/list inventory.")?;
    let source = hooks
        .to_str()
        .ok_or("The temporary Codex hooks path must be UTF-8.")?;
    let by_key: BTreeMap<_, _> = inventory
        .iter()
        .filter_map(|hook| {
            let key = hook["key"].as_str()?;
            (hook["sourcePath"] == source && hook["handlerType"] == "command")
                .then_some((key, hook))
        })
        .collect();
    bindings
        .iter()
        .map(|binding| {
            let key = format!("{source}{}", binding.key_suffix);
            let hash = by_key
                .get(key.as_str())
                .filter(|hook| hook["command"] == binding.command)
                .and_then(|hook| hook["currentHash"].as_str())
                .and_then(|hash| {
                    let hex = hash.strip_prefix("sha256:")?;
                    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        .then_some(hash)
                })
                .ok_or_else(|| {
                    format!(
                        "Codex did not report a hash for the kaizen hook at {}.",
                        binding.key_suffix
                    )
                })?;
            Ok(hash.to_owned())
        })
        .collect()
}
