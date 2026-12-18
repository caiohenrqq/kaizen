use crate::{git, local::Scratch};
use serde::Deserialize;
use std::env::consts::{ARCH, OS};
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const BINARY: &str = ".local/bin/kaizen";
const ASSET: &str = "kaizen-x86_64-unknown-linux-musl";
const WAIT: Duration = Duration::from_mins(20);
const POLL: Duration = Duration::from_secs(15);
const CHECK_SECONDS: u32 = 30;
const TRANSFER_SECONDS: u32 = 120;

pub(crate) fn latest(home: &Path, plan: bool) -> Result<bool, String> {
    let repo = git::package_repository()?;
    let destination = Destination::prepare(home, plan)?;
    let release = view(repo, None)?;
    if !release.ready() {
        return Err(format!(
            "Release {} needs published {ASSET} and checksum assets",
            release.tag
        ));
    }
    let tag = release.tag;
    let changed = Release { repo, tag: &tag }.install(&destination)?;
    if changed {
        println!("Install kaizen {tag} from the release at ~/{BINARY}");
    } else {
        println!("kaizen {tag} is current");
    }
    Ok(changed)
}

pub(crate) fn published(tag: &str) -> Result<String, String> {
    let home = installation_home()?;
    let repo = git::package_repository()?;
    check_tag(tag)?;
    let start = Instant::now();
    wait_for_assets(
        tag,
        || view(repo, Some(tag)),
        || {
            let remaining = WAIT.saturating_sub(start.elapsed());
            if !remaining.is_zero() {
                thread::sleep(POLL.min(remaining));
            }
            start.elapsed() < WAIT
        },
    )?;
    let release = Release { repo, tag };
    if release.install(&Destination::prepare(&home, false)?)? {
        Ok(format!("Installed kaizen {tag} from the release."))
    } else {
        Ok(format!("kaizen {tag} is current."))
    }
}

pub(crate) fn summary(update: Result<String, String>) -> String {
    match update {
        Ok(message) => format!("- {message}"),
        Err(error) => format!(
            "- Installed binary not updated: {}",
            error.lines().next().unwrap_or_default()
        ),
    }
}

pub(crate) fn installation_home() -> Result<PathBuf, String> {
    if (ARCH, OS) != ("x86_64", "linux") {
        return Err(format!("No kaizen release binary for {ARCH}-{OS}"));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "Set HOME to an absolute path before installing kaizen.".into())
}

fn bounded(command: &Command, seconds: u32, label: &str) -> Result<String, String> {
    let mut timeout = Command::new("timeout");
    timeout
        .args(["-s", "KILL"])
        .arg(seconds.to_string())
        .arg(command.get_program())
        .args(command.get_args());
    // Carry the noninteractive environment from git::gh through the wrapper.
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            timeout.env(key, value);
        } else {
            timeout.env_remove(key);
        }
    }
    let output = timeout
        .output()
        .map_err(|error| format!("Cannot run timeout for {label}: {error}"))?;
    if matches!(output.status.code(), Some(124 | 137)) || output.status.signal() == Some(9) {
        return Err(format!("{label} timed out after {seconds} s"));
    }
    git::checked_stdout(command, label, output)
}

pub(crate) fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let mut result = [0; 3];
    for number in &mut result {
        let part = parts.next()?;
        if part.starts_with('+') || (part.starts_with('0') && part.len() > 1) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

#[derive(Deserialize)]
struct ReleaseView {
    #[serde(rename = "tagName")]
    tag: String,
    #[serde(rename = "isDraft")]
    draft: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: Option<String>,
}

impl ReleaseView {
    fn ready(&self) -> bool {
        let uploaded = |name: &str| {
            self.assets.iter().any(|asset| {
                asset.name == name
                    && asset
                        .state
                        .as_deref()
                        .is_none_or(|state| state == "uploaded")
            })
        };
        !self.draft && uploaded(ASSET) && uploaded(&format!("{ASSET}.sha256"))
    }
}

fn view(repo: &str, tag: Option<&str>) -> Result<ReleaseView, String> {
    let json = bounded(
        git::gh().args(["release", "view"]).args(tag).args([
            "--repo",
            repo,
            "--json",
            "tagName,isDraft,assets",
        ]),
        CHECK_SECONDS,
        "gh release view",
    )?;
    let release: ReleaseView = serde_json::from_str(&json)
        .map_err(|error| format!("Invalid gh release view response: {error}"))?;
    check_tag(&release.tag)?;
    Ok(release)
}

fn wait_for_assets(
    tag: &str,
    mut query: impl FnMut() -> Result<ReleaseView, String>,
    mut retry: impl FnMut() -> bool,
) -> Result<(), String> {
    loop {
        match query() {
            Err(error) if error.contains("release not found") => {}
            Err(error) => return Err(error),
            Ok(release) if release.tag != tag => {
                return Err(format!("Expected release {tag}, got {}", release.tag));
            }
            Ok(release) if release.ready() => return Ok(()),
            Ok(_) => {}
        }
        if !retry() {
            return Err(format!(
                "Timed out waiting for release {tag} and both assets"
            ));
        }
    }
}

fn check_tag(tag: &str) -> Result<(), String> {
    tag.strip_prefix('v')
        .and_then(version)
        .ok_or("Expected a release tag vX.Y.Z")?;
    Ok(())
}

struct Destination {
    target: PathBuf,
    // Plans never create a directory or lock file.
    lock: Option<File>,
}

impl Destination {
    fn prepare(home: &Path, plan: bool) -> Result<Self, String> {
        let target = home.join(BINARY);
        let dir = target.parent().ok_or("Missing kaizen binary directory")?;
        let context = |error| format!("{}: {error}", dir.display());
        if !plan {
            DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(dir)
                .map_err(context)?;
        }
        match fs::metadata(dir) {
            Ok(meta) => check_directory(dir, &meta, effective_uid()?)?,
            Err(error) if plan && error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(context(error)),
        }
        let lock = if plan { None } else { Some(install_lock(dir)?) };
        Ok(Self { target, lock })
    }
}

fn effective_uid() -> Result<u32, String> {
    // Linux lists real, effective, saved and filesystem UIDs in that order.
    fs::read_to_string("/proc/self/status")
        .map_err(|error| format!("Cannot read /proc/self/status: {error}"))?
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_whitespace().nth(1))
        .and_then(|uid| uid.parse().ok())
        .ok_or_else(|| "Missing effective user ID in /proc/self/status".into())
}

fn check_directory(dir: &Path, meta: &fs::Metadata, uid: u32) -> Result<(), String> {
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if meta.uid() != uid {
        return Err(format!(
            "{} is not owned by the current user",
            dir.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", dir.display()));
    }
    Ok(())
}

fn install_lock(dir: &Path) -> Result<File, String> {
    let path = dir.join(".kaizen-install.lock");
    let context = |error| format!("Cannot lock {}: {error}", path.display());
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(context(error)),
        _ => {}
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(context)?;
    match lock.try_lock() {
        Ok(()) => return Ok(lock),
        Err(TryLockError::WouldBlock) => eprintln!("Waiting for another kaizen install to finish."),
        Err(TryLockError::Error(error)) => return Err(context(error)),
    }
    lock.lock().map_err(context)?;
    Ok(lock)
}

fn replace(binary: &Path, target: &Path, backup: bool) -> Result<(), String> {
    let staged = binary.with_file_name("previous");
    if backup {
        fs::hard_link(target, &staged)
            .map_err(|error| format!("Cannot stage backup of {}: {error}", target.display()))?;
    }
    // Keep both live paths intact until the verified binary is in place.
    fs::rename(binary, target)
        .map_err(|error| format!("Cannot replace {}: {error}", target.display()))?;
    if backup && let Err(error) = fs::rename(&staged, target.with_extension("previous")) {
        let message = format!("Cannot save kaizen.previous: {error}");
        fs::rename(staged, target).map_err(|restore| {
            format!("{message}. Cannot restore {}: {restore}", target.display())
        })?;
        return Err(message);
    }
    Ok(())
}

struct Release<'a> {
    repo: &'a str,
    tag: &'a str,
}

impl Release<'_> {
    fn download(&self, asset: &str, output: &Path) -> Result<String, String> {
        bounded(
            git::gh()
                .args([
                    "release",
                    "download",
                    self.tag,
                    "--repo",
                    self.repo,
                    "--pattern",
                    asset,
                    "--output",
                ])
                .arg(output),
            TRANSFER_SECONDS,
            &format!("gh release download {} {asset}", self.tag),
        )
    }

    fn install(&self, destination: &Destination) -> Result<bool, String> {
        let target = &destination.target;
        let installed = match target.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => None,
            Ok(meta) if meta.is_file() => Some(meta),
            Ok(_) => {
                return Err(format!(
                    "{} is not a regular file or link",
                    target.display()
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(format!("{}: {error}", target.display())),
        };
        let executable = installed
            .as_ref()
            .is_some_and(|meta| meta.mode() & 0o100 != 0);
        let plan = destination.lock.is_none();
        if plan && !executable {
            return Ok(true);
        }
        let checksum = self.download(&format!("{ASSET}.sha256"), Path::new("-"))?;
        let expected =
            digest(&checksum).ok_or_else(|| format!("Invalid SHA-256 for {}", self.tag))?;
        if executable && matches_digest(target, expected)? {
            self.attest(target)?;
            return Ok(false);
        }
        if plan {
            return Ok(true);
        }
        let dir = target.parent().ok_or("Missing kaizen binary directory")?;
        let context = |error| format!("Installing {} at {}: {error}", self.tag, target.display());
        let stage = Scratch::new(dir).map_err(context)?;
        let binary = stage.0.join(ASSET);
        self.download(ASSET, &binary)?;
        if !binary.symlink_metadata().map_err(context)?.is_file() {
            return Err(format!("Expected a regular file for {ASSET}"));
        }
        self.verify(&binary, expected)?;
        replace(&binary, target, installed.is_some())?;
        Ok(true)
    }

    fn attest(&self, binary: &Path) -> Result<(), String> {
        let Self { repo, tag } = self;
        bounded(
            git::gh().args(["attestation", "verify"]).arg(binary).args([
                "--repo",
                repo,
                "--signer-workflow",
                &format!("{repo}/.github/workflows/release.yml"),
                "--source-ref",
                &format!("refs/tags/{tag}"),
            ]),
            TRANSFER_SECONDS,
            &format!("gh attestation verify {tag}"),
        )
        .map(|_| ())
    }

    fn verify(&self, binary: &Path, expected: &str) -> Result<(), String> {
        let tag = self.tag;
        if !matches_digest(binary, expected)? {
            return Err(format!("SHA-256 mismatch for {ASSET} from {tag}"));
        }
        self.attest(binary)?;
        let chmod = |mode| {
            fs::set_permissions(binary, fs::Permissions::from_mode(mode))
                .map_err(|error| format!("Cannot set permissions on {}: {error}", binary.display()))
        };
        chmod(0o700)?;
        let output = bounded(
            Command::new(binary).arg("--version"),
            CHECK_SECONDS,
            &format!("{tag} --version"),
        )?;
        if output.trim_end() != format!("kaizen {}", &tag[1..]) {
            return Err(format!("kaizen --version does not match {tag}"));
        }
        chmod(0o755)
    }
}

fn digest(line: &str) -> Option<&str> {
    line.split_ascii_whitespace()
        .next()
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn matches_digest(file: &Path, expected: &str) -> Result<bool, String> {
    let output = bounded(
        Command::new("sha256sum").arg(file),
        CHECK_SECONDS,
        &format!("sha256sum {}", file.display()),
    )?;
    let actual = digest(&output).ok_or("Invalid sha256sum output")?;
    Ok(actual.eq_ignore_ascii_case(expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_directory_owned_by_another_user() {
        let dir = Scratch::new(&std::env::temp_dir()).unwrap();
        let meta = dir.0.metadata().unwrap();
        let error = check_directory(&dir.0, &meta, meta.uid() ^ 1).unwrap_err();
        assert!(error.contains(dir.0.to_str().unwrap()));
        assert!(error.contains("not owned by the current user"));
    }

    #[test]
    fn failed_final_rename_keeps_both_installed_and_previous_binaries() {
        let dir = Scratch::new(&std::env::temp_dir()).unwrap();
        let target = dir.0.join("kaizen");
        let previous = target.with_extension("previous");
        fs::write(&target, "installed").unwrap();
        fs::write(&previous, "older").unwrap();
        let stage = Scratch::new(&dir.0).unwrap();
        let error = replace(&stage.0.join("missing"), &target, true).unwrap_err();
        assert!(error.contains("Cannot replace"));
        assert_eq!(fs::read(&target).unwrap(), b"installed");
        assert_eq!(fs::read(previous).unwrap(), b"older");
    }

    fn release(tag: &str, draft: bool, assets: &[&str]) -> ReleaseView {
        ReleaseView {
            tag: tag.to_owned(),
            draft,
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: (*name).to_owned(),
                    state: Some("uploaded".into()),
                })
                .collect(),
        }
    }

    #[test]
    fn waits_for_the_published_tag_and_both_assets() {
        let tag = concat!("v", env!("CARGO_PKG_VERSION"));
        let assets = [ASSET, &format!("{ASSET}.sha256")];
        let mut views = [
            Err("gh release view failed: release not found".into()),
            Ok(release(tag, false, &assets[..1])),
            Ok(release(tag, true, &assets)),
            Ok(release(tag, false, &assets)),
        ]
        .into_iter();
        let mut polls = 0;
        wait_for_assets(
            tag,
            || views.next().unwrap(),
            || {
                polls += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(polls, 3);
    }

    #[test]
    fn times_out_when_the_checksum_never_appears() {
        let tag = concat!("v", env!("CARGO_PKG_VERSION"));
        let mut elapsed = Duration::ZERO;
        let result = wait_for_assets(
            tag,
            || Ok(release(tag, false, &[ASSET])),
            || {
                elapsed += POLL;
                elapsed < WAIT
            },
        );
        assert_eq!(elapsed, Duration::from_mins(20));
        assert_eq!(
            summary(Err(result.unwrap_err())),
            format!(
                "- Installed binary not updated: Timed out waiting for release {tag} and both assets"
            )
        );
    }
}
