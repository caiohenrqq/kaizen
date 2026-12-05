# Weekly stats

Run `kaizen stats [--weeks N] [--json]` to count friction without model calls. The default covers the current ISO week and the three preceding weeks. Weeks start Monday at midnight UTC and appear oldest first, including empty weeks.

The local table shows session starts and each signal's count and rate per 10 sessions. Breakdowns use the session starts in each harness or repository group as their denominator. Linked worktrees use the repository name from the parent of their shared Git directory. Bare repositories use their directory name with any trailing `.git` removed. Friction per 10 sessions uses corrections, failure loops, CI-failed PRs and reverts.

Codex sessions launched from Claude Code appear as `codex-delegated`. The hook marks their session start, compaction and session end events with `"delegated": true` and skips their agent-written prompts. The `all` row and its rates use local counts from direct sessions. Repository breakdowns include both direct and delegated sessions. Older event lines without the flag count as direct sessions.

The Votes section shows up and down counts by rule for each week with owner votes. Each vote is a separate local event with `signal: "vote"`, a `rule_id`, and a `value` of `1` or `-1`. Votes have no snippets and count only toward vote totals.

For GitHub counts, sign in with `gh` and set `repos = ["owner/name", ...]` in your local `$XDG_CONFIG_HOME/kaizen/config.toml` (default `~/.config/kaizen/config.toml`). Keep the config outside the checkout. Without the file, stats prints a hint to stderr and reports local friction. An empty array also disables GitHub counts.

PR outcomes go in the week of merge or closure. The rework proxy counts Conventional `fix` commits (including scoped and breaking variants) and Git `fixup!` commits on each merged PR. For a PR with a Conventional `fix` title, subtract one for the original fix, with a minimum of zero. Commit subjects make the proxy cheap to compute alongside CI data, though it can miss follow-up changes with other subjects. CI counts a PR once if a PR commit or a head from its force-push history has a failed or errored status, a failed check, a startup failure or a timeout. This includes failed check runs GitHub retains after a rerun. Default-branch commits with Git's `Revert ` prefix or the Conventional Commit type `revert` count in their UTC committer week. One GraphQL query fetches both PR and default-branch data per repository when they fit on the first page.

## Ledger format

From the kaizen checkout root, stats reads `retro/ledger.tsv` if present. Use UTF-8, one event per row and this tab-separated header.

```text
date	hash	verdict	rule_id	summary
```

Use the event's UTC date (`YYYY-MM-DD`), a stable hash of the event, its verdict, a shared rule ID or an empty field, and a deterministic one-line summary. Keep tabs and newlines out of fields. Stats counts one event per tagged evidence row in that event's week. Trial verdict rows use the retro's UTC date and do not contribute to friction. Retro joins covered rows to the local event log by hash to count only corrections and failure loops. This keeps the original event timestamps available for the two 14-day windows on either side of the merge. The judge scales the baseline count to the number of sessions in the after window and reverts if the increase is at least two. A nonzero net owner vote in that window takes precedence. Kaizen keeps project-specific rows in the local state directory. Write each event once. If the public ledger is absent, stats omits the rule counts.

## JSON schema version 2

`--json` writes one object with integer `schema_version: 2` and an ordered `weeks` array. Version 2 adds the weekly `votes` field. A weekly object has these fields.

| Field | Value |
| --- | --- |
| `week` | ISO week-year and week, such as `2020-W53` |
| `local` | Counts for direct sessions, as shown in the `all` row |
| `by_harness` | Map from harness name to counts object |
| `by_repository` | Map from repository basename to counts object. The empty key represents events outside Git |
| `github` | Object with integer `merged_prs`, `closed_unmerged_prs`, `fixup_commits` (adjusted by the proxy), `ci_failed_prs`, `reverts` and numeric or null `rework_rounds_per_merged_pr`. The object is null when GitHub counts are disabled |
| `rule_counts` | Map from rule ID to integer count. Omitted when the ledger is absent |
| `votes` | Map from rule ID to an object with integer `up` and `down` counts. Empty when the week has no owner votes |
| `friction_per_10_sessions` | Numeric rate or null when there are zero session starts. Uses the local components when GitHub counts are disabled |

Each counts object has integer `sessions`, `corrections`, `failure_loops` and `compactions`. Its `per_10_sessions` object has `corrections`, `failure_loops` and `compactions` as numbers, or null for each rate when the group has zero sessions. GitHub's rework rate is null when the week has zero merged PRs. JSON rates retain full precision, and the table rounds rates to one decimal place.
