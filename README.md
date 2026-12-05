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
  install [--plan]                         Set up shared rules and skills from the current checkout

Options:
  -h, --help     Print help
  -V, --version  Print version
```

## Why

A lesson learned in one project should help in the next one. When agents keep separate copies of their rules, the copies drift and it gets hard to tell which rules still help. Kaizen aims to keep one shared set and use evidence from everyday sessions to decide what to keep, change or retire.

## Why "kaizen"

Kaizen (改善) is Japanese for continuous improvement. The planned Friday retro applies the same idea to agent rules by reviewing the evidence, making a few changes and checking their results the following week.

## Features

- **CLI:** a dependency-free Rust CLI with `--help` and `--version`, built as a static Linux binary.
- **Shared rules and skills:** links one validated rules file and the checkout's skills into Claude Code and Codex. Preview changes with `install --plan`.
- **Local evidence:** hook capture with secret scrubbing, friction counters and rule hotfixes backed by evidence (planned).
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

[`skills/upstream.txt`](skills/upstream.txt) starts empty. Each entry names a GitHub repository, a full 40-character commit SHA and a relative skill directory containing `SKILL.md`. The last path component becomes the skill name. Kaizen uses Git to fetch each pinned commit once into `~/.local/share/kaizen/upstream/<owner>/<repo>/<commit>` and links the selected directories into both user skill folders.

## FAQ

<details>
<summary><b>Does kaizen collect session data yet?</b></summary>

Local event capture is planned.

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
