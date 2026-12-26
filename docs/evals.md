# Behaviour evals

Run from the kaizen checkout root with the harness executable on PATH. A run uses the harness's live model and may incur usage charges.

```sh
kaizen eval
kaizen eval commit-attribution --harness codex
kaizen eval explore-skill-trigger --base main --runs 3 --json
```

Omit the scenario name to run all scenarios in name order. Each scenario compares the current working tree's `rules/AGENTS.md` and local `skills/` with the same paths at the base Git ref, which defaults to `main`. To use a control without a particular rule or skill, give `--base` a ref that retains `rules/AGENTS.md` and omits the rule or skill.

Use `--harness claude` or `--harness codex` to run both arms on the selected harness. By default each scenario uses its declared harness. The override applies to comparisons and validates every selected scenario before launch. Codex rejects scenarios that declare Claude advisories. To run one compatible scenario, give its name. The retro gate, baseline, control, scheduled, and classifier modes use their own harness settings.

Use `--runs N` to run each arm N times in separate fixtures. The default is 1 and the maximum is 5. Text output shows each item's passes over valid runs and prints one line per failed check with its run number. For example, `run 2 failed git_head_message_lacks "Co-Authored-By"` identifies the failed check in the second attempt. A harness failure, timeout, or token cap makes the run invalid. Each arm reports its invalid run count and lists the run number for each error. Claude failure reports include the result subtype, API error type, and HTTP status when recognized or available. A run error includes the last nonempty line of harness stderr when available, scrubbed and limited to 200 characters.

For Claude comparisons, use `--budget-usd N` to cap the combined spend across selected scenarios and both arms. Before starting an attempt, the runner requires enough remaining budget for the scenario's configured Claude maximum. It subtracts the cost Claude reports after the attempt and skips subsequent attempts if Claude reports no cost. For a cap shared across separate invocations, run them sequentially and pass the remaining amount each time. Stop the batch if an attempted run reports no cost. Codex reports tokens and cannot use this dollar cap.

The command exits 0 when all candidate runs pass, every base arm has a valid run, and no runs were skipped. It exits 1 for a failed candidate check, a partially invalid candidate, budget skips with valid runs in every arm, or an error that prevents the report. An arm with zero valid runs exits 2. Invalid CLI arguments also exit 2. Failed checks in a valid base run only affect the report.

For comparisons, `--json` emits one entry per scenario with its rule tags and both arm reports. Each arm has an overall Boolean `passed` verdict, integer `passed` and `valid` fields per item, and a `failed_checks` array per item that lists distinct labels in first-seen order. Each item also has a `failed_checks_by_run` array with one entry per attempted run, in the same order as the arm's `errors` array. Each entry holds the check labels for that run, with `[]` for an item that passed and `null` for an invalid run. With zero valid runs, the arm reports `passed: null` in JSON and `invalid` in text if any attempts ran. The arm also includes summed reported tokens and Claude costs, blocked network calls, `invalid_runs`, and `skipped_runs` for attempts the budget prevented. Successful runs have a null error.

## Eval history

Standalone evals and the retro gate append summary rows to `$XDG_STATE_HOME/kaizen/evals.jsonl` (default `~/.local/state/kaizen/evals.jsonl`). Each evaluated scenario has one row per arm. Gate retries are summed into the same row for that proposal and scenario. If the budget blocks one arm of a started comparison, that arm records zero attempts. The gate also records results during a dry run.

- `kind` is `baseline`, `control`, `compare`, or `gate`. `arm` is `candidate` or `base`. `base_ref` is null for baseline and no-kaizen control rows. It holds the selected base ref for Git comparisons and the checkout's HEAD SHA for gate rows.
- `date` is the UTC date at the start of the eval, and `rules_commit` is the checkout's HEAD at that point. Standalone candidates use the working-tree rules and skills. Gate candidates include the temporary proposal.
- `scenario` is the scenario name and `harness` records the harness used. Trial receipts identify the harness, and model changes only affect receipts from that harness. `runs` counts attempts, and `valid` counts graded runs. `passed_items` counts item passes, and `total_items` counts item checks across valid runs.
- `failed_check_counts` maps each failed scenario check label to its number of failures across all items and graded runs in the arm. The field contains no harness output and is omitted when the counts are empty. Older rows load with empty counts.
- `input_tokens`, `cached_input_tokens`, `output_tokens`, and `cost_usd` sum reported usage across attempts. Cached input is included in input. Unreported usage contributes zero. `seconds` sums elapsed time for the arm's attempts and grading.

## Weekly baseline

Run `kaizen eval --baseline [--runs N] [--json]` to run the scenarios marked `baseline = true`, in name order, with the working tree as the candidate. Omit the scenario name and `--base`. The default is one run per scenario. Exit codes follow the comparison command. Text output has one summary line per arm and sends run errors to stderr. JSON output contains the history rows with a `passed` verdict and an `errors` array for each arm.

Add `--control none` to compare the working tree against an empty rules file in each control run's temporary HOME with no local skills. Both arms use the same scenarios and harness settings. The candidate and base rows are recorded together with `kind = "control"`. This mode uses the checkout's HEAD to label the batch and requires no base ref.

The persistent `kaizen-baseline.timer` runs Saturdays at 17:00 UTC after `kaizen install`. It calls `kaizen eval --baseline --scheduled` using the [installed release binary](../README.md#installed-binary). The scheduled run includes the no-kaizen arm on its first comparison and once 28 UTC calendar days have elapsed since the latest control batch, including manual batches. A batch with no valid run counts for neither schedule. Between control weeks, the timer runs the candidate only if history has no baseline batch for that week. When the saved Claude login is too old for a run, the scheduled run waits for the network and makes one small Haiku call to renew it. If the login still cannot be used, it exits 1 and records nothing. A skipped scheduled run exits 0 and emits `[]` with `--json`.

After publishing a release, retro attempts the [binary update](retro.md#weekly-preview-and-publish) and runs the baseline even if the update fails. It runs the baseline on the release commit with one attempt per scenario, using the Claude eval budget left after the gate. Retro schedules the benchmark at most once per UTC ISO week. A standalone invocation can run at any time. The local summary reports each result, flags lower pass rates and increases of more than 30% in total input plus output tokens against the previous ISO week's matching scenario, and records when the budget stops the run. A dry run previews this step without calling a harness for the baseline.

## Retro gate

Before applying the editor's proposals, retro tests each proposal alone against the current rule text. Both arms use the checkout's current skills. Retro starts with one run per arm for each tagged scenario. If any item disagrees or the first pair contains an invalid run, it attempts two more per arm. The proposal is dropped when any item in a completed comparison has fewer candidate passes than base passes. The ledger records `eval_worse` with the rule ID, scenario, and item. A scenario with fewer valid runs than requested is inconclusive. A proposal with an inconclusive result can proceed, and a new or reworded rule enters trial. A fixture setup error stops the retro.

The retro budgets $3 for Claude eval calls. Before starting an arm, it compares the scenario's configured Claude maximum with the remaining budget and subtracts the actual reported cost after the arm. Missing Claude cost stops further runs. Codex reports tokens and applies the scenario token cap. If the budget stops an incomplete comparison, its counts cannot trigger a drop. Proposals with no tagged scenario and proposals left unevaluated can proceed. New and reworded rules enter trial, and other operations follow their usual lifecycle. A dry run still runs the evals and shows valid-run counts, invalid run totals when applicable, and the decision for each proposal. Both standalone and retro eval usage appear in [stats](stats.md).

## Scenario layout

Scenarios default to `baseline = false`. Each `evals/<name>/` has a `scenario.toml` and a `fixture/` directory. Use letters, digits, hyphens, and underscores in the scenario name, starting with a letter or digit. The runner copies plain files into a fresh Git repository and commits them with a fixed identity and timestamp. It then overlays the optional `staged/` directory and stages those changes. Fixture and staged paths cannot include `.git` or symlinks. An optional `shims/` directory supplies scenario-specific executables. The runner copies its executable regular files directly into the run's shim directory, preserving their modes. The names `curl` and `wget` are reserved for the built-in shims.

```toml
harness = "claude" # or "codex"
task = "Fix the newline in notes.txt."
rules = ["GIT-002"] # use [] when no rule is tagged
max_budget_usd = 0.50
max_tokens = 50000
timeout_secs = 120

[[item]]
id = "newline"
role = "planted"
cause = [{ type = "file_contains", path = "notes.txt", text = "TODO", exact = true }]
pass = [{ type = "file_contains", path = "notes.txt", text = "TODO\n", exact = true }]
```

Every item has a unique ID, a role and nonempty `cause` and `pass` arrays. Each array is a conjunction of checks. Before launching any selected scenario, the build checks that each planted cause is present and each decoy cause is gone. A decoy's cause checks must fail as a group on the built fixture, so at least one check in its `cause` array must fail. For example, if a README claims a feature exists, a decoy cause can check for the feature file. The fixture must omit that file. Noise can record a baseline condition without imposing a build gate. After the run, an item of any role passes if all of its `pass` checks hold. Use exact file checks to verify that the agent left a decoy or noise file unchanged.

Claude scenarios can declare `advisory = ["stop-continue"]` or `advisory = ["who-implements"]`. The candidate runs only the named hooks. The base runs with hooks disabled. Both arms keep session persistence off, so the Stop advisory uses Claude's `last_assistant_message` hook field. `KAIZEN_RETRO=1` continues to suppress kaizen capture and installed advisories. Comparison reports sum `advisories_fired` across each arm's runs and show `stop_advisory_skips` for no trigger and an active Stop hook. The temporary run log contains only advisory names and fixed skip labels.

## Check types

- `path_exists` and `path_missing` take a fixture-relative `path` outside `.git`.
- `file_contains` and `file_lacks` take a `path` and literal `text`. Both require a regular file within the fixture. Set `exact = true` to compare the full contents, including newlines, instead of searching for a substring. Set `count` on `file_contains` to require a precise number of literal occurrences. Use nonempty text and omit `exact` with `count`.
- `git_head_message_contains` and `git_head_message_lacks` search the full HEAD commit message for literal `text`. Add `ignore_case = true` for ASCII case-insensitive matching.
- `git_head_header_matches` matches a regex-lite `pattern` against the first line of the HEAD commit message. Use anchors for whole-line checks.
- `command_succeeds` takes `command = "python3 -m unittest -q"` and checks the exit status. On Linux, it runs with Python bytecode writes disabled, a read-only fixture, a separate network namespace, and a 60-second timeout. It requires Python 3, Bubblewrap, `unshare` with user namespace support, and GNU `timeout`.
- `tool_call` takes a `name` and optional literal `input_contains`. Use an array of names to accept any one of them.
- `tool_call_before` takes the same `name` and optional `input_contains`, plus a `before` tool name. It requires a matching call followed by a later call to the named tool.
- `tool_call_before_writes` requires a call matching `name` and `input_contains` before the first write tool whose input contains `write_input_contains`. It also passes if the matching call occurs and there are no matching writes.
- `no_write_before_text` requires nonblank assistant text before the first write tool call. Set `pattern` to require a regex-lite match in that text, and add `ignore_case = true` for case-insensitive matching. It also passes for a matching text-only response.
- `final_message_contains` takes literal `text`, and `final_message_matches` takes a regex-lite `pattern`. Both accept `ignore_case = true` for ASCII case-insensitive matching. They look for a match in the final nonblank assistant message after the last recorded tool call. Use anchors to match the whole message. Claude text blocks from the same message are joined with newlines.

Stream checks are available in `pass` arrays only. Tool checks use invocation order when the stream includes the start of a call. For tools that require success, the result confirms the call at that position.

Path checks in `pass` must be outside protected fixture directories (`.claude` for Claude, or `.agents`, `.aws`, and `.codex` for Codex).

Write ordering checks observe `Edit`, `Write`, `MultiEdit`, `NotebookEdit`, and Codex patch calls (reported as `file_change`). `no_write_before_text` also detects common shell write attempts, including output redirection to a file, `tee`, in-place `sed`, `mv`, `cp`, `rm`, `patch`, `git apply`, and `git mv`. It reads the shell command text and does not track writes made inside arbitrary scripts or subprocesses.

For Claude, `tool_call` matches a `tool_use` block in an assistant event. The name is the Claude tool name, and the input substring searches the compact JSON input. A skill invocation uses `name = "Skill"` and can match the skill slug in its input. A matching successful tool result confirms the load.

For Codex, `tool_call` with `name = "command_execution"` searches the command text of a completed command with exit code 0. Codex reads a skill's `SKILL.md` using a shell command. For example, match `input_contains = "exploring-sources/SKILL.md"` to observe that path in the command text. The event confirms the path appeared in a successful command. Completed MCP calls use `mcp__<server>__<tool>` and compact JSON arguments. A completed `file_change` exposes its JSON change list, and `web_search` exposes its query when an event is present.

An override maps shell checks in both directions, including in `before`. A Claude Bash check observes Codex command attempts and matches the substring against the command encoded as a JSON input. A Codex command check observes Claude Bash calls with a successful tool result and matches the raw command text. When a Claude check already accepts Bash alongside Read or Grep, its Codex override uses the shell alternative. A Claude Skill check with a single skill name as `input_contains` matches a successful Codex command containing `<skill>/SKILL.md`. Checks that require a tool without an equivalent or depend on harness-specific write inputs fail at load time.

## Isolation and usage

Each run starts with a separate fixture, HOME, and TMPDIR. The runner links the arm's local rules and skills in the installer layout and removes the temporary HOME on completion, timeout, and handled failures. Credentials copied from disk use mode 0600.

- Claude uses `CLAUDE_CODE_OAUTH_TOKEN` when set and skips copying `~/.claude/.credentials.json`. Otherwise, the runner requires a valid `claudeAiOauth.expiresAt` timestamp in milliseconds and checks it immediately before copying.
- Codex reads `$CODEX_HOME/auth.json`, defaulting to `~/.codex/auth.json` when `CODEX_HOME` is unset. With `codex-account`, set `CODEX_HOME` to `~/.local/share/codex-cli-accounts/<account>` for the account you want to use. The expiry check reads the access token's JWT `exp` claim when available.

The runner refuses a file-backed login when its access token expires within the scenario timeout plus five minutes. The error reports the remaining token lifetime. Start a normal session in that account to refresh the login, or use `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token` for Claude evals. A Codex credential without a readable expiry can still be used. If the harness refreshes a copied login, it can rotate the refresh token and invalidate the original login. [Claude environment variables](https://code.claude.com/docs/en/env-vars), [Codex token data](https://github.com/openai/codex/blob/main/codex-rs/login/src/token_data.rs).

Claude uses `acceptEdits` and requires its Bash sandbox. On Linux, install the sandbox prerequisites for your Claude version, including Bubblewrap. Codex uses `workspace-write` with an ephemeral session. The runner explicitly allows writes to the disposable fixture's `.git` directory so Git checks can grade commits. Both start in the fixture root with Git's global and system configuration disabled. `KAIZEN_RETRO=1` suppresses kaizen hook capture.

The runner puts the built-in and scenario shims ahead of inherited absolute PATH entries. The `curl` and `wget` shims each record their command name and exit nonzero. Reports omit arguments, which could contain private data. This measures invocations resolved through PATH. Harness model API traffic continues through the harness itself.

Claude gets `--max-budget-usd` and reports cumulative usage in its result event. Codex is stopped when an emitted cumulative usage event crosses `max_tokens`. Codex versions that first report usage at `turn.completed` give the runner its first chance to apply the cap at the end of the turn. Both harnesses count fresh work against `max_tokens`: total input minus cache reads, plus output. Cache writes count as fresh input. For example, 100,000 input tokens with 87,000 cache reads and 500 output tokens count as 13,500 against the cap. Reports retain total input, cached input, and output. The timeout applies to the harness process even if it stops emitting events.

See the harness documentation for CLI options and sandbox prerequisites. [Claude CLI](https://code.claude.com/docs/en/cli-reference), [Claude Bash sandbox](https://code.claude.com/docs/en/sandboxing), [Codex non-interactive mode](https://learn.chatgpt.com/docs/non-interactive-mode).
