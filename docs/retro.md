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

