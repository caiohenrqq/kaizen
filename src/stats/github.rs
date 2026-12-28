use super::{GitHub, Report, ratio};
use crate::{date, git, local};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

const QUERY: &str = "
query($owner: String!, $name: String!, $since: GitTimestamp!, $prs: Boolean!,
      $history: Boolean!, $prCursor: String, $historyCursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(first: 25, after: $prCursor, states: [MERGED, CLOSED],
        orderBy: {field: UPDATED_AT, direction: DESC}) @include(if: $prs) {
      pageInfo { hasNextPage endCursor }
      nodes {
        id title headRefName updatedAt mergedAt closedAt
        commits(first: 25) {
          pageInfo { hasNextPage endCursor }
          nodes { commit { messageHeadline ...Checks } }
        }
        timelineItems(first: 10, itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT]) {
          pageInfo { hasNextPage endCursor }
          nodes { ... on HeadRefForcePushedEvent { beforeCommit { ...Checks } } }
        }
      }
    }
    defaultBranchRef @include(if: $history) {
      target { ... on Commit {
        history(first: 100, since: $since, after: $historyCursor) {
          pageInfo { hasNextPage endCursor }
          nodes { committedDate messageHeadline }
        }
      } }
    }
  }
}";

const CHECKS: &str = "
fragment Checks on Commit {
  id
  status { state }
  checkSuites(first: 10) {
    pageInfo { hasNextPage endCursor }
    nodes { ...FailedSuite }
  }
}";

const FAILED_SUITE: &str = "
fragment FailedSuite on CheckSuite {
  conclusion
  checkRuns(first: 1, filterBy: {
      checkType: ALL, conclusions: [FAILURE, TIMED_OUT] }) {
    nodes { conclusion }
  }
}";

const MORE_COMMITS: &str = "
query($id: ID!, $cursor: String!) {
  node(id: $id) { ... on PullRequest {
    commits(first: 100, after: $cursor) {
      pageInfo { hasNextPage endCursor }
      nodes { commit { messageHeadline ...Checks } }
    }
  } }
}";

const MORE_PUSHES: &str = "
query($id: ID!, $cursor: String!) {
  node(id: $id) { ... on PullRequest {
    timelineItems(first: 100, after: $cursor, itemTypes: [HEAD_REF_FORCE_PUSHED_EVENT]) {
      pageInfo { hasNextPage endCursor }
      nodes { ... on HeadRefForcePushedEvent { beforeCommit { ...Checks } } }
    }
  } }
}";

const MORE_SUITES: &str = "
query($id: ID!, $cursor: String!) {
  node(id: $id) { ... on Commit {
    checkSuites(first: 100, after: $cursor) {
      pageInfo { hasNextPage endCursor }
      nodes { ...FailedSuite }
    }
  } }
}";

#[derive(Default)]
pub(super) struct Counts {
    merged_prs: u32,
    closed_unmerged_prs: u32,
    fixup_commits: u32,
    pub(super) ci_failed_prs: u32,
    pub(super) reverts: u32,
}

pub(super) struct PullRequest {
    pub(super) repo: String,
    pub(super) branch: String,
    merged: bool,
    fixes: u32,
    failed: bool,
}

impl Counts {
    pub(super) fn add(&mut self, pr: &PullRequest) {
        self.merged_prs += u32::from(pr.merged);
        self.closed_unmerged_prs += u32::from(!pr.merged);
        self.fixup_commits += pr.fixes;
        self.ci_failed_prs += u32::from(pr.failed);
    }

    pub(super) fn json(&self) -> Value {
        let mut counts = self.pr_json();
        counts["reverts"] = json!(self.reverts);
        counts
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "token rates are floating-point averages"
    )]
    pub(super) fn origin(&self, tokens: local::Tokens) -> Value {
        let mut counts = self.pr_json();
        counts["tokens_per_merged_pr"] = json!({
            "input": ratio(tokens.input as f64, self.merged_prs),
            "output": ratio(tokens.output as f64, self.merged_prs),
        });
        counts
    }

    fn pr_json(&self) -> Value {
        json!({
            "merged_prs": self.merged_prs,
            "closed_unmerged_prs": self.closed_unmerged_prs,
            "fixup_commits": self.fixup_commits,
            "rework_rounds_per_merged_pr": ratio(f64::from(self.fixup_commits), self.merged_prs),
            "ci_failed_prs": self.ci_failed_prs,
        })
    }
}

pub(super) fn collect(
    repos: &BTreeSet<(String, String)>,
    report: &mut Report,
) -> Result<GitHub, String> {
    for (owner, name) in repos {
        collect_repo(report, owner, name)
            .map_err(|error| format!("GitHub {owner}/{name}: {error}"))?;
    }
    Ok(if repos.is_empty() {
        GitHub::Disabled
    } else {
        GitHub::Counted
    })
}

pub(super) fn read_repos(path: &Path) -> Result<BTreeSet<(String, String)>, String> {
    let Some(config) = local::read_config(path)? else {
        eprintln!(
            "Tip: set repos in $XDG_CONFIG_HOME/kaizen/config.toml (default ~/.config/kaizen/config.toml) to include GitHub counts."
        );
        return Ok(BTreeSet::new());
    };
    let Some(repos) = config.get("repos") else {
        return Ok(BTreeSet::new());
    };
    parse_repos(repos).map_err(|error| format!("{}: {error}", path.display()))
}

fn parse_repos(repos: &toml_edit::Item) -> Result<BTreeSet<(String, String)>, &'static str> {
    let repos = repos
        .as_array()
        .ok_or("expected repos = [\"owner/name\", ...]")?;
    repos
        .iter()
        .map(|item| {
            let (owner, name) = item
                .as_str()
                .and_then(|repo| repo.split_once('/'))
                .ok_or("each repos entry must be owner/name")?;
            let valid = |part: &str| {
                !part.is_empty()
                    && !matches!(part, "." | "..")
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            };
            if !valid(owner) || !valid(name) {
                return Err("each repos entry must be owner/name");
            }
            Ok((owner.to_ascii_lowercase(), name.to_ascii_lowercase()))
        })
        .collect()
}

fn collect_repo(report: &mut Report, owner: &str, name: &str) -> Result<(), String> {
    let since = format!(
        "{}T00:00:00Z",
        date::iso_date(report.first.max(date::day_from_millis(0)))
    );
    let mut prs = Page::First;
    let mut history = Page::First;
    let mut seen = BTreeSet::new();
    while prs.active() || history.active() {
        let mut args = vec![
            "-f".into(),
            format!("owner={owner}"),
            "-f".into(),
            format!("name={name}"),
            "-f".into(),
            format!("since={since}"),
        ];
        prs.add_args(&mut args, "prs", "prCursor");
        history.add_args(&mut args, "history", "historyCursor");
        let data = query(&format!("{QUERY}{CHECKS}{FAILED_SUITE}"), &args)?;
        let repo = &data["repository"];
        if !repo.is_object() {
            return Err("missing repository data".into());
        }
        if prs.active() {
            prs = count_prs(report, name, &repo["pullRequests"], &mut seen)?;
        }
        if history.active() {
            history = count_history(
                report,
                repo.get("defaultBranchRef")
                    .ok_or("missing default branch data")?,
            )?;
        }
    }
    Ok(())
}

enum Page {
    First,
    After(String),
    Done,
}

impl Page {
    fn active(&self) -> bool {
        !matches!(self, Self::Done)
    }

    fn add_args(&self, args: &mut Vec<String>, enabled: &str, cursor: &str) {
        args.extend(["-F".into(), format!("{enabled}={}", self.active())]);
        if let Self::After(value) = self {
            args.extend(["-f".into(), format!("{cursor}={value}")]);
        }
    }

    fn next(connection: &Value) -> Result<Self, String> {
        let page = &connection["pageInfo"];
        match page["hasNextPage"].as_bool() {
            Some(false) => Ok(Self::Done),
            Some(true) => Ok(Self::After(field(page, "endCursor")?.into())),
            None => Err("missing GitHub pagination data".into()),
        }
    }
}

fn count_prs(
    report: &mut Report,
    name: &str,
    prs: &Value,
    seen: &mut BTreeSet<String>,
) -> Result<Page, String> {
    for pr in nodes(prs)? {
        if day(pr, "updatedAt")? < report.first {
            return Ok(Page::Done);
        }
        let merged = !pr["mergedAt"].is_null();
        let outcome = day(pr, if merged { "mergedAt" } else { "closedAt" })?;
        if let Some(week) = report.week_mut(outcome)
            && seen.insert(field(pr, "id")?.into())
        {
            let outcome = pull_request(name, pr, merged)?;
            week.github.add(&outcome);
            week.prs.push(outcome);
        }
    }
    Page::next(prs)
}

fn pull_request(name: &str, pr: &Value, merged: bool) -> Result<PullRequest, String> {
    let mut failed = false;
    let mut fixes = 0_u32;
    let mut extra;
    let mut commits = &pr["commits"];
    loop {
        for entry in nodes(commits)? {
            let commit = &entry["commit"];
            if merged && is_fix(field(commit, "messageHeadline")?) {
                fixes += 1;
            }
            failed = failed || ci_failed(commit)?;
        }
        if failed && !merged {
            break;
        }
        let Page::After(cursor) = Page::next(commits)? else {
            break;
        };
        extra = more(
            &format!("{MORE_COMMITS}{CHECKS}{FAILED_SUITE}"),
            field(pr, "id")?,
            &cursor,
        )?;
        commits = &extra["commits"];
    }
    if merged && conventional_type(field(pr, "title")?, "fix") {
        fixes = fixes.saturating_sub(1);
    }
    Ok(PullRequest {
        repo: name.into(),
        branch: field(pr, "headRefName")?.into(),
        merged,
        fixes,
        failed: failed || failed_before_force_push(pr)?,
    })
}

fn failed_before_force_push(pr: &Value) -> Result<bool, String> {
    let mut extra;
    let mut pushes = &pr["timelineItems"];
    loop {
        for push in nodes(pushes)? {
            let before = &push["beforeCommit"];
            if !before.is_null() && ci_failed(before)? {
                return Ok(true);
            }
        }
        let Page::After(cursor) = Page::next(pushes)? else {
            return Ok(false);
        };
        extra = more(
            &format!("{MORE_PUSHES}{CHECKS}{FAILED_SUITE}"),
            field(pr, "id")?,
            &cursor,
        )?;
        pushes = &extra["timelineItems"];
    }
}

fn ci_failed(commit: &Value) -> Result<bool, String> {
    if matches!(
        commit["status"]["state"].as_str(),
        Some("FAILURE" | "ERROR")
    ) {
        return Ok(true);
    }
    let mut extra;
    let mut suites = check_suites(commit)?;
    while !suites.is_null() {
        for suite in nodes(suites)? {
            // A startup failure comes from workflow or Actions policy setup, not the PR's change.
            if matches!(suite["conclusion"].as_str(), Some("FAILURE" | "TIMED_OUT"))
                || suite["checkRuns"]["nodes"]
                    .as_array()
                    .is_some_and(|runs| !runs.is_empty())
            {
                return Ok(true);
            }
        }
        let Page::After(cursor) = Page::next(suites)? else {
            break;
        };
        extra = more(
            &format!("{MORE_SUITES}{FAILED_SUITE}"),
            field(commit, "id")?,
            &cursor,
        )?;
        suites = check_suites(&extra)?;
    }
    Ok(false)
}

fn check_suites(commit: &Value) -> Result<&Value, String> {
    commit
        .get("checkSuites")
        .ok_or_else(|| "missing GitHub check suites".into())
}

fn count_history(report: &mut Report, branch: &Value) -> Result<Page, String> {
    if branch.is_null() {
        return Ok(Page::Done);
    }
    let commits = &branch["target"]["history"];
    for commit in nodes(commits)? {
        let subject = field(commit, "messageHeadline")?;
        if (subject.starts_with("Revert ") || conventional_type(subject, "revert"))
            && let Some(week) = report.week_mut(day(commit, "committedDate")?)
        {
            week.github.reverts += 1;
        }
    }
    Page::next(commits)
}

fn is_fix(subject: &str) -> bool {
    subject.starts_with("fixup! ") || conventional_type(subject, "fix")
}

fn conventional_type(subject: &str, kind: &str) -> bool {
    let Some((prefix, _)) = subject.split_once(':') else {
        return false;
    };
    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    prefix == kind
        || prefix
            .strip_prefix(kind)
            .is_some_and(|scope| scope.starts_with('(') && scope.ends_with(')'))
}

fn more(document: &str, id: &str, cursor: &str) -> Result<Value, String> {
    let mut data = query(
        document,
        &[
            "-f".into(),
            format!("id={id}"),
            "-f".into(),
            format!("cursor={cursor}"),
        ],
    )?;
    Ok(data["node"].take())
}

fn query(document: &str, args: &[String]) -> Result<Value, String> {
    let response = git::output(
        git::gh()
            .args(["api", "graphql", "-f"])
            .arg(format!("query={document}"))
            .args(args),
        "gh api graphql",
    )?;
    let mut response: Value =
        serde_json::from_str(&response).map_err(|error| format!("invalid GitHub JSON: {error}"))?;
    if response["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(format!("GitHub GraphQL errors: {}", response["errors"]));
    }
    Ok(response["data"].take())
}

fn nodes(connection: &Value) -> Result<&[Value], String> {
    connection["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "missing GitHub nodes".into())
}

fn field<'a>(object: &'a Value, key: &str) -> Result<&'a str, String> {
    object[key]
        .as_str()
        .ok_or_else(|| format!("missing GitHub {key}"))
}

fn day(object: &Value, key: &str) -> Result<u64, String> {
    field(object, key)?
        .split_once('T')
        .and_then(|(day, _)| date::parse_day(day))
        .ok_or_else(|| format!("invalid GitHub {key} timestamp"))
}

#[cfg(test)]
mod tests {
    use super::{ci_failed, pull_request};
    use serde_json::{Value, json};

    fn fix_pr_rework(subjects: &[&str]) -> u32 {
        let commits: Vec<_> = subjects
            .iter()
            .map(|subject| json!({"commit": {"messageHeadline": subject, "checkSuites": null}}))
            .collect();
        let page = |nodes: Vec<Value>| json!({"pageInfo": {"hasNextPage": false}, "nodes": nodes});
        let pr = json!({
            "title": "fix(cli)!: repair sample",
            "headRefName": "fix/sample",
            "commits": page(commits),
            "timelineItems": page(vec![]),
        });
        pull_request("sample", &pr, true).unwrap().fixes
    }

    #[test]
    fn fix_pr_with_one_fix_commit_has_no_rework() {
        assert_eq!(fix_pr_rework(&["fix: repair sample"]), 0);
    }

    #[test]
    fn fix_pr_with_fixup_counts_one_rework_round() {
        assert_eq!(
            fix_pr_rework(&["fix: repair sample", "fixup! fix: repair sample"]),
            1
        );
    }

    #[test]
    fn fix_pr_rework_has_a_zero_floor() {
        assert_eq!(fix_pr_rework(&["repair sample"]), 0);
    }

    #[test]
    fn startup_failures_are_not_ci_failures() {
        let commit = |conclusion: &str| {
            json!({"checkSuites": {"pageInfo": {"hasNextPage": false}, "nodes": [
                {"conclusion": conclusion, "checkRuns": {"nodes": []}},
            ]}})
        };
        assert!(!ci_failed(&commit("STARTUP_FAILURE")).unwrap());
        assert!(ci_failed(&commit("TIMED_OUT")).unwrap());
    }
}
