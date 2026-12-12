use super::{PRIVATE_LEDGER, Summary, command, evidence::valid_hash, optional, private_write};
use crate::{check, git, hotfix};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use toml_edit::{DocumentMut, Item, Value as TomlValue};

const BASE: &str = "main";
const REMOTE_BASE: &str = "refs/remotes/origin/main";
pub(super) const RETRO_TITLE: &str = "chore(retro): weekly retro ";
const MANIFEST: &str = "Cargo.toml";
const LOCK: &str = "Cargo.lock";
const JOURNAL_PREFIX: &str = "retro-publish-";

pub(super) fn pending_week(state: &Path, current: &str) -> Result<String, String> {
    let entries =
        fs::read_dir(state).map_err(|error| format!("cannot read retro state: {error}"))?;
    let mut oldest = current.to_owned();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read retro state entry: {error}"))?;
        let name = entry.file_name();
        let Some(week) = name
            .to_str()
            .and_then(|name| name.strip_prefix(JOURNAL_PREFIX))
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|week| {
                week.len() == 8
                    && week.split_once("-W").is_some_and(|(year, number)| {
                        year.len() == 4
                            && year.bytes().all(|byte| byte.is_ascii_digit())
                            && number
                                .parse::<u8>()
                                .is_ok_and(|number| (1..=53).contains(&number))
                    })
            })
        else {
            continue;
        };
        if week >= oldest.as_str() {
            continue;
        }
        let saved = optional(&entry.path())?;
        let journal: PublishState = serde_json::from_str(&saved)
            .map_err(|_| format!("invalid publish record for {week}"))?;
        if !journal.tag_pushed || journal.baseline_budget_usd.is_some() {
            oldest = week.into();
        }
    }
    Ok(oldest)
}

pub(super) struct Checkout<'a> {
    pub path: PathBuf,
    pub base: String,
    pub origin: String,
    root: &'a Path,
    journal_path: Option<PathBuf>,
    journal: Option<PublishState>,
    branches: Vec<String>,
}

impl<'a> Checkout<'a> {
    pub fn prepare(root: &'a Path, state: &'a Path, week: Option<&str>) -> Result<Self, String> {
        if git_at(root, &["rev-parse", "--show-prefix"])? != "\n" {
            return Err("Run kaizen retro from the checkout root.".into());
        }
        let base = fetch_when_online(root)?;
        let origin = git_at(root, &["remote", "get-url", "origin"])?
            .trim_end()
            .to_owned();
        let state = state
            .canonicalize()
            .map_err(|error| format!("cannot resolve retro state directory: {error}"))?;
        let branch = week.map(|week| format!("retro/{week}"));
        let journal_path = week.map(|week| state.join(format!("{JOURNAL_PREFIX}{week}.json")));
        let journal = match &journal_path {
            Some(path) => PublishState::load(path, &origin)?,
            None => None,
        };
        if let Some(branch) = &branch
            && journal.is_none()
        {
            ensure_remote_absent(root, "heads", branch)?;
            let open = open_pull_requests(root, &origin)?;
            if open
                .iter()
                .any(|(head, title)| head.starts_with("retro/") || title.starts_with(RETRO_TITLE))
            {
                return Err("an open retro PR already exists".into());
            }
        }
        let label = week.unwrap_or("daily");
        let path = state.join(format!("worktree-{label}-{}", std::process::id()));
        if path.symlink_metadata().is_ok() {
            return Err("retro worktree path already exists".into());
        }
        let mut branches = Vec::new();
        let mut add = command("git", root);
        add.args(["worktree", "add"]);
        let target = if let Some(branch) = &branch
            && journal.is_none()
        {
            git_at(root, &["branch", branch, &base])?;
            branches.push(branch.clone());
            branch
        } else {
            if let Some(record) = &journal {
                record.clean_interrupted_checkout(root, &state, label)?;
            }
            add.arg("--detach");
            &base
        };
        let result = git::output(
            add.arg("--").arg(&path).arg(target),
            "git worktree add for retro",
        );
        let checkout = Self {
            path,
            base,
            origin,
            root,
            journal_path,
            journal,
            branches,
        };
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
        if let Err(error) = remove_worktree(self.root, &self.path) {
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

    pub fn diff(&self) -> Result<String, String> {
        git_at(&self.path, &["diff", "--no-ext-diff", "--cached"])
    }

    pub fn publish(
        &mut self,
        week: &str,
        summary: &Summary,
        changes: &[(&str, &str)],
        issues: Vec<Issue>,
        private_ledger: Option<String>,
        baseline_budget_usd: f64,
    ) -> Result<String, String> {
        let title = format!("{RETRO_TITLE}{week}");
        let commit = self.commit(&title, changes)?;
        if fetch(&self.path)? != self.base {
            return Err(
                "origin/main changed while the retro ran. Retry against the new base.".into(),
            );
        }
        self.journal = Some(PublishState {
            origin: self.origin.clone(),
            worktree: self
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned),
            retro: Pull::new(
                self.branches
                    .first()
                    .ok_or("missing publish branch")?
                    .clone(),
                title,
                body(&summary.public.join("\n\n"), true),
                commit,
            ),
            release: None,
            version: None,
            highlights: summary.highlights(),
            tag_pushed: false,
            issues,
            private_ledger,
            baseline_budget_usd: Some(baseline_budget_usd),
        });
        self.save()?;
        self.finish()
    }

    pub fn resume(&mut self, week: &str, dry: bool) -> Result<Option<String>, String> {
        if let Some(state) = &self.journal {
            if state.tag_pushed {
                let version = state
                    .version
                    .as_deref()
                    .ok_or("completed publish has no version")?;
                if !dry {
                    self.refresh_local();
                }
                return Ok(Some(format!(
                    "Already published v{version}. New evidence waits for the next retro."
                )));
            }
            return if dry {
                Ok(Some("Dry run. A weekly publish is pending.".into()))
            } else {
                Ok(Some(format!(
                    "Published {} after resuming the weekly retro.",
                    self.finish()?
                )))
            };
        }
        // The merged weekly commit is also a cross-check if local state was lost.
        let subject = format!("{RETRO_TITLE}{week}");
        let titles = git_at(
            &self.path,
            &[
                "log",
                "--first-parent",
                "--fixed-strings",
                &format!("--grep={subject}"),
                "--format=%s",
                &self.base,
            ],
        )?;
        if titles.lines().any(|title| title == subject) {
            return Err(format!(
                "{subject} already merged. The local publish record is missing."
            ));
        }
        Ok(None)
    }

    pub fn baseline_budget(&self) -> Option<f64> {
        self.journal.as_ref()?.baseline_budget_usd
    }

    pub fn claim_baseline(&mut self) -> Result<Option<f64>, String> {
        let Some(state) = self.journal.as_mut().filter(|state| state.tag_pushed) else {
            return Ok(None);
        };
        let budget = state.baseline_budget_usd.take();
        if budget.is_some() {
            // Persist the claim before making billable calls, including on recovery.
            self.save()?;
        }
        Ok(budget)
    }

    pub fn checkout_release(&self) -> Result<(), String> {
        let version = self
            .state()?
            .version
            .as_deref()
            .ok_or("published release has no version")?;
        let commit = revision(&self.path, &format!("refs/tags/v{version}^{{commit}}"))?;
        git_at(&self.path, &["checkout", "--detach", &commit])?;
        Ok(())
    }

    fn state(&self) -> Result<&PublishState, String> {
        self.journal
            .as_ref()
            .ok_or_else(|| "missing weekly publish state".into())
    }

    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string(self.state()?)
            .map_err(|error| format!("cannot encode publish state: {error}"))?;
        private_write(self.journal_path()?, &json)
    }

    fn journal_path(&self) -> Result<&Path, String> {
        self.journal_path
            .as_deref()
            .ok_or_else(|| "missing weekly publish record path".into())
    }

    fn finish(&mut self) -> Result<String, String> {
        if let Some(contents) = &self.state()?.private_ledger {
            private_write(
                &self.journal_path()?.with_file_name(PRIVATE_LEDGER),
                contents,
            )?;
            self.journal
                .as_mut()
                .ok_or("missing publish state")?
                .private_ledger = None;
            self.save()?;
        }
        let retro = self.merge(Stage::Retro)?;
        if self.state()?.release.is_none() {
            self.prepare_release(&retro)
                .map_err(|error| format!("Retro merged at {retro}. Release failed: {error}"))?;
        }
        let merged = self.merge(Stage::Release)?;
        let state = self.state()?;
        let version = state
            .version
            .clone()
            .ok_or("pending release has no version")?;
        let pending = PendingTag {
            version,
            merged,
            highlights: state.highlights.clone(),
        };
        pending.validate(&self.path)?;
        self.save()?;
        pending.push(&self.path).map_err(|error| {
            format!(
                "Release PR merged at {}. Tag v{} remains pending: {error}",
                pending.merged, pending.version
            )
        })?;
        self.journal
            .as_mut()
            .ok_or("missing publish state")?
            .tag_pushed = true;
        self.save()?;
        self.refresh_local();
        Ok(format!("v{}", pending.version))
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

    fn merge(&mut self, stage: Stage) -> Result<String, String> {
        let pull = self.state()?.pull(stage)?.clone();
        let pr = self.pull_request(stage, &pull)?;
        if pr.state == "OPEN" {
            if !pr.auto_merge {
                let (tested, base) = self.tested_head(&pr, &pull)?;
                if fetch(&self.path)? != base {
                    return Err(format!("origin/main changed while CI ran for {}", pr.url));
                }
                if matches!(stage, Stage::Retro) {
                    self.deliver_issues()?;
                }
                self.save()?;
                hotfix::enable_auto_merge(&pr.url, &tested)?;
            }
            hotfix::wait_for_merge_with(&pr.url, || self.save())?;
        } else if pr.state != "MERGED" {
            return Err(format!("PR {} is {}", pr.url, pr.state));
        }
        if matches!(stage, Stage::Retro) {
            self.deliver_issues()?;
        }
        let pr = RemotePull::read(&self.path, &self.origin, pr.number, &pull)?;
        let merged = pr
            .merged
            .as_deref()
            .ok_or("GitHub did not return a valid merge commit")?;
        let (tested, base) = self.tested_head(&pr, &pull)?;
        if pr.head != tested {
            return Err(format!("PR {} changed head after merging", pr.url));
        }
        self.verify_merge(&pr.url, merged, &tested, &base)?;
        Ok(merged.into())
    }

    fn deliver_issues(&mut self) -> Result<(), String> {
        for index in 0..self.state()?.issues.len() {
            let issue = &self.state()?.issues[index];
            if issue.url.is_some() {
                continue;
            }
            let url = issue.deliver(&self.path)?;
            self.journal.as_mut().ok_or("missing publish state")?.issues[index].url = Some(url);
            self.save()?;
        }
        Ok(())
    }

    fn tested_head(&self, pr: &RemotePull, pull: &Pull) -> Result<(String, String), String> {
        let head = hotfix::wait_for_retro_checks(&pr.url, || self.save())?;
        if !valid_hash(&head) {
            return Err("GitHub did not return a valid tested PR head".into());
        }
        let base = if head == pull.commit {
            revision(&self.path, &format!("{head}^1"))?
        } else {
            git_at(
                &self.path,
                &[
                    "fetch",
                    "--no-tags",
                    "origin",
                    &format!("refs/pull/{}/head", pr.number),
                ],
            )?;
            if revision(&self.path, "FETCH_HEAD")? != head {
                return Err(format!("PR {} changed head while fetching", pr.url));
            }
            let delta = |commit| {
                git_at(
                    &self.path,
                    &[
                        "diff",
                        "--raw",
                        "--no-abbrev",
                        "--no-renames",
                        "--no-ext-diff",
                        "-z",
                        &format!("{commit}^1"),
                        commit,
                        "--",
                    ],
                )
            };
            let base = revision(&self.path, &format!("{head}^1"))?;
            git_at(
                &self.path,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &format!("{}^1", pull.commit),
                    &base,
                ],
            )?;
            if delta(&head)? != delta(&pull.commit)? {
                return Err(format!(
                    "PR {} rebase changed files from the validated edit",
                    pr.url
                ));
            }
            base
        };
        Ok((head, base))
    }

    fn verify_merge(&self, pr: &str, merged: &str, commit: &str, base: &str) -> Result<(), String> {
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
        Ok(())
    }

    fn pull_request(&mut self, stage: Stage, pull: &Pull) -> Result<RemotePull, String> {
        let number = match pull.number {
            Some(number) => number,
            None => {
                if let Some(number) = find_pull(&self.path, &self.origin, pull)? {
                    number
                } else {
                    self.push_branch(pull)?;
                    self.save()?;
                    let url =
                        hotfix::open_pr(&self.origin, BASE, &pull.branch, &pull.title, &pull.body)?;
                    println!("Opened {url}");
                    url.rsplit('/')
                        .next()
                        .and_then(|n| n.parse().ok())
                        .ok_or("invalid PR number")?
                }
            }
        };
        let remote = RemotePull::read(&self.path, &self.origin, number, pull)?;
        self.journal
            .as_mut()
            .ok_or("missing publish state")?
            .pull_mut(stage)?
            .number = Some(number);
        self.save()?;
        Ok(remote)
    }

    fn push_branch(&self, pull: &Pull) -> Result<(), String> {
        let reference = format!("refs/heads/{}", pull.branch);
        let remote = git_at(&self.path, &["ls-remote", "origin", &reference])?;
        if remote.trim_end() == format!("{}\t{reference}", pull.commit) {
            return Ok(());
        }
        if !remote.is_empty() {
            return Err(format!(
                "origin {} already exists with another commit",
                pull.branch
            ));
        }
        self.save()?;
        git_at(
            &self.path,
            &[
                "push",
                "--no-follow-tags",
                &format!("--force-with-lease={reference}:"),
                "origin",
                &format!("{}:{reference}", pull.commit),
            ],
        )?;
        Ok(())
    }

    fn prepare_release(&mut self, retro: &str) -> Result<(), String> {
        let base = revision(&self.path, REMOTE_BASE)?;
        git_at(&self.path, &["merge-base", "--is-ancestor", retro, &base])?;
        git_at(&self.path, &["switch", "--detach", &base])?;
        check::run(self.path.join(check::RULES).as_os_str())?;
        let (version, manifest, lock) = bump(&self.path)?;
        let tag = format!("v{version}");
        let branch = format!("chore/release-{version}");
        ensure_remote_absent(&self.path, "heads", &branch)?;
        ensure_remote_absent(&self.path, "tags", &tag)?;
        if !git_at(&self.path, &["tag", "--list", &tag])?.is_empty() {
            return Err(format!("local tag {tag} already exists"));
        }
        if open_pull_requests(&self.path, &self.origin)?
            .iter()
            .any(|(_, title)| title.starts_with("chore: release "))
        {
            return Err("an open release PR already exists".into());
        }
        let files = [(MANIFEST, manifest.as_str()), (LOCK, lock.as_str())];
        for (path, contents) in files {
            stage(&self.path, path, contents)?;
        }
        let title = format!("chore: release {version}");
        let commit = self.commit(&title, &files)?;
        if fetch(&self.path)? != base {
            return Err("origin/main changed while preparing the release".into());
        }
        let state = self.journal.as_mut().ok_or("missing publish state")?;
        state.release = Some(Pull::new(
            branch,
            title,
            body(&state.highlights, false),
            commit,
        ));
        state.version = Some(version);
        self.save()
    }

    fn refresh_local(&self) {
        if let Err(error) = self.update_main() {
            eprintln!("Release published. Local checkout update failed: {error}");
        }
    }

    fn update_main(&self) -> Result<(), String> {
        if git_at(self.root, &["branch", "--show-current"])?.trim() == BASE
            && git_at(self.root, &["status", "--porcelain"])?.is_empty()
        {
            hotfix::fast_forward(&mut command("git", self.root), BASE)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Retro,
    Release,
}

#[derive(Serialize, Deserialize, Clone)]
struct Pull {
    branch: String,
    title: String,
    body: String,
    commit: String,
    number: Option<u64>,
}

impl Pull {
    fn new(branch: String, title: String, body: String, commit: String) -> Self {
        Self {
            branch,
            title,
            body,
            commit,
            number: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishState {
    origin: String,
    worktree: Option<String>,
    retro: Pull,
    release: Option<Pull>,
    version: Option<String>,
    highlights: String,
    tag_pushed: bool,
    #[serde(default)]
    issues: Vec<Issue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private_ledger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline_budget_usd: Option<f64>,
}

impl PublishState {
    fn load(path: &Path, origin: &str) -> Result<Option<Self>, String> {
        let saved = optional(path)?;
        if saved.is_empty() {
            return Ok(None);
        }
        let state: Self =
            serde_json::from_str(&saved).map_err(|_| "invalid weekly publish record")?;
        if state.origin != origin {
            return Err("weekly publish record belongs to a different origin".into());
        }
        Ok(Some(state))
    }

    fn clean_interrupted_checkout(
        &self,
        root: &Path,
        state: &Path,
        week: &str,
    ) -> Result<(), String> {
        let prefix = format!("worktree-{week}-");
        let Some(name) = self.worktree.as_deref().filter(|name| {
            name.strip_prefix(&prefix)
                .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
        }) else {
            return Ok(());
        };
        let path = state.join(name);
        if !path.exists() {
            return Ok(());
        }
        remove_worktree(root, &path)?;
        if self.retro.branch == format!("retro/{week}") {
            let branch = git_at(
                root,
                &[
                    "branch",
                    "--list",
                    "--format=%(objectname)",
                    "--",
                    &self.retro.branch,
                ],
            )?;
            if branch.trim() == self.retro.commit {
                git_at(root, &["branch", "-D", "--", &self.retro.branch])?;
            }
        }
        Ok(())
    }

    fn pull(&self, stage: Stage) -> Result<&Pull, String> {
        match stage {
            Stage::Retro => Ok(&self.retro),
            Stage::Release => self
                .release
                .as_ref()
                .ok_or_else(|| "missing release PR state".into()),
        }
    }

    fn pull_mut(&mut self, stage: Stage) -> Result<&mut Pull, String> {
        match stage {
            Stage::Retro => Ok(&mut self.retro),
            Stage::Release => self
                .release
                .as_mut()
                .ok_or_else(|| "missing release PR state".into()),
        }
    }
}

struct RemotePull {
    number: u64,
    url: String,
    state: String,
    head: String,
    merged: Option<String>,
    auto_merge: bool,
}

impl RemotePull {
    fn read(cwd: &Path, origin: &str, number: u64, pull: &Pull) -> Result<Self, String> {
        let output = git::output(
            command("gh", cwd).args([
                "pr",
                "view",
                &number.to_string(),
                "--json",
                "url,state,title,baseRefName,headRefName,headRefOid,mergeCommit,autoMergeRequest",
                "--repo",
                origin,
            ]),
            "gh pr view for publish recovery",
        )?;
        let data: Value = serde_json::from_str(&output).map_err(|_| "invalid PR state JSON")?;
        if data["baseRefName"] != BASE
            || data["headRefName"] != pull.branch
            || data["title"] != pull.title
        {
            return Err(format!(
                "PR {number} does not match the weekly publish record"
            ));
        }
        let value = |field| {
            data[field]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("missing PR {field}"))
        };
        Ok(Self {
            number,
            url: value("url")?,
            state: value("state")?,
            head: value("headRefOid")?,
            merged: data["mergeCommit"]["oid"]
                .as_str()
                .filter(|commit| valid_hash(commit))
                .map(str::to_owned),
            auto_merge: !data["autoMergeRequest"].is_null(),
        })
    }
}

fn find_pull(cwd: &Path, origin: &str, pull: &Pull) -> Result<Option<u64>, String> {
    let output = git::output(
        command("gh", cwd).args([
            "pr",
            "list",
            "--repo",
            origin,
            "--head",
            &pull.branch,
            "--base",
            BASE,
            "--state",
            "all",
            "--limit",
            "100",
            "--json",
            "number,title",
        ]),
        "gh pr list for publish recovery",
    )?;
    let data: Vec<Value> = serde_json::from_str(&output).map_err(|_| "invalid PR list JSON")?;
    match data.as_slice() {
        [] => Ok(None),
        [pr] if pr["title"] == pull.title => pr["number"]
            .as_u64()
            .map(Some)
            .ok_or_else(|| "missing PR number".into()),
        _ => Err(format!(
            "unexpected PRs for {}. Review the weekly publish record.",
            pull.branch
        )),
    }
}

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

fn remove_worktree(root: &Path, worktree: &Path) -> Result<(), String> {
    let path = worktree.to_str().ok_or("invalid retro worktree path")?;
    let worktrees = git_at(root, &["worktree", "list", "--porcelain", "-z"])?;
    if worktrees
        .split('\0')
        .any(|field| field.strip_prefix("worktree ") == Some(path))
    {
        git::output(
            command("git", root)
                .args(["worktree", "remove", "--force", "--"])
                .arg(worktree),
            "git worktree remove for retro",
        )?;
    } else if worktree.exists() {
        fs::remove_dir_all(worktree)
            .map_err(|error| format!("cannot remove partial retro worktree: {error}"))?;
    }
    Ok(())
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

/// Waits up to four minutes for the network, because systemd starts missed timers at boot.
fn fetch_when_online(cwd: &Path) -> Result<String, String> {
    const OFFLINE: [&str; 4] = [
        "Could not resolve host",
        "Temporary failure in name resolution",
        "Network is unreachable",
        "No route to host",
    ];
    for seconds in [1, 2, 4, 8, 15, 30, 60, 60, 60] {
        match fetch(cwd) {
            Err(error) if OFFLINE.iter().any(|reason| error.contains(reason)) => {
                eprintln!("Network is not ready. Retrying in {seconds}s.");
                thread::sleep(Duration::from_secs(seconds));
            }
            result => return result,
        }
    }
    fetch(cwd)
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

#[derive(Serialize, Deserialize)]
pub(super) struct Issue {
    pub hash: String,
    pub repo: String,
    pub title: String,
    pub body: String,
    pub kaizen: bool,
    pub url: Option<String>,
}

impl Issue {
    fn deliver(&self, cwd: &Path) -> Result<String, String> {
        // GitHub can create an issue even if the client loses the response.
        let found = git::output(
            command("gh", cwd).args([
                "issue",
                "list",
                "--repo",
                &self.repo,
                "--state",
                "all",
                "--search",
                &format!("\"{}\" in:title", self.title),
                "--json",
                "title,url",
            ]),
            "find pending retro issue",
        )?;
        let found: Vec<Value> =
            serde_json::from_str(&found).map_err(|_| "invalid retro issue list")?;
        if let Some(issue) = found.iter().find(|issue| issue["title"] == self.title) {
            return self.issue_url(issue["url"].as_str().unwrap_or_default());
        }
        let mut create = command("gh", cwd);
        create.args([
            "issue",
            "create",
            "--repo",
            &self.repo,
            "--title",
            &self.title,
            "--body-file",
            "-",
        ]);
        if self.kaizen {
            create.args(["--label", "ready-for-agent"]);
        }
        let output = git::input(&mut create, "create retro issue", self.body.as_bytes())?;
        git::ensure_success(&create, "create retro issue", &output)?;
        let url = std::str::from_utf8(&output.stdout).map_err(|_| "invalid retro issue URL")?;
        self.issue_url(url.trim())
    }

    fn issue_url(&self, url: &str) -> Result<String, String> {
        let prefix = format!(
            "https://github.com/{}/issues/",
            self.repo.to_ascii_lowercase()
        );
        if url
            .to_ascii_lowercase()
            .strip_prefix(&prefix)
            .and_then(|number| number.parse::<u64>().ok())
            .is_none_or(|number| number == 0)
        {
            return Err("invalid retro issue URL".into());
        }
        Ok(url.into())
    }
}

pub(super) fn issue_receipts(state: &Path) -> Result<BTreeMap<String, String>, String> {
    let entries =
        fs::read_dir(state).map_err(|error| format!("cannot read retro state: {error}"))?;
    let mut receipts = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read retro state entry: {error}"))?;
        if !entry.file_name().to_str().is_some_and(|name| {
            name.starts_with(JOURNAL_PREFIX) && Path::new(name).extension() == Some("json".as_ref())
        }) {
            continue;
        }
        let record = optional(&entry.path())?;
        let record: PublishState =
            serde_json::from_str(&record).map_err(|_| "invalid weekly publish record")?;
        for issue in record.issues {
            if let Some(url) = &issue.url {
                receipts.insert(issue.hash.clone(), issue.issue_url(url)?);
            }
        }
    }
    Ok(receipts)
}
