use super::{command, evidence::valid_hash, optional, private_write};
use crate::{check, git, hotfix};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Value as TomlValue};

const BASE: &str = "main";
const REMOTE_BASE: &str = "refs/remotes/origin/main";
pub(super) const RETRO_TITLE: &str = "chore(retro): weekly retro ";
const MANIFEST: &str = "Cargo.toml";
const LOCK: &str = "Cargo.lock";
const PENDING_TAG: &str = "retro-pending-tag.json";

pub(super) struct Checkout<'a> {
    pub path: PathBuf,
    pub base: String,
    pub origin: String,
    root: &'a Path,
    state: &'a Path,
    branches: Vec<String>,
}

impl<'a> Checkout<'a> {
    pub fn prepare(root: &'a Path, state: &'a Path, week: &str) -> Result<Self, String> {
        if git_at(root, &["rev-parse", "--show-prefix"])? != "\n" {
            return Err("Run kaizen retro from the checkout root.".into());
        }
        let base = fetch(root)?;
        let origin = git_at(root, &["remote", "get-url", "origin"])?
            .trim_end()
            .to_owned();
        let branch = format!("retro/{week}");
        ensure_remote_absent(root, "heads", &branch)?;
        let open = open_pull_requests(root, &origin)?;
        if open
            .iter()
            .any(|(head, title)| head.starts_with("retro/") || title.starts_with(RETRO_TITLE))
        {
            return Err("an open retro PR already exists".into());
        }
        let path = state.join(format!("worktree-{week}-{}", std::process::id()));
        if path.symlink_metadata().is_ok() {
            return Err("retro worktree path already exists".into());
        }
        git_at(root, &["branch", &branch, &base])?;
        let checkout = Self {
            path,
            base,
            origin,
            root,
            state,
            branches: vec![branch.clone()],
        };
        let result = git::output(
            command("git", root)
                .args(["worktree", "add", "--"])
                .arg(&checkout.path)
                .arg(&branch),
            "git worktree add for retro",
        );
        if let Err(error) = result {
            return match checkout.clean() {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}. Cleanup failed: {cleanup}")),
            };
        }
        Ok(checkout)
    }

    pub fn clean(self) -> Result<(), String> {
        let mut errors = Vec::new();
        if let Err(error) = self.remove_worktree() {
            errors.push(error);
        }
        for branch in self.branches {
            if let Err(error) = git_at(self.root, &["branch", "-D", "--", &branch]) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(". "))
        }
    }

    fn remove_worktree(&self) -> Result<(), String> {
        let path = self.path.to_str().ok_or("invalid retro worktree path")?;
        let worktrees = git_at(self.root, &["worktree", "list", "--porcelain", "-z"])?;
        if worktrees
            .split('\0')
            .any(|field| field.strip_prefix("worktree ") == Some(path))
        {
            git::output(
                command("git", self.root)
                    .args(["worktree", "remove", "--force", "--"])
                    .arg(&self.path),
                "git worktree remove for retro",
            )?;
        } else if self.path.exists() {
            fs::remove_dir_all(&self.path)
                .map_err(|error| format!("cannot remove partial retro worktree: {error}"))?;
        }
        Ok(())
    }

    pub fn diff(&self) -> Result<String, String> {
        git_at(&self.path, &["diff", "--no-ext-diff", "--cached"])
    }

    pub fn publish(
        &mut self,
        week: &str,
        public: &str,
        highlights: &str,
        changes: &[(&str, &str)],
    ) -> Result<String, String> {
        let title = format!("{RETRO_TITLE}{week}");
        let commit = self.commit(&title, changes)?;
        if fetch(&self.path)? != self.base {
            return Err(
                "origin/main changed while the retro ran. Retry against the new base.".into(),
            );
        }
        let branch = self.branches[0].clone();
        let merged = self.merge(&branch, &title, &body(public, true), &commit)?;
        self.update_main().map_err(|error| {
            format!("Retro merged at {merged}. Local checkout update failed: {error}")
        })?;
        self.release(&merged, highlights)
            .map_err(|error| format!("Retro merged at {merged}. Release failed: {error}"))
    }

    fn commit(&self, title: &str, changes: &[(&str, &str)]) -> Result<String, String> {
        let parent = revision(&self.path, "HEAD")?;
        let names: Vec<_> = changes.iter().map(|(name, _)| *name).collect();
        git::output(
            command("git", &self.path)
                .args(["commit", "--only", "-m", title, "--"])
                .args(&names),
            "git commit for retro",
        )?;
        let commit = revision(&self.path, "HEAD")?;
        let files = git_at(
            &self.path,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-z",
                &commit,
            ],
        )?;
        let actual: std::collections::BTreeSet<_> = files.split_terminator('\0').collect();
        if actual != names.into_iter().collect() || revision(&self.path, "HEAD^1")? != parent {
            return Err("the commit changed files outside the validated edit".into());
        }
        verify_files(&self.path, &commit, changes)?;
        Ok(commit)
    }

    fn merge(&self, branch: &str, title: &str, body: &str, commit: &str) -> Result<String, String> {
        let base = revision(&self.path, &format!("{commit}^1"))?;
        let reference = format!("refs/heads/{branch}");
        git_at(
            &self.path,
            &[
                "push",
                "--no-follow-tags",
                &format!("--force-with-lease={reference}:"),
                "origin",
                &format!("{reference}:{reference}"),
            ],
        )?;
        let pr = hotfix::open_pr(&self.origin, BASE, branch, title, body)?;
        println!("Opened {pr}");
        hotfix::wait_for_retro_checks(&pr, commit)?;
        if fetch(&self.path)? != base {
            return Err(format!("origin/main changed while CI ran for {pr}"));
        }
        hotfix::enable_auto_merge(&pr, commit)?;
        hotfix::wait_for_merge(&pr)?;
        let merged = git::output(
            command("gh", &self.path).args([
                "pr",
                "view",
                &pr,
                "--json",
                "mergeCommit",
                "--jq",
                ".mergeCommit.oid",
            ]),
            "gh pr view for merged commit",
        )?;
        let merged = merged.trim();
        if !valid_hash(merged) {
            return Err("GitHub did not return a valid merge commit".into());
        }
        fetch(&self.path)?;
        git_at(
            &self.path,
            &["merge-base", "--is-ancestor", merged, REMOTE_BASE],
        )
        .map_err(|error| format!("PR merge commit is missing from origin/main: {error}"))?;
        if revision(&self.path, &format!("{merged}^1"))? != base
            || revision(&self.path, &format!("{merged}^{{tree}}"))?
                != revision(&self.path, &format!("{commit}^{{tree}}"))?
        {
            return Err(format!(
                "PR {pr} merged at {merged} with a different base or tree than CI tested"
            ));
        }
        Ok(merged.into())
    }

    fn release(&mut self, retro: &str, highlights: &str) -> Result<String, String> {
        let base = revision(&self.path, REMOTE_BASE)?;
        git_at(&self.path, &["merge-base", "--is-ancestor", retro, &base])?;
        git_at(&self.path, &["switch", "--detach", &base])?;
        check::run(self.path.join(check::RULES).as_os_str())?;
        let (version, manifest, lock) = bump(&self.path)?;
        let tag = format!("v{version}");
        let branch = format!("chore/release-{version}");
        ensure_remote_absent(&self.path, "heads", &branch)?;
        ensure_remote_absent(&self.path, "tags", &tag)?;
        let local = git_at(&self.path, &["tag", "--list", &tag])?;
        if !local.is_empty() {
            return Err(format!("local tag {tag} already exists"));
        }
        if open_pull_requests(&self.path, &self.origin)?
            .iter()
            .any(|(_, title)| title.starts_with("chore: release "))
        {
            return Err("an open release PR already exists".into());
        }
        git_at(&self.path, &["branch", &branch, &base])?;
        self.branches.push(branch.clone());
        git_at(&self.path, &["switch", "--", &branch])?;
        let files = [(MANIFEST, manifest.as_str()), (LOCK, lock.as_str())];
        for (path, contents) in files {
            stage(&self.path, path, contents)?;
        }
        let title = format!("chore: release {version}");
        let commit = self.commit(&title, &files)?;
        if fetch(&self.path)? != base {
            return Err("origin/main changed while preparing the release".into());
        }
        let merged = self.merge(&branch, &title, &body(highlights, false), &commit)?;
        let pending = PendingTag {
            version,
            merged,
            highlights: highlights.into(),
        };
        let json = serde_json::to_string(&pending)
            .map_err(|error| format!("cannot encode pending tag: {error}"))?;
        private_write(&self.state.join(PENDING_TAG), &json)
            .map_err(|error| format!("Release PR merged at {}. {error}", pending.merged))?;
        tag_result(&self.path, self.state, &pending)?;
        Ok(tag)
    }

    pub fn resume_tag(&self, dry: bool) -> Result<Option<String>, String> {
        let saved = optional(&self.state.join(PENDING_TAG))?;
        if saved.is_empty() {
            return Ok(None);
        }
        let pending: PendingTag =
            serde_json::from_str(&saved).map_err(|_| "invalid pending release tag record")?;
        pending.validate(&self.path)?;
        if !dry {
            tag_result(&self.path, self.state, &pending)?;
            self.update_main()?;
        }
        Ok(Some(format!("v{}", pending.version)))
    }

    pub fn update_main(&self) -> Result<(), String> {
        if git_at(self.root, &["branch", "--show-current"])?.trim() == BASE
            && git_at(self.root, &["status", "--porcelain"])?.is_empty()
        {
            hotfix::fast_forward(&mut command("git", self.root), BASE)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingTag {
    version: String,
    merged: String,
    highlights: String,
}

impl PendingTag {
    fn validate(&self, cwd: &Path) -> Result<(), String> {
        let parts: Vec<_> = self.version.split('.').collect();
        if parts.len() != 3
            || parts.iter().any(|part| part.parse::<u64>().is_err())
            || !valid_hash(&self.merged)
        {
            return Err("invalid pending release version or commit".into());
        }
        git_at(
            cwd,
            &["merge-base", "--is-ancestor", &self.merged, REMOTE_BASE],
        )?;
        let title = git_at(cwd, &["show", "-s", "--format=%s", &self.merged])?;
        if title.trim_end() != format!("chore: release {}", self.version) {
            return Err("pending tag does not name its release commit".into());
        }
        Ok(())
    }

    fn push(&self, cwd: &Path) -> Result<(), String> {
        let tag = format!("v{}", self.version);
        let reference = format!("refs/tags/{tag}");
        let peeled = format!("{reference}^{{}}");
        let remote = git_at(cwd, &["ls-remote", "--tags", "origin", &reference, &peeled])?;
        if !remote.is_empty() {
            if remote
                .lines()
                .any(|line| line.split_once('\t') == Some((self.merged.as_str(), peeled.as_str())))
            {
                return Ok(());
            }
            return Err(format!("origin tag {tag} differs from the pending release"));
        }
        if git_at(cwd, &["tag", "--list", &tag])?.is_empty() {
            git_at(
                cwd,
                &["tag", "-a", &tag, &self.merged, "-m", &self.highlights],
            )?;
        } else {
            verify_local_tag(cwd, &reference, &peeled, self)?;
        }
        git_at(
            cwd,
            &[
                "push",
                "--no-follow-tags",
                "origin",
                &format!("{reference}:{reference}"),
            ],
        )?;
        Ok(())
    }
}

fn verify_local_tag(
    cwd: &Path,
    reference: &str,
    peeled: &str,
    pending: &PendingTag,
) -> Result<(), String> {
    let notes = git_at(cwd, &["for-each-ref", "--format=%(contents)", reference])?;
    let signature = git_at(
        cwd,
        &["for-each-ref", "--format=%(contents:signature)", reference],
    )?;
    let notes = notes
        .trim_end()
        .strip_suffix(signature.trim_end())
        .unwrap_or(notes.trim_end());
    if git_at(cwd, &["cat-file", "-t", reference])?.trim() != "tag"
        || revision(cwd, peeled)? != pending.merged
        || notes.trim_end() != pending.highlights.trim_end()
    {
        return Err(format!(
            "local {reference} differs from the pending release"
        ));
    }
    Ok(())
}

fn tag_result(cwd: &Path, state: &Path, pending: &PendingTag) -> Result<(), String> {
    pending.push(cwd).map_err(|error| {
        format!(
            "Release PR merged at {}. Tag v{} remains pending: {error}",
            pending.merged, pending.version
        )
    })?;
    fs::remove_file(state.join(PENDING_TAG))
        .map_err(|error| format!("cannot clear pending tag record: {error}"))
}

pub(super) fn git_at(cwd: &Path, args: &[&str]) -> Result<String, String> {
    git::output(command("git", cwd).args(args), &format!("git {}", args[0]))
}

fn revision(cwd: &Path, reference: &str) -> Result<String, String> {
    let hash = git_at(cwd, &["rev-parse", "--verify", reference])?;
    let hash = hash.trim();
    if !valid_hash(hash) {
        return Err("invalid Git revision".into());
    }
    Ok(hash.into())
}

fn fetch(cwd: &Path) -> Result<String, String> {
    git_at(
        cwd,
        &[
            "fetch",
            "--no-tags",
            "origin",
            &format!("+refs/heads/{BASE}:{REMOTE_BASE}"),
        ],
    )?;
    revision(cwd, REMOTE_BASE)
}

fn ensure_remote_absent(cwd: &Path, kind: &str, name: &str) -> Result<(), String> {
    if !git_at(
        cwd,
        &["ls-remote", "origin", &format!("refs/{kind}/{name}")],
    )?
    .is_empty()
    {
        return Err(format!("origin {name} already exists"));
    }
    Ok(())
}

fn open_pull_requests(cwd: &Path, origin: &str) -> Result<Vec<(String, String)>, String> {
    let list = git::output(
        command("gh", cwd).args([
            "pr",
            "list",
            "--repo",
            origin,
            "--base",
            BASE,
            "--state",
            "open",
            "--limit",
            "1000",
            "--json",
            "headRefName,title",
        ]),
        "gh pr list",
    )?;
    let prs: Vec<Value> = serde_json::from_str(&list).map_err(|_| "invalid open PR JSON")?;
    if prs.len() >= 1000 {
        return Err("too many open PRs to check for concurrent retros or releases".into());
    }
    prs.into_iter()
        .map(|pr| {
            let head = pr["headRefName"].as_str().ok_or("missing PR head")?;
            let title = pr["title"].as_str().ok_or("missing PR title")?;
            Ok((head.into(), title.into()))
        })
        .collect()
}

pub(super) fn stage(cwd: &Path, name: &str, contents: &str) -> Result<(), String> {
    let path = cwd.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("{name} must be a regular file"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{name}: {error}")),
    }
    if let Some(parent) = path.parent()
        && (!parent.is_dir()
            || fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.is_symlink()))
    {
        return Err(format!("invalid directory for {name}"));
    }
    fs::write(path, contents).map_err(|error| format!("cannot write {name}: {error}"))?;
    git_at(cwd, &["add", "--", name])?;
    Ok(())
}

fn verify_files(cwd: &Path, commit: &str, files: &[(&str, &str)]) -> Result<(), String> {
    for (path, expected) in files {
        if git_at(cwd, &["show", &format!("{commit}:{path}")])? != *expected {
            return Err(format!(
                "commit {commit} differs from the validated file {path}"
            ));
        }
    }
    Ok(())
}

fn body(summary: &str, retro: bool) -> String {
    let check = if retro {
        "Rules and Core checks passed."
    } else {
        "The package and lockfile versions match."
    };
    hotfix::PR_TEMPLATE
        .replace("Closes #", summary)
        .replace("List the exact commands you ran and their results.", check)
        .replace(
            "List skipped checks, why you skipped them and what risk remains.",
            "Required CI checks and secret scanning run on this pull request.",
        )
        .replace("Describe any breaking changes or write `None`.", "None.")
}

fn bump(cwd: &Path) -> Result<(String, String, String), String> {
    let read = |path| -> Result<DocumentMut, String> {
        fs::read_to_string(cwd.join(path))
            .map_err(|error| format!("cannot read {path}: {error}"))?
            .parse()
            .map_err(|error| format!("cannot parse {path}: {error}"))
    };
    let mut manifest = read(MANIFEST)?;
    let mut lock = read(LOCK)?;
    let package = manifest
        .get_mut("package")
        .and_then(Item::as_table_mut)
        .ok_or("manifest has no package")?;
    let name = package
        .get("name")
        .and_then(Item::as_str)
        .ok_or("manifest has no package name")?
        .to_owned();
    let version = package
        .get_mut("version")
        .and_then(Item::as_value_mut)
        .ok_or("manifest has no package version")?;
    let old = version.as_str().ok_or("package version is not a string")?;
    let parts: Vec<_> = old
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<_, _>>()
        .map_err(|_| "expected a stable X.Y.Z package version")?;
    let [major, minor, _] = parts[..] else {
        return Err("expected a stable X.Y.Z package version".into());
    };
    let new = format!(
        "{major}.{}.0",
        minor.checked_add(1).ok_or("minor version overflow")?
    );
    let packages = lock
        .get_mut("package")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or("lockfile has no packages")?;
    let mut roots = packages.iter_mut().filter(|entry| {
        entry.get("name").and_then(Item::as_str) == Some(&name) && !entry.contains_key("source")
    });
    let root = roots.next().ok_or("lockfile has no root package")?;
    if roots.next().is_some() {
        return Err("lockfile has multiple root packages with that name".into());
    }
    drop(roots);
    let locked = root
        .get_mut("version")
        .and_then(Item::as_value_mut)
        .ok_or("lockfile has no root version")?;
    if locked.as_str() != Some(old) {
        return Err("manifest and lockfile versions differ".into());
    }
    for value in [version, locked] {
        let mut replacement = TomlValue::from(new.as_str());
        *replacement.decor_mut() = value.decor().clone();
        *value = replacement;
    }
    Ok((new, manifest.to_string(), lock.to_string()))
}
