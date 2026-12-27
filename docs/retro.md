# Retro

Run the retro commands from the kaizen checkout root. Sign in to Claude Code for previews and publishing. Publishing also needs GitHub CLI sign-in and Git push access.

## Daily preview

`kaizen install` enables a persistent systemd user timer for 18:00 local time every day. `kaizen retro --daily` uses the local date for the report and exits quietly on Friday, when the weekly timer is due. It previews against the latest `origin/main`.

The preview runs the retro's evidence and model steps and skips every eval scenario, including the proposal gate and baseline. It never publishes or opens issues. Proposed ledger changes stay in memory. The publish journal, eval history, baseline receipt, and weekly summary stay untouched.

The daily report is saved to `$XDG_STATE_HOME/kaizen/retro-daily-YYYY-MM-DD.md`. The newest seven dated reports are kept. A rerun replaces the report for that date. The default state directory is `~/.local/state/kaizen`. Only failures trigger a desktop notification.

Systemd runs a missed timer at the next boot. The retro then waits up to four minutes for the network and retries a failure notification for one minute. A retro that starts while another is running waits for it to finish.

## Weekly preview and publish

The other persistent timer runs `kaizen retro` at 17:00 local time on Friday. `kaizen retro --dry-run` previews the weekly diff and includes the eval gate results.

The [retro program](../retro/program.md) guides Claude's proposals. Kaizen checks the evidence, judges trials, and renews omitted review dates by three calendar months. The editor gets one chance to correct proposals that fail validation before the eval gate. The gate tests proposals against scenarios tagged with their rule IDs and drops regressions. New and reworded rules can enter trial when they have no tagged scenario or when the $3 retro eval budget stops testing.

In weekly and daily runs, the librarian classifies compactions and failure loops. Kaizen skips the librarian when it has no new events of either type. Session boundaries and hook corrections still contribute to stats. The report counts noise verdicts in the classification totals and keeps model notes for substantive findings and proposals.

A published retro merges through required CI and cuts a minor release. After pushing the tag, retro checks GitHub every 15 seconds for up to 20 minutes for the release, `kaizen-x86_64-unknown-linux-musl`, and its `.sha256` file. It uses the [installer's verification and rollback process](../README.md#installed-binary) for that exact tag. Resuming a publish retries the update. Retro skips replacement only if the owner can execute the installed binary and its checksum and attestation pass.

If the update times out or fails verification, the publish still succeeds and the installed binary stays in place. The local summary at `$XDG_STATE_HOME/kaizen/retro-<week>.md` records the update result, project-specific lessons, upstream changes, and Core rules due for the owner's review.

The weekly retro sends one batch of distinct text prompts from tracked owner sessions to Sonnet. It selects prompts by their original UTC timestamps and uses native message IDs to recognize copied history and exact scrubbed text to recognize repeated submissions in the same week. The dry run previews the classifications. Publishing appends metadata-only `correction` events with `source: "classifier"` to the local event log. Repeating the retro reuses the recorded event identities.

Run `kaizen eval --corrections --runs 2` from the checkout to score the classifier. The command reads `$XDG_STATE_HOME/kaizen/labels/corrections.jsonl`, whose rows have `text` and boolean `correction` fields. It prints precision, recall, and estimated model cost per run and appends aggregate scores to the local `evals.jsonl`. Each of the two latest scores must reach 0.8 precision and 0.8 recall before classifier events contribute to friction or trial verdicts.

Daily and weekly retro classify completed final replies from tracked Claude and Codex owner sessions over the last seven UTC days. Kaizen removes quotes and fenced text, scrubs credentials, and caps each reply at 4 KiB before sending batches to Sonnet. Classifier calls share a $1 limit per scan. Daily and weekly publishing cache both verdicts by turn and classifier version and record each positive once in the local event log. The daily report counts admissions by UTC reply date. Stats report a separate self-mistake count. Mining uses redacted one-line summaries and opaque turn citations.

Run `kaizen eval --self-mistakes --runs 2 --budget-usd 1` to score the built-in synthetic fixture. Each of the two latest scores for the classifier version must reach 90% precision, 80% recall, and zero false positives on the critical bug and test cases before admissions enter trial measurement.

The weekly summary reports signal quality counts. A weekly run that gathers new evidence appends a `signal_quality` event with the ISO week and counts to `$XDG_STATE_HOME/kaizen/events.jsonl`. Dry runs and daily previews show the counts in their terminal output only.

## Trial verdicts

A trial begins when its rule text first reaches the default branch with trial status. Weekly retros report progress and review one due checkpoint at days 14, 28, and 42. A delayed retro uses the latest due checkpoint and its original cutoff. A completed checkpoint is recorded once. A complete tagged eval showing a hard failure can revert a trial at the next retro without waiting for a checkpoint.

- **Kept** promotes the current wording to active. A tagged eval win with no significant production regression is sufficient. A significant production improvement can also keep the trial.
- **Reverted** restores the previous rule or removes a newly added trial. A significant production regression overrides an eval win.
- **Inconclusive** means the available evidence did not support keeping or reverting the trial. A complete, valid eval with no sweep in either direction counts as no difference. It cannot keep or revert a trial on its own.
- **Not measured** (`not_measured`) means at least one window had no matched sessions and no usable eval was available by the checkpoint cutoff.

Weekly and daily summaries report how many current trials have a complete, usable eval for the current and previous wording. They list the IDs without one. Coverage includes wins, hard failures, and comparisons showing no difference, even if the comparison came after the latest checkpoint.

At day 42 both inconclusive and unmeasured trials expire. Kaizen records expiry separately and ends the trial by restoring its previous wording or removing the addition. Expiry carries no finding about effect.

Efficacy asks whether the rule changes the targeted behavior in a controlled A/B eval. A tagged planted check that passes every candidate run and fails every base run, with at least three valid runs per arm and no item regressions, is sufficient evidence for an operational keep of a cheap, reversible rule. A 3/3 versus 0/3 result has a two-sided Fisher p-value of 0.10. It does not establish the effect conclusively. The reverse sweep qualifies as a hard failure. The eval must isolate the tagged rule change, use the same observed model and surrounding configuration on both arms, and match the trial wording and its previous wording.

Effectiveness asks whether the rule helps in production. At each checkpoint Kaizen sends one Sonnet batch per trial with eligible events from both windows and the current rule text. The baseline is the 14 days before the trial started. The after window runs from the start through the checkpoint cutoff. Existing weekly tags remain available for other reports. The denominator counts all matched sessions, including sessions where the rule might never apply. Kaizen also reports the share of matched sessions with any covered friction in each window.

Kaizen compares rates with an exact two-sided Poisson rate-ratio test at alpha 0.05/3 for each of the three looks. Given the total event count, the test uses a binomial distribution for the after count with probability equal to the after share of session exposure. It assumes independent events at a constant rate per unit of exposure within each window. Events can cluster within sessions, so this can make the calculated p-value too optimistic. The session share is descriptive. If there are no comparable sessions, the rate test is unavailable. A qualifying eval can still support a keep if no significant production regression was observed.

## Session and eval evidence

Session hooks locally stamp the harness and version, repository, shared rules commit, and config fingerprint. The fingerprint covers the shared rules, discoverable local skill paths and their `SKILL.md` content, the sampled project instruction files, and memory indexes. When Claude records invoked skill contents in the transcript, the end hook also fingerprints those paths and contents. Claude Code and Codex expose different instruction and memory paths. The hooks sample the files visible at their boundaries. The fingerprint cannot reconstruct server-delivered instructions, plugin context missing from disk, or files loaded on demand outside the sampled paths. [Claude Code instructions and memory](https://code.claude.com/docs/en/memory) · [Codex instructions](https://learn.chatgpt.com/docs/agent-configuration/agents-md) · [Codex skills](https://learn.chatgpt.com/docs/build-skills)

The end hook records the distinct models in the transcript. A config change marks the session mixed. Kaizen excludes mixed sessions, missing stamps, resumed sessions, and sessions that cross a window cutoff. It matches completed sessions on repository, harness and version, model set, observed skill fingerprint when available, and the context fingerprint with the shared rules factored out. Each side must carry the expected shared rules version. When a group has more sessions on one side, Kaizen takes the earliest sessions in that group up to the number available on the other side. It selects sessions without using their friction.

Eval rows record the observed model and configuration fingerprint for each arm. An eval-backed keep becomes stale when the most recently observed model set for its harness changes, when the rule wording changes, or when the evaluated skill files change. A scenario can use optional `skills = ["skill-name"]` tags to scope skill freshness. Kaizen tracks the whole local skill set if no tags are supplied. Stale rules are surfaced in the editor input for reconsideration.

Kaizen keeps the scrubbed lines cited by validated miner findings and their session repository commit in the local `cited-evidence` directory under `$XDG_STATE_HOME/kaizen`. For older unstamped sessions it records the checkout HEAD observed at mining time when available. These files survive the 35-day cleanup of full skeletons. Qualified correction events keep their scrubbed snippets separately under local state so checkpoints can revisit the same evidence.

Weekly publishing saves the latest transcript entry timestamp for each scanned session in the private `retro-read-markers.json` file. The miner still gets the full skeleton for context, and Kaizen keeps findings that cite at least one newer or undated line. Dry runs and daily previews leave the markers untouched.

## Change ledger

`retro/operations.tsv` tracks retro proposals, hotfixes, and manual PRs. Hotfixes record the rule ID as both the target and the signal in the same commit as the rule edit. To record a manual change, run this from the checkout root and include the ledger edit in a topic branch PR.

```sh
kaizen record --pr 123 --signal ci_failed_prs --baseline 18 --target "Reduce CI failures"
```

Use a rule ID, a normalized mined finding key from `retro/ledger.tsv`, or one of the stats keys below. The optional target is a short, redacted description and defaults to the PR number. Use one entry per PR.

- `friction_per_10` and `corrections_per_10` count events per ten sessions.
- `hook_corrections_per_10`, `mined_corrections_per_10`, and `memory_misses_per_10` use the weekly signal quality counts per ten direct session starts.
- `baseline_pass_rate` is a fraction from 0 to 1.
- `baseline_tokens` is the mean weekly benchmark token count per run.
- `ci_failed_prs` counts PRs with failed CI.
- `rework_per_pr` is the mean number of fixup commits per merged PR.

For a stats signal, use the weekly value from before the change as `--baseline`. After seven days from the ledger date, the retro records the latest weekly value as the result. A grade of `met` requires a strict decrease, or a strict increase for pass rate. An equal or worse value is `not_met`. A missing baseline or weekly value leaves the row open as `not_yet_gradable`.

For a rule ID or finding key, the retro looks for recurrence after the ledger entry reaches the default branch. After seven days it grades the change `not_met` if it has observed the signal again, and `met` otherwise.
