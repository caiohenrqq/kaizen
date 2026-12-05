use super::Harness;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use toml_edit::DocumentMut;

struct Fingerprint(u64);

impl Hasher for Fingerprint {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
}

pub(crate) fn digest(value: impl Hash) -> String {
    let mut hash = Fingerprint(0xcbf2_9ce4_8422_2325);
    value.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Config {
    pub hash: String,
    pub shared: String,
    pub context: String,
    pub rules_commit: Option<String>,
}

pub(super) fn home(harness: Harness, home: &Path) -> PathBuf {
    let (key, fallback) = match harness {
        Harness::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        Harness::Codex => ("CODEX_HOME", ".codex"),
    };
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map_or_else(|| home.join(fallback), PathBuf::from)
}

pub(super) fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim_end().into())
}

fn loose_head(cwd: &Path) -> Option<String> {
    let git = cwd
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|path| path.exists())?;
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let value = if let Some(reference) = head.trim().strip_prefix("ref: refs/") {
        let reference = Path::new(reference);
        if !reference
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return None;
        }
        fs::read_to_string(git.join("refs").join(reference)).ok()?
    } else {
        head
    };
    let head = value.trim();
    (matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| head.to_owned())
}

fn read(path: &Path) -> io::Result<Option<String>> {
    let metadata = match path.metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > super::MAX_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a bounded instruction file",
        ));
    }
    let mut text = String::new();
    fs::File::open(path)?
        .take(super::MAX_INPUT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > super::MAX_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "instruction file grew during read",
        ));
    }
    Ok(Some(text))
}

fn add(files: &mut BTreeMap<PathBuf, String>, base: &Path, path: &Path) -> io::Result<()> {
    if let Some(text) = read(path)? {
        files.insert(path.strip_prefix(base).unwrap_or(path).into(), digest(text));
    }
    Ok(())
}

fn markdown(
    files: &mut BTreeMap<PathBuf, String>,
    base: &Path,
    root: &Path,
    depth: u8,
) -> io::Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() && depth > 0 {
            markdown(files, base, &path, depth - 1)?;
        } else if path.extension().is_some_and(|ext| ext == "md") {
            add(files, base, &path)?;
        }
    }
    Ok(())
}

fn skills(files: &mut BTreeMap<PathBuf, String>, base: &Path, root: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            add(files, base, &path.join("SKILL.md"))?;
        }
    }
    Ok(())
}

fn codex_doc(dir: &Path, fallback: &[&str]) -> io::Result<Option<PathBuf>> {
    for name in ["AGENTS.override.md", "AGENTS.md"]
        .into_iter()
        .chain(fallback.iter().copied())
    {
        let path = dir.join(name);
        if read(&path)?.is_some_and(|text| !text.trim().is_empty()) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn claude_doc(
    files: &mut BTreeMap<PathBuf, String>,
    base: &Path,
    path: &Path,
    home: &Path,
    shared: Option<&Path>,
) -> io::Result<bool> {
    let mut found = false;
    let mut pending = vec![(path.to_owned(), 0)];
    let mut seen = std::collections::BTreeSet::new();
    while let Some((path, depth)) = pending.pop() {
        let Some(contents) = read(&path)? else {
            continue;
        };
        found = true;
        let canonical = path.canonicalize()?;
        if shared == Some(canonical.as_path()) || !seen.insert(canonical) {
            continue;
        }
        if path != base {
            files.insert(
                path.strip_prefix(base).unwrap_or(&path).into(),
                digest(&contents),
            );
        }
        if depth == 5 {
            continue;
        }
        // Standalone imports are the form used by installed project instructions.
        let parent = path.parent().unwrap_or(base);
        for import in contents
            .lines()
            .filter_map(|line| line.trim().strip_prefix('@'))
        {
            let import = import.trim();
            if !import.is_empty() && !import.contains(char::is_whitespace) {
                let path = import
                    .strip_prefix("~/")
                    .map_or_else(|| parent.join(import), |part| home.join(part));
                pending.push((path, depth + 1));
            }
        }
    }
    Ok(found)
}

fn claude_memory(
    user: &mut BTreeMap<PathBuf, String>,
    home: &Path,
    config: &Path,
    root: &Path,
    memory_root: &Path,
    settings: &serde_json::Value,
) -> io::Result<()> {
    let mut memory = None;
    let mut enabled = true;
    let project = [
        claude_settings(&root.join(".claude/settings.json"))?,
        claude_settings(&root.join(".claude/settings.local.json"))?,
    ];
    for settings in std::iter::once(settings).chain(project.iter().flatten()) {
        if let Some(value) = settings["autoMemoryEnabled"].as_bool() {
            enabled = value;
        }
        if let Some(value) = settings["autoMemoryDirectory"].as_str() {
            memory = Some(
                value
                    .strip_prefix("~/")
                    .map_or_else(|| PathBuf::from(value), |part| home.join(part)),
            );
        }
    }
    if enabled && env::var_os("CLAUDE_CODE_DISABLE_AUTO_MEMORY").is_none_or(|value| value != "1") {
        let key: String = memory_root
            .to_string_lossy()
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let key = env::var_os("CLAUDE_CODE_PROJECT_DIR_NAME")
            .filter(|name| single_name(Path::new(name)))
            .unwrap_or_else(|| key.into());
        let path = memory.unwrap_or_else(|| config.join("projects").join(key).join("memory"));
        if path.is_absolute()
            && let Some(index) = read(&path.join("MEMORY.md"))?
        {
            user.insert("memory/MEMORY.md".into(), digest(index));
        }
    }
    Ok(())
}

fn single_name(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

fn claude_settings(path: &Path) -> io::Result<Option<serde_json::Value>> {
    Ok(read(path)?.and_then(|text| serde_json::from_str(&text).ok()))
}

fn claude_project(
    files: &mut BTreeMap<PathBuf, String>,
    cwd: &Path,
    root: &Path,
    home: &Path,
    instruction_mode: Option<&str>,
    shared: Option<&Path>,
) -> io::Result<()> {
    const CLAUDE: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"];
    let mut claude_found = false;
    for dir in cwd.ancestors() {
        for name in CLAUDE {
            if dir != home || name != ".claude/CLAUDE.md" {
                claude_found |= claude_doc(files, root, &dir.join(name), home, shared)?;
            }
        }
        if dir != home {
            markdown(files, root, &dir.join(".claude/rules"), 12)?;
            skills(files, root, &dir.join(".claude/skills"))?;
        }
    }
    if instruction_mode == Some("claude-md-and-agents-md")
        || (!claude_found && instruction_mode != Some("claude-md"))
    {
        for dir in cwd.ancestors() {
            for name in ["AGENTS.md", ".claude/AGENTS.md"] {
                claude_doc(files, root, &dir.join(name), home, shared)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn snapshot(
    harness: Harness,
    home: &Path,
    config: &Path,
    cwd: &Path,
    root: &Path,
    repo: Option<(&Path, Option<&str>)>,
) -> io::Result<Config> {
    let mut project = BTreeMap::new();
    let mut user = BTreeMap::new();
    let shared = match harness {
        Harness::Codex => {
            let settings = read(&config.join("config.toml"))?
                .and_then(|text| text.parse::<DocumentMut>().ok());
            let fallback: Vec<_> = settings
                .as_ref()
                .and_then(|doc| doc.get("project_doc_fallback_filenames")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(toml_edit::Value::as_str)
                .filter(|name| single_name(Path::new(name)))
                .collect();
            let shared = codex_doc(config, &[])?;
            let canonical = shared.as_ref().and_then(|path| path.canonicalize().ok());
            for dir in cwd.ancestors().take_while(|dir| dir.starts_with(root)) {
                if let Some(path) = codex_doc(dir, &fallback)?
                    && path.canonicalize().ok() != canonical
                {
                    add(&mut project, root, &path)?;
                }
                skills(&mut project, root, &dir.join(".agents/skills"))?;
            }
            skills(&mut user, home, &home.join(".agents/skills"))?;
            skills(&mut user, config, &config.join("skills"))?;
            skills(&mut user, config, &config.join("skills/.system"))?;
            skills(&mut user, config, Path::new("/etc/codex/skills"))?;
            for file in ["memories/memory_summary.md", "memories/MEMORY.md"] {
                add(&mut user, config, &config.join(file))?;
            }
            shared
        }
        Harness::Claude => {
            let settings = claude_settings(&config.join("settings.json"))?.unwrap_or_default();
            let mode = ["cc-plugin-agents-md@builtin", "agents-md@builtin"]
                .into_iter()
                .find_map(|name| {
                    settings["pluginConfigs"][name]["options"]["instructionFiles"].as_str()
                });
            let shared = (mode != Some("managed-only")).then(|| config.join("CLAUDE.md"));
            let canonical = shared.as_ref().and_then(|path| path.canonicalize().ok());
            claude_doc(
                &mut user,
                config,
                Path::new("/etc/claude-code/CLAUDE.md"),
                home,
                canonical.as_deref(),
            )?;
            if shared.is_some() {
                claude_project(&mut project, cwd, root, home, mode, canonical.as_deref())?;
                markdown(&mut user, config, &config.join("rules"), 12)?;
            }
            skills(&mut user, config, &config.join("skills"))?;
            claude_memory(
                &mut user,
                home,
                config,
                root,
                repo.map_or(root, |(root, _)| root),
                &settings,
            )?;
            shared
        }
    };
    let shared_text = shared.as_deref().map(read).transpose()?.flatten();
    let commit = repo.and_then(|(repo_root, commit)| {
        let target = shared?.canonicalize().ok()?;
        if target == repo_root.join(crate::check::RULES) && commit.is_some() {
            return commit.map(str::to_owned);
        }
        let dir = target.parent()?;
        loose_head(dir).or_else(|| git(dir, &["rev-parse", "--verify", "HEAD"]))
    });
    let shared = shared_text.map_or_else(String::new, digest);
    let context = digest((project, user));
    Ok(Config {
        hash: digest((&shared, &context)),
        shared,
        context,
        rules_commit: commit,
    })
}

#[cfg(test)]
mod tests {
    use super::{Harness, snapshot};
    use crate::local::Scratch;
    use std::{env, fs, os::unix::fs::symlink};

    #[test]
    fn factors_out_shared_rules_but_tracks_claude_skills_and_memory() {
        let scratch = Scratch::new(&env::temp_dir()).unwrap();
        let home = &scratch.0;
        let config = home.join(".claude");
        let project = home.join("project");
        let memory = home.join("memory");
        let skill = project.join(".claude/skills/example");
        fs::create_dir_all(&skill).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::create_dir(&memory).unwrap();
        fs::write(
            config.join("settings.json"),
            serde_json::json!({"autoMemoryDirectory": memory}).to_string(),
        )
        .unwrap();
        let shared = home.join("rules.md");
        fs::write(&shared, "Shared rules before").unwrap();
        symlink(&shared, config.join("CLAUDE.md")).unwrap();
        symlink(&shared, project.join("CLAUDE.md")).unwrap();
        fs::write(skill.join("SKILL.md"), "Skill instructions").unwrap();
        fs::write(memory.join("MEMORY.md"), "Memory index").unwrap();
        let stamp = || snapshot(Harness::Claude, home, &config, &project, &project, None).unwrap();

        let before = stamp();
        fs::write(&shared, "Shared rules after").unwrap();
        let after = stamp();
        assert_ne!(before.hash, after.hash);
        assert_eq!(before.context, after.context);
        fs::write(skill.join("SKILL.md"), "Updated skill").unwrap();
        let skill_changed = stamp();
        assert_ne!(after.context, skill_changed.context);
        fs::write(memory.join("MEMORY.md"), "Updated index").unwrap();
        if env::var_os("CLAUDE_CODE_DISABLE_AUTO_MEMORY").is_none_or(|value| value != "1") {
            assert_ne!(skill_changed.context, stamp().context);
        }
    }
}
