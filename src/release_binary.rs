use crate::{git, local::Scratch};
use serde::Deserialize;
use std::env::consts::{ARCH, OS};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const BINARY: &str = ".local/bin/kaizen";
const ASSET: &str = "kaizen-x86_64-unknown-linux-musl";
const WAIT: Duration = Duration::from_mins(20);
const POLL: Duration = Duration::from_secs(15);

pub(crate) fn latest(home: &Path, plan: bool) -> Result<bool, String> {
    let origin = git::run(&["remote", "get-url", "origin"])?;
    let repo = repository(origin.trim_end())?;
    let release = view(repo, None)?;
    if !release.ready() {
        return Err(format!(
            "Release {} needs published {ASSET} and checksum assets",
            release.tag
        ));
    }
    let tag = release.tag;
    let changed = Release { repo, tag: &tag }.install(home, plan)?;
    if changed {
        println!("Install kaizen {tag} from the release at ~/{BINARY}");
    } else {
        println!("kaizen {tag} is current");
    }
    Ok(changed)
}

pub(crate) fn published(origin: &str, tag: &str) -> Result<String, String> {
    let home = installation_home()?;
    let repo = repository(origin)?;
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
    if release.install(&home, false)? {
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

fn repository(origin: &str) -> Result<&str, String> {
    let path = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .into_iter()
    .find_map(|prefix| origin.strip_prefix(prefix))
    .unwrap_or_default()
    .trim_end_matches('/');
    let repo = path.strip_suffix(".git").unwrap_or(path);
    if !git::valid_repo(repo) {
        return Err("Expected origin to point to a GitHub owner/repository".into());
    }
    Ok(repo)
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
    let json = git::output(
        git::gh().args(["release", "view"]).args(tag).args([
            "--repo",
            repo,
            "--json",
            "tagName,isDraft,assets",
        ]),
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

struct Release<'a> {
    repo: &'a str,
    tag: &'a str,
}

impl Release<'_> {
    fn download(&self, asset: &str, output: &Path) -> Result<String, String> {
        git::output(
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
            &format!("gh release download {} {asset}", self.tag),
        )
    }

    fn install(&self, home: &Path, plan: bool) -> Result<bool, String> {
        let target = home.join(BINARY);
        let regular = match target.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => false,
            Ok(meta) if meta.is_file() => true,
            Ok(_) => {
                return Err(format!(
                    "{} is not a regular file or link",
                    target.display()
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(format!("{}: {error}", target.display())),
        };
        if plan && !regular {
            return Ok(true);
        }
        let checksum = self.download(&format!("{ASSET}.sha256"), Path::new("-"))?;
        let expected =
            digest(&checksum).ok_or_else(|| format!("Invalid SHA-256 for {}", self.tag))?;
        if regular && matches_digest(&target, expected)? {
            return Ok(false);
        }
        if plan {
            return Ok(true);
        }
        let dir = target.parent().ok_or("Missing kaizen binary directory")?;
        let context = |error| format!("Installing {} at {}: {error}", self.tag, target.display());
        fs::create_dir_all(dir).map_err(context)?;
        let stage = Scratch::new(dir).map_err(context)?;
        let binary = stage.0.join(ASSET);
        self.download(ASSET, &binary)?;
        if !binary.symlink_metadata().map_err(context)?.is_file() {
            return Err(format!("Expected a regular file for {ASSET}"));
        }
        self.verify(&binary, expected)?;
        if regular {
            // Keep the live path in place until the final atomic rename.
            let backup = stage.0.join("previous");
            fs::hard_link(&target, &backup)
                .and_then(|()| fs::rename(backup, target.with_extension("previous")))
                .map_err(|error| format!("Cannot save kaizen.previous: {error}"))?;
        }
        fs::rename(binary, &target).map_err(context)?;
        Ok(true)
    }

    fn verify(&self, binary: &Path, expected: &str) -> Result<(), String> {
        let Self { repo, tag } = self;
        if !matches_digest(binary, expected)? {
            return Err(format!("SHA-256 mismatch for {ASSET} from {tag}"));
        }
        git::output(
            git::gh().args(["attestation", "verify"]).arg(binary).args([
                "--repo",
                repo,
                "--signer-workflow",
                &format!("{repo}/.github/workflows/release.yml"),
                "--source-ref",
                &format!("refs/tags/{tag}"),
            ]),
            &format!("gh attestation verify {tag}"),
        )?;
        let chmod = |mode| {
            fs::set_permissions(binary, fs::Permissions::from_mode(mode))
                .map_err(|error| format!("Cannot set permissions on {}: {error}", binary.display()))
        };
        chmod(0o700)?;
        let output = git::output(
            Command::new(binary).arg("--version"),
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
    let output = git::output(Command::new("sha256sum").arg(file), "sha256sum")?;
    let actual = digest(&output).ok_or("Invalid sha256sum output")?;
    Ok(actual.eq_ignore_ascii_case(expected))
}

#[cfg(test)]
mod tests {
    use super::*;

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
