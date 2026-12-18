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
  check --skills                           Validate local skills and check upstream names
  check --core-unchanged <BASE>            Validate rules and compare Core with BASE
  eval [<scenario>] [--harness claude|codex] [--base <ref>] [--runs <1-5>] [--budget-usd <amount>] [--json] Compare agent behavior with a base ref
  eval --corrections [--runs <1-5>] [--json] Score the correction classifier
  eval --self-mistakes [--runs <1-5>] [--budget-usd <amount>] [--json] Score the self-mistake classifier
  eval --baseline [--control none | --scheduled] [--runs <1-5>] [--json] Run the weekly benchmark
  hook <EVENT>                             Capture a local hook signal from stdin
  hotfix --rule <ID> --evidence <SUMMARY>  Submit a rule trial from this checkout
  install [--plan]                         Set up shared rules, skills, hooks, and timers
  record --pr <n> --signal <key>            Record a manual change for the retro to grade
  retro [--dry-run | --daily]               Review evidence and release weekly rule changes
  stats [--weeks N] [--json]               Count weekly friction from local events and GitHub

Options:
  -h, --help     Print help
  -V, --version  Print version
```

## Why

A lesson learned in one project should help in the next one. When agents keep separate copies of their rules, the copies drift and it gets hard to tell which rules still help. Kaizen aims to keep one shared set and use evidence from everyday sessions to decide what to keep, change or retire.

## Why "kaizen"

Kaizen (改善) is Japanese for continuous improvement. The Friday retro applies the same idea to agent rules. It makes a few changes at a time and measures their results after two weeks.

## Features

- **CLI:** a Rust CLI with `--help` and `--version`, built as a static Linux binary.
- **Shared rules and skills:** links one validated rules file and the checkout's skills into Claude Code and Codex. Preview changes with `install --plan`.
- **Local evidence:** hook capture with secret scrubbing and weekly friction counts.
- **Rule hotfixes:** submit evidence-backed rule changes as trials through pull requests.
- **Friday retro:** reviews results, reverts harmful changes and puts doubtful rules on probation.
- **Daily retro preview:** catches retro failures and surfaces findings before Friday.

## Requirements

- x86-64 Linux with GNU `sha256sum` and `timeout` to install the release binary.
- A signed-in GitHub CLI (`gh auth login`) with support for `gh attestation verify --source-ref` to install kaizen.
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

Run `kaizen install` from the checkout root. Keep the checkout in place so both agents can follow the links. If a rule or skill destination already contains a different file or link, kaizen names it and stops. Move it aside before retrying.

### Installed binary

`kaizen install` downloads the latest release from the GitHub repository specified in `Cargo.toml` when kaizen was built. Changing the checkout's `origin` leaves the release source unchanged. It checks the SHA-256 checksum, verifies the GitHub attestation for the release workflow and tag, then checks the binary's version. It replaces `~/.local/bin/kaizen` atomically with a regular executable file. A failed check leaves the current binary in place. Use `kaizen install --plan` to preview the update without writing files.

You must own `~/.local/bin`, and group and other users must have no write access to it. Concurrent installs wait for each other. Kaizen reports an installed file as current only when its owner can execute it, its checksum matches, and its attestation passes.

Hooks and timers use `~/.local/bin/kaizen`. Local builds no longer go live. To try a local build, run `cargo build --release` and then `./target/release/kaizen`.

Each update saves the previous regular file as `~/.local/bin/kaizen.previous`. To roll back, run `mv ~/.local/bin/kaizen.previous ~/.local/bin/kaizen`. The first update replaces an old build symlink without saving it.

## How it works

```text
src/               the CLI
rules/             shared rules and inactive rules on probation
skills/            local skill directories and the pinned upstream manifest
retro/             Friday review program and evidence ledger
tests/             CLI tests
.githooks/         local commit-message and size-budget checks
.github/workflows/ CI and tag-triggered releases
```

The CLI reads its version from Cargo. The release workflow builds the same executable for musl and generates the release notes from the merged pull requests.

`kaizen check` validates the shared file's section order, rule metadata, and line and sentence limits. Review-by dates are checked against the current UTC date.

Run `kaizen check --skills` from the checkout root. Each local skill's single-line description must have fewer than 40 words. Its `SKILL.md` body must have fewer than 400 words. The check counts whitespace-separated words, skips reference files, and rejects names shared with upstream pins.

`kaizen install` links `rules/AGENTS.md` into `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md`. It links local skills into `~/.claude/skills` and `~/.agents/skills`. Running it again skips links and upstream skills already installed.

The installer adds command hooks to `~/.claude/settings.json` and `~/.codex/hooks.json` and saves a `.kaizen.bak` beside each existing settings file on the first change. With Codex on `PATH`, it queries the CLI for the hook hashes and records trust for the shared home and existing account homes under `$XDG_DATA_HOME/codex-cli-accounts` (default `~/.local/share/codex-cli-accounts`).

Agent settings call `kaizen hook <harness>:<event>`. Each captured signal appends one JSON line to `$XDG_STATE_HOME/kaizen/events.jsonl` (default `~/.local/state/kaizen/events.jsonl`). The timestamp is Unix time in milliseconds, and the repo is the Git toplevel basename or null outside Git. Correction snippets contain at most 200 scrubbed characters. Both harnesses record corrections, compaction, and session boundaries. Claude also records a failure loop when the same Bash command reaches three consecutive failures. A successful Bash command resets the streak. Session end clears it, and a later hook expires abandoned state after 24 hours.

Claude advisories default to off. To opt in, add this top-level setting to `$XDG_CONFIG_HOME/kaizen/config.toml` (default `~/.config/kaizen/config.toml`) and rerun `kaizen install`.

```toml
advisory = ["stop-continue", "who-implements"]
```

`stop-continue` reminds Claude once per owner turn to start queued work that needs no owner decision. It reads a bounded transcript tail locally. `who-implements` reminds Claude to name the implementer and explain why before the first write. Each name is optional. Removing a name from the setting silences its installed handler. Both reminders use local checks and consume no model tokens to decide whether to fire.

Session end records token counts when the local transcript or rollout provides usage. Kaizen records reported token usage for retro model calls and eval runs. These usage fields contain only numbers.

[`skills/upstream.txt`](skills/upstream.txt) pins upstream skills. Each entry names a GitHub repository, a full 40-character commit SHA and a relative skill directory containing `SKILL.md`. The last path component becomes the skill name. Kaizen uses Git to fetch each pinned commit once into `~/.local/share/kaizen/upstream/<owner>/<repo>/<commit>` and links the selected directories into both user skill folders.

### Behaviour evals

Run `kaizen eval [<scenario>] [--harness claude|codex] [--base <ref>] [--runs <1-5>] [--budget-usd <amount>] [--json]` from the checkout root to compare the working tree's rules and skills against a Git ref. The default base is `main`. Each run gets a fresh temporary fixture and deterministic checks. Use `--runs N` to see pass counts across repeated runs and which checks failed. See the [eval reference](docs/evals.md) for credentials, budgets, and the scenario format.

### Weekly stats

Run `kaizen stats` to see friction and token usage across the current ISO week and the three prior weeks.
Use `--weeks N` to change the window or `--json` to get machine-readable output.
Stats counts local events and can include GitHub outcomes from repositories you configure.
It also shows [the tokens Infinitary records](docs/stats.md#infinitary-usage), apart from your CLI totals, when Infinitary is installed. This needs SQLite 3.35 or later with JSON support as the `sqlite3` command, plus a GNU-compatible `timeout`; on Linux the database is usually `~/.config/infinitary/firstmate.db`.

See the [stats reference](docs/stats.md) for setup, counting rules, and output formats.

### Retro

`kaizen install` enables three persistent systemd user timers. The Friday timer publishes at 17:00 local time and installs the verified release after pushing its tag. The daily timer previews at 18:00 local time and skips Friday. The baseline timer runs Saturdays at 17:00 UTC and includes the no-kaizen control every four weeks.

Run `kaizen retro --daily` from the checkout root for a local preview that skips eval scenarios. It keeps the seven newest summaries at `$XDG_STATE_HOME/kaizen/retro-daily-<date>.md` and sends a desktop notification only on failure. Run `kaizen retro --dry-run` to preview the weekly diff with the eval gate. See the [retro reference](docs/retro.md) for setup, outputs, and publishing.

## FAQ

<details>
<summary><b>Does kaizen collect session data yet?</b></summary>

Yes. Capture runs locally, uses zero model tokens, and returns silently. Opt-in Claude advisories can add a short reminder to the model context.

</details>

<details>
<summary><b>Do I need Rust to run the release binary?</b></summary>

The static binary runs directly on x86-64 Linux. Use Rustup when building from source.

</details>

## Contributing

Spotted a bug or a typo? Open an issue. Every pull request and push to `main` runs [CI](.github/workflows/ci.yml).

Enable the local hooks once per clone. They check commit messages, and before each push they build the static release binary and check its size budget, as CI does.

```sh
git config core.hooksPath .githooks
```

See the commit, pull request and release conventions in [AGENTS.md](AGENTS.md).

## License

The code is [MIT](LICENSE).

The profile and protected-core sections of the rules are © Caio Henrique Santana, all rights reserved.
