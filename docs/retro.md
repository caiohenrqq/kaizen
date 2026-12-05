# Retro

Run the retro commands from the kaizen checkout root. Sign in to Claude Code for previews and publishing. Publishing also needs GitHub CLI sign-in and Git push access.

## Daily preview

`kaizen install` enables a persistent systemd user timer for 18:00 local time every day. `kaizen retro --daily` uses the local date for the report and exits quietly on Friday, when the weekly timer is due. It previews against the latest `origin/main`.

The preview runs the retro's evidence and model steps and skips every eval scenario, including the proposal gate and baseline. It never publishes or opens issues. Proposed ledger changes stay in memory. The publish journal, eval history, baseline receipt, and weekly summary stay untouched.

The daily report is saved to `$XDG_STATE_HOME/kaizen/retro-daily-YYYY-MM-DD.md`. The newest seven dated reports are kept. A rerun replaces the report for that date. The default state directory is `~/.local/state/kaizen`. Only failures trigger a desktop notification.

## Weekly preview and publish

The other persistent timer runs `kaizen retro` at 17:00 local time on Friday. `kaizen retro --dry-run` previews the weekly diff and includes the eval gate results.

The [retro program](../retro/program.md) guides Claude's proposals. Kaizen checks the evidence, judges trials, and renews omitted review dates by three calendar months. The gate tests proposals against scenarios tagged with their rule IDs and drops regressions. New and reworded rules can enter trial when they have no tagged scenario or when the $3 retro eval budget stops testing.

A published retro merges through required CI and cuts a minor release. The local summary at `$XDG_STATE_HOME/kaizen/retro-<week>.md` includes project-specific lessons, upstream changes, and Core rules due for the owner's review.

The weekly summary reports signal quality counts. A weekly run that gathers new evidence appends a `signal_quality` event with the ISO week and counts to `$XDG_STATE_HOME/kaizen/events.jsonl`. Dry runs and daily previews show the counts in their terminal output only.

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
