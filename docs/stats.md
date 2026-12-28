# Weekly stats

Run `kaizen stats [--weeks N] [--json]` to count friction and token usage without model calls. The default covers the current ISO week and the three preceding weeks. Weeks start Monday at midnight UTC and appear oldest first, including empty weeks.

The local table shows session starts and each signal's count and rate per 10 sessions. Breakdowns use the session starts in each harness or repository group as their denominator. Linked worktrees use the repository name from the parent of their shared Git directory. Bare repositories use their directory name with any trailing `.git` removed. Friction per 10 sessions uses failure loops, CI-failed PRs, and reverts. It also uses classifier corrections after two consecutive local evals reach 0.8 precision and recall. Hook corrections appear in signal quality and the legacy correction count only.

The signal quality row counts direct hook correction events in the UTC week and individual findings from sessions that ended that week. Overlap counts distinct sessions with a correction from both signals. Memory misses count findings where the miner identified a stored fact the agent failed to follow.

Stats uses the last `signal_quality` event in the local event log for each ISO week. These events contribute only to the signal quality row. The session and friction totals use the underlying events.

Codex sessions launched from Claude Code appear as `codex-delegated`. Claude Code sessions launched from Codex appear as `claude-delegated` when their hooks inherit `CODEX_THREAD_ID`. Claude Code launched from another Claude Code process uses the Linux process ancestry to mark the inner session as delegated. Directly nested Claude processes, such as those of a background session, count as one session. A session started with `KAIZEN_DELEGATED=1`, such as an agent in a sibling terminal pane, is also delegated. `KAIZEN_DELEGATED=0` turns off only the process ancestry check. The hook sets `"delegated": true` on captured events from these sessions and skips their agent-written prompts. The `all` row and its rates use local counts from direct sessions. Repository breakdowns include direct and delegated sessions. Older event lines without the flag count as direct sessions.

Token usage appears in the week of the session end, retro model call, or eval arm. A resumed session contributes the increase since its last recorded totals. Claude adds input, cache writes and cache reads to compute total input. It counts each assistant message ID once across the main transcript and subagents. Codex takes the latest cumulative usage from the matching rollout, whose input already includes cached input. The table's Cached column shows cache reads. JSON also includes cache writes and reasoning output. Reasoning output is already part of total output.

The hook records session end even when usage is unavailable. It streams Claude transcripts and skips lines longer than 4 MiB. It reads the last 4 MiB of a Codex rollout. For Codex it looks in the current date and the session ID's creation date when the ID embeds one, including adjacent dates for timezone differences. The table shows a dash for groups without recorded usage. Kaizen's retro calls appear as `claude-retro`. Eval arm usage appears as `claude-eval` or `codex-eval`. Both count toward repository token totals.

The Baseline row uses the candidate rows from the last `baseline` or `control` batch in `evals.jsonl` in each UTC ISO week. It shows passed items divided by item attempts in valid runs, plus mean tokens and mean USD cost per scenario attempt. Total tokens add input and output and include cached input once. A batch stopped by the budget covers the scenarios it attempted. The pass rate is unavailable when every attempt was invalid. Weeks without a batch omit the text row. Compare and gate usage still appears in the eval harness groups. See [the weekly benchmark](evals.md#weekly-baseline).

The Control row shows the date and scenario pass counts for the latest no-kaizen comparison, even if it predates the selected weeks. A scenario passes when every run is valid and every item passes. The row identifies scenarios that had invalid runs in either arm. Input-token overhead is the percentage difference between kaizen input tokens and no-kaizen input tokens, relative to no-kaizen. It uses total input including cached input and is unavailable if any pair has invalid runs or missing input usage.

For GitHub counts, sign in with `gh` and set `repos = ["owner/name", ...]` in your local `$XDG_CONFIG_HOME/kaizen/config.toml` (default `~/.config/kaizen/config.toml`). Keep the config outside the checkout. Without the file, stats prints a hint to stderr and reports local friction. An empty array also disables GitHub counts. If any GitHub request fails, stats warns on stderr, leaves out all GitHub counts and still reports the local ones. A retro stops instead, so it never publishes incomplete counts.

PR outcomes go in the week of merge or closure. The rework proxy counts Conventional `fix` commits (including scoped and breaking variants) and Git `fixup!` commits on each merged PR. For a PR with a Conventional `fix` title, subtract one for the original fix, with a minimum of zero. Commit subjects make the proxy cheap to compute alongside CI data, though it can miss follow-up changes with other subjects. CI counts a PR once if a PR commit or a head from its force-push history has a failed or errored status, a failed check or a timeout. A startup failure comes from workflow or Actions policy setup, so it does not count. This includes failed check runs GitHub retains after a rerun. Default-branch commits with Git's `Revert ` prefix or the Conventional Commit type `revert` count in their UTC committer week. One GraphQL query fetches both PR and default-branch data per repository when they fit on the first page.

## Infinitary usage

Infinitary runs its agents without kaizen's hooks, so their tokens never reach the event log. When `$XDG_CONFIG_HOME/infinitary/firstmate.db` exists, each `kaizen stats` run first copies new usage records from it into `$XDG_STATE_HOME/kaizen/infinitary.jsonl`. This needs SQLite 3.35 or later with JSON support as the `sqlite3` command, and a `timeout` command that takes `-s KILL`, as GNU coreutils does. The stats tests need both. `XDG_CONFIG_HOME` defaults to `~/.config`, so the usual Linux path is `~/.config/infinitary/firstmate.db`. Each read stops after 10 seconds, and stats then reports the records already copied. Reading leaves the rows alone, but SQLite may create or update the `-wal` and `-shm` files beside the database. Infinitary can keep writing during a read. A checkpoint that truncates the write-ahead log cannot finish until the read ends, at most 10 seconds later. Nothing else runs in the background. Retro reports leave this usage out.

Kaizen opens the database read-only and queries only its published `v_usage_v1` and `v_tasks_v1` views. A usage record is one ledger row, which can cover more than one model request. Kaizen keeps each record's ledger ID and time, its role, the task's opaque ID, the repository name, the provider, the model and four token counts. It keeps no titles, keys, account names, prompts or costs. If a view or column is missing, stats prints a warning and reports everything else, including records already copied.

A record belongs to one of three roles. `first_mate` is Infinitary's coordinating conversation, `crew` is work on a task and `other` is usage with no task. Crew records are copied after their task is done or dropped, so an open task is missing until a later run. A record is counted once however often stats runs. A run that overlaps another may leave its new records for the next run to save.

The counts follow the other harnesses. `input` includes cache reads and cache writes, which Infinitary stores separately from its own input count. The view has no reasoning count, so `output` is the only output figure. In JSON, `calls` and `calls_missing_counts` count records: all of them, and those where the provider omitted a count, which adds zero to the total.

### Comparing with CLI sessions

With GitHub counts enabled, stats compares two origins each week. A PR counts as `infinitary` if its repository name and head branch match a task's `repo_name` and `branch` in `v_tasks_v1`. Repository names ignore case and exclude the owner. Branches must match exactly, regardless of prefix or task status. Every other PR in the configured repositories counts as `cli`. Both groups use the same GitHub counting rules. Reverts stay in the weekly total.

Stats reads task branches live on each run and keeps them only in memory. Changes to tasks can affect earlier weeks. If the database is absent or a read fails, stats warns once and omits the split for all weeks. Previously imported usage remains available. Retro skips the split.

Tokens per merged PR measure the whole workflow. For each origin, stats divides the week's input and output separately by the number of PRs that origin merged that week. Input includes cache reads and writes. The table rounds token averages to whole tokens.

- `infinitary` includes all imported usage across `crew`, `first_mate` and `other`.
- `cli` includes only `claude`, `claude-delegated`, `codex` and `codex-delegated`. It excludes eval and retro runs.

Both totals include non-PR work and work outside the configured repositories. Tokens count in the week of recorded use, while merged PRs count in the week they merge. Compare several weeks to reduce the effect of work that crosses a week boundary.

The Infinitary totals are separate from the `all` row, the harness groups and the repository groups. Keep these differences in mind.

- A record counts in the week it was made. A CLI session counts in the week it ended.
- First mate records belong to no task or repository.
- Tokens alone say nothing about the quality of the work. Compare tasks that passed the same checks.
- The ledger misses calls a provider did not report and calls lost in a client crash.
- Only the database on this computer is read. A first mate on another computer keeps its own.

## Ledger format

From the kaizen checkout root, stats reads `retro/ledger.tsv` if present. Use UTF-8, one event per row and this tab-separated header.

```text
date	hash	verdict	rule_id	summary
```

Use the event's UTC date (`YYYY-MM-DD`), a stable hash of the event, its verdict, a shared rule ID or an empty field, and a deterministic one-line summary. Keep tabs and newlines out of fields. Stats counts one event per tagged evidence row in that event's week. Trial verdict and `eval_worse` rows use the retro's UTC date and do not contribute to friction. Retro joins covered rows to the local event log by hash to count failure loops and qualified classifier corrections. This keeps the original event timestamps available for the two 14-day windows on either side of the merge. The judge scales the baseline count to the number of sessions in the after window and reverts if the increase is at least two. Kaizen keeps project-specific rows in the local state directory. Write each event once. If the public ledger is absent, stats omits the rule counts.

## JSON schema version 4

`--json` writes one object with integer `schema_version: 4` and an ordered `weeks` array. When a comparison exists, the top-level `control` object includes its UTC `date`, `kaizen` and `none` objects with integer `passed`, `scenarios`, and `invalid` counts, and a number or null for `input_token_overhead_percent`. A weekly object has these fields.

| Field | Value |
| --- | --- |
| `week` | ISO week-year and week, such as `2020-W53` |
| `local` | Counts for direct sessions, as shown in the `all` row |
| `by_harness` | Map from harness name to counts object |
| `by_repository` | Map from repository basename to counts object. The empty key represents events outside Git |
| `github` | Object with integer `merged_prs`, `closed_unmerged_prs`, `fixup_commits` (adjusted by the proxy), `ci_failed_prs`, `reverts` and numeric or null `rework_rounds_per_merged_pr`. The object is null when GitHub counts are disabled or unavailable |
| `origins` | Objects `infinitary` and `cli`, each with the same fields as `github` except `reverts`, plus `tokens_per_merged_pr` with numeric `input` and `output`. Both values are null when that origin merged zero PRs. Omitted when GitHub counts or the split are disabled or unavailable |
| `rule_counts` | Map from rule ID to integer count. Omitted when the ledger is absent |
| `baseline` | Object with numeric `pass_rate`, `mean_tokens`, and `mean_cost_usd`. The pass rate is a fraction from 0 to 1 or null. Omitted when the week has no batch |
| `signal_quality` | Integer `hook_corrections`, `mined_corrections`, `overlap`, and `memory_misses`, plus `hook_corrections_per_10`, `mined_corrections_per_10`, and `memory_misses_per_10`. Rates use direct session starts and are null with zero starts. Omitted until the weekly retro saves counts |
| `infinitary` | Objects `by_role`, `by_repository` and `by_model`, each mapping a name to integer `calls`, `calls_missing_counts` and `tasks`, plus a `tokens` object without `reasoning_output`. `calls` and `calls_missing_counts` count usage records, not model requests. Omitted when the week has no imported records |
| `friction_per_10_sessions` | Numeric rate or null when there are zero session starts. Uses the local components when GitHub counts are disabled. Null when they are unavailable |

Each counts object has integer `sessions`, `corrections`, `failure_loops` and `compactions`. A counts object with classifier events also has `classifier_corrections`. Its `per_10_sessions` object has `corrections`, `failure_loops` and `compactions` as numbers, or null for each rate when the group has zero sessions. GitHub's rework rate is null when the week has zero merged PRs. JSON rates retain full precision, and the table rounds rates to one decimal place.

A counts object with recorded usage has a `tokens` object with integer `input`, `cached_input`, `cache_creation_input`, `output` and `reasoning_output` fields. The event log uses the same object on `session_end` entries with usage and `session_usage` entries from retro and evals. Eval entries carry `"eval": true` and `"delegated": true`. Usage capture adds no transcript or model response text to the event log.
