<div align="center">

# kaizen

**One set of rules for Claude Code and Codex, improved by evidence from everyday work.**

[![ci](https://github.com/caiohenrqq/kaizen/actions/workflows/ci.yml/badge.svg)](https://github.com/caiohenrqq/kaizen/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/caiohenrqq/kaizen?sort=semver)](https://github.com/caiohenrqq/kaizen/releases)
[![license](https://img.shields.io/badge/license-MIT-blue)](#license)

</div>

```console
$ kaizen --version
kaizen 0.1.0

$ kaizen --help
Shared rules for coding agents

Usage: kaizen [OPTIONS] [COMMAND]

Commands:
  check <FILE>                             Validate a shared rules file
  check --core-unchanged <BASE>            Validate rules and compare Core with BASE
  hook <EVENT>                             Capture a local hook signal from stdin
  hotfix --rule <ID> --evidence <SUMMARY>  Submit a rule trial from this checkout
  install [--plan]                         Set up shared rules, skills, and capture hooks
  stats [--weeks N] [--json]               Count weekly friction from local events and GitHub

Options:
  -h, --help     Print help
  -V, --version  Print version
```

## Why

A lesson learned in one project should help in the next one. When agents keep separate copies of their rules, the copies drift and it gets hard to tell which rules still help. Kaizen aims to keep one shared set and use evidence from everyday sessions to decide what to keep, change or retire.

## Why "kaizen"

Kaizen (改善) is Japanese for continuous improvement. The planned Friday retro applies the same idea to agent rules by reviewing the evidence, making a few changes and checking their results the following week.

## Features

- **CLI:** a Rust CLI with `--help` and `--version`, built as a static Linux binary.
- **Shared rules and skills:** links one validated rules file and the checkout's skills into Claude Code and Codex. Preview changes with `install --plan`.
- **Local evidence:** hook capture with secret scrubbing and weekly friction counts.
- **Rule hotfixes:** submit evidence-backed rule changes as trials through pull requests.
- **Friday retro:** reviews results, reverts harmful changes and puts doubtful rules on probation (planned).

## Requirements

- x86-64 Linux for the release binary.
- Git and Rustup to build from source. Rustup reads the pinned Rust toolchain from [`rust-toolchain.toml`](rust-toolchain.toml).

## Quick start

From a clone of this repository, run:

```sh
cargo build --locked
./target/debug/kaizen --version
./target/debug/kaizen --help
./target/debug/kaizen check rules/AGENTS.md
./target/debug/kaizen install --plan
./target/debug/kaizen install
```

Run `kaizen install` from the checkout root. Keep the checkout in place so both agents can follow the links. If a destination already contains a different file or link, kaizen names it and stops. Move it aside before retrying.

The release workflow attaches a `kaizen-x86_64-unknown-linux-musl` binary and its `.sha256` checksum to each versioned release.

## How it works

```text
src/               the CLI
rules/             shared rules and inactive rules on probation
skills/            local skill directories and the pinned upstream manifest
tests/             CLI tests
.githooks/         local commit-message checks
.github/workflows/ CI and tag-triggered releases
```

The CLI reads its version from Cargo. The release workflow builds the same executable for musl and generates the release notes from the merged pull requests.

`kaizen check` validates the shared file's section order, rule metadata, and line and sentence limits. Review-by dates are checked against the current UTC date.

`kaizen install` links `rules/AGENTS.md` into `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md`. It links local skills into `~/.claude/skills` and `~/.agents/skills`. Running it again skips links and upstream skills already installed.

The installer links the running executable at `~/.local/bin/kaizen`. Keep the source binary at its installed path. It adds command hooks to `~/.claude/settings.json` and `~/.codex/hooks.json` and saves a `.kaizen.bak` beside each existing settings file on the first change. With Codex on `PATH`, it queries the CLI for the hook hashes and records trust for the shared home and existing account homes under `$XDG_DATA_HOME/codex-cli-accounts` (default `~/.local/share/codex-cli-accounts`).

Agent settings call `kaizen hook <harness>:<event>`. Each captured signal appends one JSON line to `$XDG_STATE_HOME/kaizen/events.jsonl` (default `~/.local/state/kaizen/events.jsonl`). The timestamp is Unix time in milliseconds, and the repo is the Git toplevel basename or null outside Git. Correction snippets contain at most 200 scrubbed characters. Both harnesses record corrections, compaction, and session boundaries. Claude also records a failure loop when the same Bash command reaches three consecutive failures. A successful Bash command resets the streak. Session end clears it, and a later hook expires abandoned state after 24 hours.

[`skills/upstream.txt`](skills/upstream.txt) starts empty. Each entry names a GitHub repository, a full 40-character commit SHA and a relative skill directory containing `SKILL.md`. The last path component becomes the skill name. Kaizen uses Git to fetch each pinned commit once into `~/.local/share/kaizen/upstream/<owner>/<repo>/<commit>` and links the selected directories into both user skill folders.

### Weekly stats

Run `kaizen stats [--weeks N] [--json]` to count friction without model calls. The default covers the current ISO week and the three preceding weeks. Weeks start Monday at midnight UTC and appear oldest first, including empty weeks.

The local table shows session starts and each signal's count and rate per 10 sessions. Breakdowns use the session starts in each harness or repository group as their denominator. Repository groups use the Git toplevel basename captured by the hook. Friction per 10 sessions uses corrections, failure loops, CI-failed PRs and reverts.

For GitHub counts, sign in with `gh` and set `repos = ["owner/name", ...]` in your local `$XDG_CONFIG_HOME/kaizen/config.toml` (default `~/.config/kaizen/config.toml`). Keep the config outside the checkout. Without the file, stats prints a hint to stderr and reports local friction. An empty array also disables GitHub counts.

PR outcomes go in the week of merge or closure. The rework proxy counts Conventional `fix` commits (including scoped and breaking variants) and Git `fixup!` commits on each merged PR. For a PR with a Conventional `fix` title, subtract one for the original fix, with a minimum of zero. Commit subjects make the proxy cheap to compute alongside CI data, though it can miss follow-up changes with other subjects. CI counts a PR once if a PR commit or a head from its force-push history has a failed or errored status, a failed check, a startup failure or a timeout. This includes failed check runs GitHub retains after a rerun. Default-branch commits with Git's `Revert ` prefix or the Conventional Commit type `revert` count in their UTC committer week. One GraphQL query fetches both PR and default-branch data per repository when they fit on the first page.

#### Ledger format

From the kaizen checkout root, stats reads `retro/ledger.tsv` if present. Use UTF-8, one event per row and this tab-separated header.

```text
date	hash	verdict	rule_id	summary
```

Use the event's UTC date (`YYYY-MM-DD`), a stable hash of the event, its verdict, a shared rule ID or an empty field, and a redacted one-line summary. Keep tabs and newlines out of fields. Stats counts one event per tagged row in that event's week, regardless of verdict. Write each event once. If the ledger is absent, stats omits the rule counts.

#### JSON schema version 1

`--json` writes one object with integer `schema_version: 1` and an ordered `weeks` array. A weekly object has these fields.

| Field | Value |
| --- | --- |
| `week` | ISO week-year and week, such as `2020-W53` |
| `local` | Counts object described below |
| `by_harness` | Map from harness name to counts object |
| `by_repository` | Map from repository basename to counts object. The empty key represents events outside Git |
| `github` | Object with integer `merged_prs`, `closed_unmerged_prs`, `fixup_commits` (adjusted by the proxy), `ci_failed_prs`, `reverts` and numeric or null `rework_rounds_per_merged_pr`. The object is null when GitHub counts are disabled |
| `rule_counts` | Map from rule ID to integer count. Omitted when the ledger is absent |
| `friction_per_10_sessions` | Numeric rate or null when there are zero session starts. Uses the local components when GitHub counts are disabled |

Each counts object has integer `sessions`, `corrections`, `failure_loops` and `compactions`. Its `per_10_sessions` object has `corrections`, `failure_loops` and `compactions` as numbers, or null for each rate when the group has zero sessions. GitHub's rework rate is null when the week has zero merged PRs. JSON rates retain full precision, and the table rounds rates to one decimal place.

## FAQ

<details>
<summary><b>Does kaizen collect session data yet?</b></summary>

Yes. Capture runs locally and uses zero model tokens. Each hook returns silently, including when input or state is unavailable.

</details>

<details>
<summary><b>Do I need Rust to run the release binary?</b></summary>

The static binary runs directly on x86-64 Linux. Use Rustup when building from source.

</details>

## Contributing

Spotted a bug or a typo? Open an issue. Every pull request and push to `main` runs [CI](.github/workflows/ci.yml).

Enable the commit-message hook once per clone.

```sh
git config core.hooksPath .githooks
```

See the commit, pull request and release conventions in [AGENTS.md](AGENTS.md).

## License

The code is [MIT](LICENSE).

The profile and protected-core sections of the rules are © Caio Henrique Santana, all rights reserved.
