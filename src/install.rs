mod codex_trust;
mod hook_settings;
mod hooks;
mod settings_file;
mod timer;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const SKILLS: &str = "skills";
pub(crate) const MANIFEST: &str = "skills/upstream.txt";
const SKILL_DIRS: [&str; 2] = [".claude/skills", ".agents/skills"];
const STORE: &str = ".local/share/kaizen/upstream";

pub(crate) fn run(plan: bool) -> Result<(), String> {
    let home = home()?;
    let repo = env::current_dir().map_err(|error| format!("Cannot find checkout: {error}"))?;
    let mut links = local_links(&home, &repo.join(crate::check::RULES), &repo.join(SKILLS))
        .map_err(|error| format!("{error}. Run kaizen install from the checkout root."))?;

    let manifest = repo.join(MANIFEST);
    let contents = read_manifest(&manifest)?;
    let mut checkouts: Vec<Checkout<'_>> = Vec::new();
    let mut pending_skills = Vec::new();
    for pin in manifest_pins(&manifest, &contents) {
        let pin = pin?;
        let Pin { repo, commit, path } = pin;
        let store = home.join(STORE).join(repo).join(&commit);
        let source = store.join(path);
        let name = pin_name(path);
        for dir in SKILL_DIRS {
            let target = home.join(dir).join(name);
            if links.iter().any(|link| link.target == target) {
                return Err(format!(
                    "{}: multiple sources for this skill. Give it one source.",
                    target.display()
                ));
            }
            links.push(Link::new(&source, target));
        }
        if checkouts.iter().any(|checkout| checkout.store == store) {
            pending_skills.push((store, source));
        } else if checkout_exists(&store, &commit)? {
            require_skill(&store, &source)?;
        } else {
            pending_skills.push((store.clone(), source));
            checkouts.push(Checkout {
                repo,
                commit,
                store,
            });
        }
    }

    let mut pending = Vec::new();
    for link in links {
        if link.is_missing()? {
            pending.push(link);
        }
    }
    let hooks = hooks::Hooks::prepare(&home)?;
    let timers = timer::Timers::prepare(&repo)?;
    let links_or_skills = !pending.is_empty() || !checkouts.is_empty();
    for checkout in checkouts {
        println!(
            "Fetch {}@{} into {}",
            checkout.repo,
            checkout.commit,
            checkout.store.display()
        );
        if !plan {
            checkout.install()?;
        }
    }
    if !plan {
        for (store, source) in pending_skills {
            require_skill(&store, &source)?;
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
    let hooks_changed = hooks.run(plan)?;
    let timer_changed = timers.install(plan)?;
    if !(hooks_changed || timer_changed || links_or_skills) {
        println!("Already installed. No changes.");
    }
    Ok(())
}

pub(crate) fn link_local(home: &Path, rules: &Path, skills: &Path) -> Result<(), String> {
    for link in local_links(home, rules, skills)? {
        link.create()?;
    }
    Ok(())
}

fn local_links(home: &Path, rules: &Path, skills: &Path) -> Result<Vec<Link>, String> {
    require_file(rules)?;

    let mut links = vec![
        Link::new(rules, home.join(".claude/CLAUDE.md")),
        Link::new(rules, home.join(".codex/AGENTS.md")),
    ];
    for name in local_skills(skills)? {
        let source = skills.join(&name);
        for dir in SKILL_DIRS {
            links.push(Link::new(&source, home.join(dir).join(&name)));
        }
    }

    Ok(links)
}

fn home() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "Set HOME to an absolute path before running kaizen install.".into())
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

pub(crate) fn local_skills(dir: &Path) -> Result<Vec<OsString>, String> {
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
            skills.push(entry.file_name());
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

pub(crate) struct Pin<'a> {
    pub repo: &'a str,
    pub commit: String,
    pub path: &'a str,
}

pub(crate) fn manifest_pins<'a>(
    manifest: &'a Path,
    contents: &'a str,
) -> impl Iterator<Item = Result<Pin<'a>, String>> {
    contents
        .lines()
        .enumerate()
        .filter_map(move |(index, line)| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            Some(
                parse_pin(line)
                    .map(|(repo, commit, path)| Pin { repo, commit, path })
                    .ok_or_else(|| {
                        format!(
                            "{}:{}: expected owner/repo full-commit path/to/skill-dir",
                            manifest.display(),
                            index + 1
                        )
                    }),
            )
        })
}

pub(crate) fn pin_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub(crate) fn parse_pin(line: &str) -> Option<(&str, String, &str)> {
    let mut fields = line.split_whitespace();
    let (repo, commit, path) = (fields.next()?, fields.next()?, fields.next()?);
    let (owner, project) = repo.split_once('/')?;
    if fields.next().is_some()
        || !valid_name(owner)
        || !valid_name(project)
        || commit.len() != 40
        || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | ".." | ".git"))
    {
        return None;
    }
    Some((repo, commit.to_ascii_lowercase(), path))
}

struct Checkout<'a> {
    repo: &'a str,
    commit: String,
    store: PathBuf,
}

impl Checkout<'_> {
    fn install(&self) -> Result<(), String> {
        create_parent(&self.store)?;
        // Claim the directory before Git writes to it, even if another install races us.
        fs::create_dir(&self.store).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                conflict(&self.store)
            } else {
                path_error(&self.store, &error)
            }
        })?;
        if let Err(error) = self.fetch() {
            fs::remove_dir_all(&self.store).map_err(|cleanup| {
                format!(
                    "{error}. Cleanup failed: {}",
                    path_error(&self.store, &cleanup)
                )
            })?;
            return Err(error);
        }
        Ok(())
    }

    fn fetch(&self) -> Result<(), String> {
        let url = format!("https://github.com/{}", self.repo);
        for args in [
            &["init", "-q", "--template=", "--object-format=sha1"][..],
            &["fetch", "-q", "--depth", "1", &url, &self.commit],
            &["checkout", "-q", "--detach", "FETCH_HEAD"],
        ] {
            let status = git_command()
                .arg("-C")
                .arg(&self.store)
                .args([
                    "--git-dir=.git",
                    "--work-tree=.",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .status()
                .map_err(|error| path_error(&self.store, &error))?;
            if !status.success() {
                return Err(format!(
                    "{}: git {} failed: {status}",
                    self.store.display(),
                    args[0]
                ));
            }
        }
        if checkout_exists(&self.store, &self.commit)? {
            Ok(())
        } else {
            Err(format!(
                "{}: Git checkout disappeared",
                self.store.display()
            ))
        }
    }
}

fn git_command() -> Command {
    // Keep paths inherited from Git hooks out of the new checkout.
    let mut command = Command::new("env");
    for key in [
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
    ] {
        command.args(["-u", key]);
    }
    command.arg("git");
    command
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

fn checkout_exists(store: &Path, commit: &str) -> Result<bool, String> {
    match fs::symlink_metadata(store) {
        Ok(metadata)
            if metadata.is_dir()
                && fs::read_to_string(store.join(".git/HEAD"))
                    .is_ok_and(|head| head.trim() == commit) =>
        {
            Ok(true)
        }
        Ok(_) => Err(conflict(store)),
        Err(error) if missing_component(&error) => {
            check_parent(store)?;
            Ok(false)
        }
        Err(error) => Err(path_error(store, &error)),
    }
}

fn require_skill(store: &Path, source: &Path) -> Result<(), String> {
    // A symlink could resolve outside the pinned checkout.
    for dir in source.ancestors().take_while(|dir| *dir != store) {
        let metadata = fs::symlink_metadata(dir).map_err(|error| path_error(dir, &error))?;
        if !metadata.is_dir() {
            return Err(format!(
                "{}: expected a skill directory in the checkout",
                dir.display()
            ));
        }
    }
    let file = source.join("SKILL.md");
    let metadata = fs::symlink_metadata(&file).map_err(|error| path_error(&file, &error))?;
    if !metadata.is_file() {
        return Err(format!("{}: expected a file", file.display()));
    }
    Ok(())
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
