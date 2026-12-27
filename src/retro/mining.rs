use super::{
    command,
    evidence::{self, Evidence},
    model::{self, Finding, FindingKind},
    private_write,
    rules::Rules,
};
use crate::{
    date,
    hook::Harness,
    local,
    stats::SignalQuality,
    transcript::{self, Skeleton},
};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

const BATCH_BYTES: usize = 150_000;
const RETENTION: Duration = Duration::from_hours(35 * 24);
const READ_MARKERS: &str = "retro-read-markers.json";

pub(super) type ReadMarkers = BTreeMap<String, u64>;

fn load_markers(path: &Path) -> Result<ReadMarkers, String> {
    let error =
        |detail: &dyn std::fmt::Display| format!("cannot read {}: {detail}", path.display());
    match fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents).map_err(|cause| error(&cause)),
        Err(cause) if cause.kind() == ErrorKind::NotFound => Ok(ReadMarkers::new()),
        Err(cause) => Err(error(&cause)),
    }
}

pub(super) fn save_markers(state: &Path, updates: &ReadMarkers) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let path = state.join(READ_MARKERS);
    let mut markers = load_markers(&path)?;
    for (session, stamp) in updates {
        let marker = markers.entry(session.clone()).or_insert(*stamp);
        *marker = (*marker).max(*stamp);
    }
    let contents = serde_json::to_string(&markers)
        .map_err(|error| format!("cannot encode {}: {error}", path.display()))?;
    private_write(&path, &contents).map_err(|error| format!("{}: {error}", path.display()))
}

pub(super) fn prune(state: &Path) -> Result<(), String> {
    let files = match fs::read_dir(state.join("skeletons")) {
        Ok(files) => files,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot list skeletons: {error}")),
    };
    let cutoff = SystemTime::now() - RETENTION;
    for file in files {
        let file =
            file.map_err(|error| format!("cannot read skeleton directory entry: {error}"))?;
        let path = file.path();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "txt" | "tmp"))
        {
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("cannot stat skeleton: {error}"))?;
            if metadata.is_file()
                && metadata
                    .modified()
                    .map_err(|error| format!("cannot read skeleton age: {error}"))?
                    < cutoff
            {
                fs::remove_file(path).map_err(|error| format!("cannot prune skeleton: {error}"))?;
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub(super) struct Combined {
    pub hash: String,
    pub kind: FindingKind,
    pub summary: String,
    pub rule_id: Option<String>,
    pub sessions: usize,
    pub tool_calls: u64,
    pub tokens: u64,
    pub signal: String,
    #[serde(skip)]
    pub keys: BTreeMap<String, u64>,
}

struct Source {
    skeleton: Skeleton,
    checkout: Option<PathBuf>,
}

pub(super) struct Mined {
    pub findings: Vec<Combined>,
    pub quality: SignalQuality,
    pub read_markers: ReadMarkers,
}

pub(super) fn mine(
    cwd: &Path,
    state: &Path,
    program: &str,
    rules: &Rules,
    evidence: &mut Evidence,
    seen: &BTreeSet<&str>,
) -> Result<Mined, String> {
    let previous_markers = load_markers(&state.join(READ_MARKERS))?;
    let mut read_markers = ReadMarkers::new();
    let mut sources = BTreeMap::new();
    let mut findings = Vec::new();
    let dir = state.join("skeletons");
    let mut batch = BTreeMap::new();
    let overhead = program.len() + rules.shared.len() + 80;
    let mut bytes = overhead;
    let mut checkouts = BTreeMap::new();
    let mut prompts = transcript::PromptDedup::default();
    let mut sessions: Vec<_> = evidence.transcripts.iter().collect();
    sessions.sort_by_key(|(_, session)| session.timestamp);
    for (key, session) in sessions {
        let path = match session.harness {
            Harness::Claude => transcript::claude_transcript(&session.id),
            Harness::Codex => transcript::codex_rollout(&session.id, session.ended),
        };
        let Some(path) = path else { continue };
        let skeleton = match Skeleton::read(&path, session.harness, &mut prompts) {
            Ok(skeleton) => skeleton,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot read session transcript: {error}")),
        };
        if let Some(stamp) = skeleton.newest_timestamp()
            && previous_markers
                .get(key)
                .is_none_or(|&marker| stamp > marker)
        {
            read_markers.insert(key.clone(), stamp);
        }
        let text = skeleton.render();
        if text.is_empty() {
            continue;
        }
        if sources.is_empty() {
            local::create_state(&dir)
                .map_err(|error| format!("cannot create skeleton directory: {error}"))?;
        }
        private_write(&dir.join(format!("{key}.txt")), &text)?;
        let entry = model::enclosed_json(&json!({"session": key, "skeleton": text}));
        let size = entry.len() + 1;
        if bytes + size > BATCH_BYTES && !batch.is_empty() {
            run_batch(cwd, program, &rules.shared, &mut batch, &mut findings)?;
            bytes = overhead;
        }
        bytes += size;
        batch.insert(key.as_str(), entry);
        let checkout = session.cwd.as_deref().and_then(|path| {
            checkouts
                .entry(path)
                .or_insert_with(|| checkout(path))
                .clone()
        });
        sources.insert(key.clone(), Source { skeleton, checkout });
    }
    if !batch.is_empty() {
        run_batch(cwd, program, &rules.shared, &mut batch, &mut findings)?;
    }
    for source in sources.values() {
        for line in source.skeleton.text_lines() {
            evidence.protect_text(line);
        }
    }
    let known_rules: BTreeSet<_> = rules.ids().collect();
    let mut valid = Vec::new();
    for item in findings {
        let source = &sources[&item.session];
        let marker = previous_markers.get(&item.session).copied();
        let correction = item.kind == FindingKind::Correction;
        let Some(cost) = source.skeleton.cost(item.lines, correction, marker) else {
            continue;
        };
        if evidence.public_text(&item.summary, 120)
            && item
                .rule_id
                .as_deref()
                .is_none_or(|id| known_rules.contains(id))
            && item
                .path
                .as_deref()
                .is_none_or(|path| live_path(source.checkout.as_deref(), Path::new(path)))
        {
            valid.push((item, cost));
        }
    }
    valid.sort_unstable_by(|(left, _), (right, _)| {
        keys(left)
            .cmp(&keys(right))
            .then_with(|| right.memory_miss.cmp(&left.memory_miss))
    });
    valid.dedup_by(|(left, _), (right, _)| keys(left) == keys(right));
    retain_citations(state, &valid, &sources, evidence)?;
    Ok(Mined {
        findings: combine(cwd, &candidates(&valid, evidence, &sources), seen)?,
        quality: signal_quality(&valid, evidence),
        read_markers,
    })
}

fn candidates<'a>(
    valid: &'a [(Finding, (u64, u64))],
    evidence: &'a Evidence,
    sources: &BTreeMap<String, Source>,
) -> Vec<Candidate<'a>> {
    let admissions: Vec<_> = evidence
        .admissions
        .iter()
        .filter(|item| evidence.public_text(&item.summary, 120))
        .collect();
    let mut candidates: Vec<_> = valid
        .iter()
        .filter(|(item, _)| {
            !admissions.iter().any(|admission| {
                if admission.session != item.session {
                    return false;
                }
                summary_key(&admission.summary) == summary_key(&item.summary)
                    || item.kind == FindingKind::Mistake
                        && sources.get(&item.session).is_some_and(|source| {
                            let session = &evidence.transcripts[&item.session];
                            source.skeleton.turn_contains(
                                session.harness,
                                &session.id,
                                &admission.turn,
                                item.lines,
                            )
                        })
            })
        })
        .map(|(item, cost)| Candidate {
            citation: Citation::Skeleton(keys(item)),
            summary: &item.summary,
            session: &item.session,
            rule_id: item.rule_id.as_deref(),
            timestamp: evidence.transcripts[&item.session].timestamp,
            kind: item.kind,
            cost: *cost,
        })
        .collect();
    candidates.extend(admissions.into_iter().map(|item| Candidate {
        citation: Citation::Turn(&item.turn),
        summary: &item.summary,
        session: &item.session,
        rule_id: None,
        timestamp: item.timestamp,
        kind: FindingKind::Mistake,
        cost: (0, 0),
    }));
    candidates
}

fn retain_citations(
    state: &Path,
    valid: &[(Finding, (u64, u64))],
    sources: &BTreeMap<String, Source>,
    evidence: &Evidence,
) -> Result<(), String> {
    if valid.is_empty() {
        return Ok(());
    }
    let dir = state.join("cited-evidence");
    local::create_state(&dir)
        .map_err(|error| format!("cannot create citation directory: {error}"))?;
    for (item, _) in valid {
        let session = &evidence.transcripts[&item.session];
        let source = &sources[&item.session];
        let [first, last] = item.lines;
        let path = dir.join(format!("{}-{first}-{last}.json", item.session));
        if !path.is_file() {
            let head_at_mining = session
                .repo_commit
                .is_none()
                .then(|| {
                    source.checkout.as_deref().and_then(|root| {
                        super::git_at(root, &["rev-parse", "--verify", "HEAD"])
                            .ok()
                            .map(|head| head.trim().to_owned())
                    })
                })
                .flatten();
            private_write(
                &path,
                &json!({
                    "repo_commit": session.repo_commit,
                    "head_at_mining": head_at_mining,
                    "lines": item.lines,
                    "slice": source.skeleton.render_range(item.lines),
                })
                .to_string(),
            )?;
        }
    }
    Ok(())
}

fn signal_quality(findings: &[(Finding, (u64, u64))], evidence: &Evidence) -> SignalQuality {
    let mut quality = SignalQuality::default();
    let mut overlap = BTreeSet::new();
    // Count individual findings before grouping lessons or filtering previously seen hashes.
    for (item, _) in findings {
        if date::day_from_millis(evidence.transcripts[&item.session].timestamp)
            < evidence.week_start
        {
            continue;
        }
        quality.memory_misses += u32::from(item.memory_miss);
        if item.kind == FindingKind::Correction {
            quality.mined_corrections += 1;
            if evidence.correction_sessions.contains(&item.session) && overlap.insert(&item.session)
            {
                quality.overlap += 1;
            }
        }
    }
    quality
}

fn run_batch(
    cwd: &Path,
    program: &str,
    rules: &str,
    batch: &mut BTreeMap<&str, String>,
    findings: &mut Vec<Finding>,
) -> Result<(), String> {
    let input = batch
        .values()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(",");
    let returned = model::miner(cwd, program, rules, &input)?;
    findings.extend(
        returned
            .into_iter()
            .filter(|item| batch.contains_key(item.session.as_str())),
    );
    batch.clear();
    Ok(())
}

fn checkout(cwd: &Path) -> Option<PathBuf> {
    let output = command("git", cwd)
        .args(["rev-parse", "--show-toplevel"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        Path::new(std::ffi::OsStr::from_bytes(
            output.stdout.strip_suffix(b"\n")?,
        ))
        .to_owned(),
    )
}

fn live_path(checkout: Option<&Path>, path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        && checkout.is_none_or(|root| root.join(path).is_file())
}

fn representative(parent: &mut [usize], mut index: usize) -> usize {
    while index != parent[index] {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

type SkeletonCitation<'a> = (&'a str, [usize; 2], FindingKind, &'a str, Option<&'a str>);

fn keys(item: &Finding) -> SkeletonCitation<'_> {
    (
        &item.session,
        item.lines,
        item.kind,
        &item.summary,
        item.rule_id.as_deref(),
    )
}

pub(super) fn summary_key(summary: &str) -> String {
    summary
        .to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Serialize)]
#[serde(untagged)]
enum Citation<'a> {
    Skeleton(SkeletonCitation<'a>),
    Turn(&'a str),
}

struct Candidate<'a> {
    citation: Citation<'a>,
    summary: &'a str,
    session: &'a str,
    rule_id: Option<&'a str>,
    timestamp: u64,
    kind: FindingKind,
    cost: (u64, u64),
}

fn combine(
    cwd: &Path,
    valid: &[Candidate<'_>],
    seen: &BTreeSet<&str>,
) -> Result<Vec<Combined>, String> {
    let mut parent: Vec<_> = (0..valid.len()).collect();
    let mut rules = BTreeMap::new();
    let mut summaries = BTreeMap::new();
    for (index, item) in valid.iter().enumerate() {
        let summary = summary_key(item.summary);
        let rule_match = item.rule_id.and_then(|id| rules.insert(id, index));
        for other in [rule_match, summaries.insert(summary, index)]
            .into_iter()
            .flatten()
        {
            let left = representative(&mut parent, other);
            let right = representative(&mut parent, index);
            parent[left.max(right)] = left.min(right);
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, item) in valid.iter().enumerate() {
        groups
            .entry(representative(&mut parent, index))
            .or_default()
            .push(item);
    }
    let mut combined = Vec::new();
    for group in groups.into_values() {
        let mut sessions = BTreeSet::new();
        let (mut tool_calls, mut tokens) = (0_u64, 0_u64);
        let mut kind = FindingKind::Effort;
        let mut rule_id = None;
        let mut keys_seen = BTreeMap::new();
        for item in &group {
            let (tools, count) = item.cost;
            sessions.insert(item.session);
            kind = kind.max(item.kind);
            rule_id = rule_id.or(item.rule_id);
            tool_calls = tool_calls.saturating_add(tools);
            tokens = tokens.saturating_add(count);
            for key in item
                .rule_id
                .into_iter()
                .map(str::to_owned)
                .chain([summary_key(item.summary)])
            {
                let latest = keys_seen.entry(key).or_insert(0);
                *latest = (*latest).max(item.timestamp);
            }
        }
        let citations: Vec<_> = group.iter().map(|item| &item.citation).collect();
        let hash = evidence::hash(cwd, &format!("mined\n{}", json!(citations)))?;
        if !seen.contains(hash.as_str()) {
            combined.push(Combined {
                hash,
                kind,
                summary: group[0].summary.into(),
                rule_id: rule_id.map(str::to_owned),
                sessions: sessions.len(),
                tool_calls,
                tokens,
                signal: summary_key(group[0].summary),
                keys: keys_seen,
            });
        }
    }
    Ok(combined)
}
