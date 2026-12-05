use super::{command, optional};
use crate::{git, install};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn changes(cwd: &Path) -> Result<Vec<String>, String> {
    let mut sources = BTreeMap::<(&str, String), Vec<&str>>::new();
    let manifest = optional(&cwd.join(install::MANIFEST))?;
    let notice = optional(&cwd.join("NOTICE"))?;
    for line in manifest
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (repo, pin, path) = install::parse_pin(line).ok_or("invalid upstream skill pin")?;
        sources.entry((repo, pin)).or_default().push(path);
    }
    let mut repo = None;
    let mut pin = None;
    for line in notice.lines() {
        if line.starts_with("## ") {
            (repo, pin) = (None, None);
        } else if let Some(source) = line.strip_prefix("Source: ") {
            repo = Some(
                source
                    .strip_prefix("https://github.com/")
                    .ok_or("expected GitHub source in NOTICE")?,
            );
        } else if let Some(commit) = line.strip_prefix("Upstream commit: ") {
            pin = Some(commit);
        } else if let Some((path, _)) = line
            .strip_prefix("- `")
            .and_then(|line| line.split_once("` →"))
        {
            let (repo, pin) = repo.zip(pin).ok_or("missing source or commit in NOTICE")?;
            let (_, pin, _) = install::parse_pin(&format!("{repo} {pin} {path}"))
                .ok_or("invalid pin in NOTICE")?;
            sources.entry((repo, pin)).or_default().push(path);
        }
    }
    let mut summary = Vec::new();
    for ((repo, pin), paths) in sources {
        let mut counts = vec![0; paths.len()];
        let compare = api(
            cwd,
            &format!("repos/{repo}/compare/{pin}...HEAD?per_page=100"),
        )?;
        for commit in items(&compare, "commits")? {
            let sha = commit["sha"]
                .as_str()
                .filter(|sha| super::evidence::valid_hash(sha))
                .ok_or("invalid upstream commit SHA")?;
            let detail = api(cwd, &format!("repos/{repo}/commits/{sha}?per_page=100"))?;
            let files = items(&detail, "files")?;
            for (path, count) in paths.iter().zip(&mut counts) {
                if files.iter().any(|file| {
                    ["filename", "previous_filename"].iter().any(|field| {
                        file[field].as_str().is_some_and(|file| {
                            file == *path
                                || file
                                    .strip_prefix(path)
                                    .is_some_and(|rest| rest.starts_with('/'))
                        })
                    })
                }) {
                    *count += 1;
                }
            }
        }
        summary.extend(
            paths
                .into_iter()
                .zip(counts)
                .map(|(path, count)| format!("{repo} {path} — changed upstream: {count} commits")),
        );
    }
    Ok(summary)
}

fn api(cwd: &Path, endpoint: &str) -> Result<Value, String> {
    let output = git::output(
        command("gh", cwd).args(["api", "--paginate", "--slurp", endpoint]),
        "gh api for upstream comparison",
    )?;
    serde_json::from_str(&output).map_err(|_| "invalid upstream comparison JSON".into())
}

fn items<'a>(pages: &'a Value, field: &str) -> Result<Vec<&'a Value>, String> {
    let mut items = Vec::new();
    for page in pages
        .as_array()
        .filter(|pages| !pages.is_empty())
        .ok_or("missing upstream pages")?
    {
        items.extend(
            page[field]
                .as_array()
                .ok_or("missing upstream commit or file list")?,
        );
    }
    Ok(items)
}
