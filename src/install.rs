use std::env;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

const MANIFEST: &str = "skills/upstream.txt";
const SKILL_DIRS: [&str; 2] = [".claude/skills", ".agents/skills"];
const STORE: &str = ".local/share/kaizen/upstream";

pub(crate) fn run(plan: bool) -> Result<(), String> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let home = home
        .filter(|path| path.is_absolute())
        .ok_or("Set HOME to an absolute path before running kaizen install.")?;
    let repo = env::current_dir().map_err(|error| format!("Cannot find checkout: {error}"))?;
    let rules = repo.join("rules/AGENTS.md");
    require_file(&rules)
        .map_err(|error| format!("{error}. Run kaizen install from the checkout root."))?;

    let mut links = vec![
        Link::new(&rules, home.join(".claude/CLAUDE.md")),
        Link::new(&rules, home.join(".codex/AGENTS.md")),
    ];
    for source in local_skills(&repo.join("skills"))? {
        let name = source.file_name().ok_or("Missing skill directory name.")?;
        for dir in SKILL_DIRS {
            links.push(Link::new(&source, home.join(dir).join(name)));
        }
    }

    let manifest = repo.join(MANIFEST);
    let contents = read_manifest(&manifest)?;
    let mut downloads = Vec::new();
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let pin = Pin::parse(line).ok_or_else(|| {
            format!(
                "{}:{}: expected owner/repo full-commit skill-name",
                manifest.display(),
                index + 1
            )
        })?;
        let store = home
            .join(STORE)
            .join(pin.repo)
            .join(pin.commit)
            .join(pin.name);
        let source = store.join(SKILL_DIRS[1]).join(pin.name);
        for dir in SKILL_DIRS {
            let target = home.join(dir).join(pin.name);
            if links.iter().any(|link| link.target == target) {
                return Err(format!(
                    "{}: multiple sources for this skill. Give it one source.",
                    target.display()
                ));
            }
            links.push(Link::new(&source, target));
        }
        if !download_ready(&store, &source)? {
            downloads.push((pin, store, source));
        }
    }

    let mut pending = Vec::new();
    for link in links {
        if link.is_missing()? {
            pending.push(link);
        }
    }
    if pending.is_empty() && downloads.is_empty() {
        println!("Already installed. No changes.");
        return Ok(());
    }
    for (pin, store, source) in downloads {
        println!(
            "Install {} from {}@{} into {}",
            pin.name,
            pin.repo,
            pin.commit,
            store.display()
        );
        if !plan {
            pin.install(&store, &source)?;
        }
    }
    for link in pending {
        println!(
            "Link {} -> {}",
            link.target.display(),
            link.source.display()
        );
        if !plan {
            link.create()?;
        }
    }
    Ok(())
}

struct Link {
    source: PathBuf,
    target: PathBuf,
}

impl Link {
    fn new(source: &Path, target: PathBuf) -> Self {
        Self {
            source: source.to_owned(),
            target,
        }
    }

    fn is_missing(&self) -> Result<bool, String> {
        match fs::read_link(&self.target) {
            Ok(path) if path == self.source => Ok(false),
            Ok(_) if refers_to(&self.target, &self.source) => Ok(false),
            Ok(_) => Err(conflict(&self.target)),
            Err(error) if error.kind() == ErrorKind::InvalidInput => Err(conflict(&self.target)),
            Err(error) if missing_component(&error) => {
                check_parent(&self.target)?;
                Ok(true)
            }
            Err(error) => Err(path_error(&self.target, &error)),
        }
    }

    fn create(&self) -> Result<(), String> {
        create_parent(&self.target)?;
        match symlink(&self.source, &self.target) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists && !self.is_missing()? => Ok(()),
            result => result.map_err(|error| path_error(&self.target, &error)),
        }
    }
}

fn local_skills(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(path_error(dir, &error)),
    };
    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| path_error(dir, &error))?;
        let kind = entry
            .file_type()
            .map_err(|error| path_error(&entry.path(), &error))?;
        if kind.is_dir() {
            skills.push(entry.path());
        }
    }
    Ok(skills)
}

fn refers_to(target: &Path, source: &Path) -> bool {
    match (fs::metadata(target), fs::metadata(source)) {
        (Ok(target), Ok(source)) => target.dev() == source.dev() && target.ino() == source.ino(),
        _ => false,
    }
}

fn read_manifest(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(path_error(path, &error)),
    }
}

struct Pin<'a> {
    repo: &'a str,
    commit: &'a str,
    name: &'a str,
}

impl<'a> Pin<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let (repo, commit, name) = (fields.next()?, fields.next()?, fields.next()?);
        let (owner, project) = repo.split_once('/')?;
        (fields.next().is_none()
            && valid_name(owner)
            && valid_name(project)
            && valid_name(name)
            && commit.len() == 40
            && commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(Self { repo, commit, name })
    }

    fn install(&self, store: &Path, source: &Path) -> Result<(), String> {
        // Give the external installer a new home so its writes cannot replace user skills.
        create_parent(store)?;
        DirBuilder::new()
            .mode(0o700)
            .create(store)
            .map_err(|error| {
                if error.kind() == ErrorKind::AlreadyExists {
                    conflict(store)
                } else {
                    path_error(store, &error)
                }
            })?;
        if let Err(error) = self.download(store, source) {
            fs::remove_dir_all(store).map_err(|cleanup| {
                format!("{error}. Cleanup failed: {}", path_error(store, &cleanup))
            })?;
            return Err(error);
        }
        Ok(())
    }

    fn download(&self, store: &Path, source: &Path) -> Result<(), String> {
        let pinned = format!("{}@{}", self.repo, self.commit);
        let status = Command::new("npx")
            .args([
                "skills",
                "add",
                &pinned,
                "-g",
                "-a",
                "claude-code",
                "codex",
                "--skill",
                self.name,
                "-y",
            ])
            .current_dir(store)
            .env("HOME", store)
            .env("CODEX_HOME", store.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", store.join(".claude"))
            .env("XDG_STATE_HOME", store.join(".local/state"))
            .env("npm_config_cache", store.join(".npm"))
            .env("npm_config_yes", "true")
            .status()
            .map_err(|error| format!("Cannot run npx for {pinned}: {error}"))?;
        if !status.success() {
            return Err(format!(
                "npx failed to install {} from {pinned}: {status}",
                self.name
            ));
        }
        require_file(&source.join("SKILL.md"))?;
        let ready = store.join("ready");
        File::create_new(&ready).map_err(|error| path_error(&ready, &error))?;
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn download_ready(store: &Path, source: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(store) {
        Ok(metadata) if metadata.is_dir() => {
            if require_file(&store.join("ready")).is_ok()
                && require_file(&source.join("SKILL.md")).is_ok()
            {
                Ok(true)
            } else {
                Err(conflict(store))
            }
        }
        Ok(_) => Err(conflict(store)),
        Err(error) if missing_component(&error) => {
            check_parent(store)?;
            Ok(false)
        }
        Err(error) => Err(path_error(store, &error)),
    }
}

fn require_file(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|error| path_error(path, &error))?;
    if metadata.is_file() {
        Ok(())
    } else {
        Err(format!("{}: expected a file", path.display()))
    }
}

fn check_parent(path: &Path) -> Result<(), String> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(metadata) if metadata.is_symlink() && parent.is_dir() => break,
            Ok(_) => return Err(conflict(parent)),
            Err(error) if missing_component(&error) => (),
            Err(error) => return Err(path_error(parent, &error)),
        }
    }
    Ok(())
}

fn missing_component(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn create_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| path_error(parent, &error))?;
    }
    Ok(())
}

fn conflict(path: &Path) -> String {
    format!(
        "{} already exists. Move it aside before retrying.",
        path.display()
    )
}

fn path_error(path: &Path, error: &io::Error) -> String {
    format!("{}: {error}", path.display())
}
