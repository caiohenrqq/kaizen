use super::at;
use crate::{
    check::RULES,
    git,
    install::{self, SKILLS},
};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const DATE: &str = "2000-01-01T00:00:00Z";

pub(super) fn clean_git_env(command: &mut Command) -> &mut Command {
    for (key, _) in env::vars_os().filter(|(key, _)| key.as_encoded_bytes().starts_with(b"GIT_")) {
        command.env_remove(key);
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

pub(super) fn git_at(root: &Path, args: &[&str]) -> Result<String, String> {
    git::output(
        clean_git_env(&mut Command::new("git"))
            .current_dir(root)
            .args(args),
        &format!("{}: git {}", root.display(), args[0]),
    )
}

pub(super) fn build(scenario: &Path, root: &Path) -> Result<(), String> {
    copy_tree(&scenario.join("fixture"), root)?;
    git_at(
        root,
        &["init", "-q", "--template=", "--initial-branch=main"],
    )?;
    for (key, value) in [
        ("user.name", "Kaizen Fixture"),
        ("user.email", "fixture@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git_at(root, &["config", "--local", key, value])?;
    }
    git_at(root, &["add", "-f", "--all"])?;
    let mut command = Command::new("git");
    git::output(
        clean_git_env(&mut command)
            .current_dir(root)
            .env("GIT_AUTHOR_DATE", DATE)
            .env("GIT_COMMITTER_DATE", DATE)
            .args(["commit", "-qm", "Fixture baseline", "--allow-empty"]),
        "commit fixture baseline",
    )?;
    if copy_optional_tree(&scenario.join("staged"), root)? {
        git_at(root, &["add", "-f", "--all"])?;
    }
    Ok(())
}

pub(super) fn candidate(checkout: &Path, dest: &Path) -> Result<(), String> {
    copy_plain_file(&checkout.join(RULES), &dest.join(RULES))?;
    skills(checkout, &dest.join(SKILLS))?;
    Ok(())
}

pub(super) fn empty_control(home: &Path) -> Result<(), String> {
    let rules = home.join(RULES);
    create_parent(&rules)?;
    fs::write(&rules, []).map_err(|error| at(&rules, &error))?;
    install::link_local(home, &rules, &home.join(SKILLS))
}

pub(super) fn skills(checkout: &Path, dest: &Path) -> Result<(), String> {
    copy_optional_tree(&checkout.join(SKILLS), dest)?;
    Ok(())
}

pub(super) fn base(checkout: &Path, reference: &str, dest: &Path) -> Result<(), String> {
    let commit = git_at(
        checkout,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )?;
    let commit = commit.trim();
    let listing = git_at(checkout, &["ls-tree", "-rz", commit, "--", RULES, SKILLS])?;
    for entry in listing.split_terminator('\0') {
        let (info, path) = entry.split_once('\t').ok_or("invalid git ls-tree entry")?;
        let mut fields = info.split_whitespace();
        let mode = fields.next().ok_or("missing git ls-tree mode")?;
        if !matches!(mode, "100644" | "100755") || fields.next() != Some("blob") {
            return Err(format!("{reference}:{path}: expected a regular file"));
        }
        let blob = fields.next().ok_or("missing git ls-tree object")?;
        let output = clean_git_env(&mut Command::new("git"))
            .current_dir(checkout)
            .args(["cat-file", "blob", blob])
            .output()
            .map_err(|error| format!("{reference}:{path}: git cat-file: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "{reference}:{path}: git cat-file failed ({})",
                output.status
            ));
        }
        let target = dest.join(path);
        create_parent(&target)?;
        fs::write(&target, output.stdout).map_err(|error| at(&target, &error))?;
        if mode == "100755" {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
                .map_err(|error| at(&target, &error))?;
        }
    }
    if !dest.join(RULES).is_file() {
        return Err(format!("{reference}:{RULES}: missing rules file"));
    }
    Ok(())
}

fn copy_optional_tree(from: &Path, to: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(from) {
        Ok(_) => {
            copy_tree(from, to)?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(at(from, &error)),
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let kind = fs::symlink_metadata(from)
        .map_err(|error| at(from, &error))?
        .file_type();
    if !kind.is_dir() {
        return Err(format!("{}: expected a directory", from.display()));
    }
    fs::create_dir_all(to).map_err(|error| at(to, &error))?;
    for entry in fs::read_dir(from).map_err(|error| at(from, &error))? {
        let entry = entry.map_err(|error| at(from, &error))?;
        let name = entry.file_name();
        if name.eq_ignore_ascii_case(".git") {
            return Err(format!("{}: .git is reserved", entry.path().display()));
        }
        let kind = entry
            .file_type()
            .map_err(|error| at(&entry.path(), &error))?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(name))?;
        } else {
            copy_plain_file(&entry.path(), &to.join(name))?;
        }
    }
    Ok(())
}

pub(super) fn copy_plain_file(from: &Path, to: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(from).map_err(|error| at(from, &error))?;
    if !metadata.is_file() {
        return Err(format!("{}: expected a regular file", from.display()));
    }
    create_parent(to)?;
    copy_file(from, to, metadata.permissions())
        .map_err(|error| format!("copy {} to {}: {error}", from.display(), to.display()))
}

// Stream fixture files without pulling platform copy fast paths into the release binary.
fn copy_file(from: &Path, to: &Path, permissions: fs::Permissions) -> io::Result<()> {
    let mut source = BufReader::new(fs::File::open(from)?);
    let mut dest = fs::File::create(to)?;
    loop {
        let chunk = source.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        dest.write_all(chunk)?;
        let len = chunk.len();
        source.consume(len);
    }
    dest.set_permissions(permissions)
}

fn create_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| at(parent, &error))?;
    }
    Ok(())
}
