# Working on kaizen

## Public repository

This repository is public.

- Keep private project names, email addresses and private account names out of files, commits, PRs and issues.
- Keep secrets and raw session text out of those same places.
- Share evidence only as counts and redacted one-line summaries.
- Send project-specific lessons to their own project.

## Evidence first

Kaizen improves agent work from evidence, not ideas.

1. **Measure.** Before changing a rule, skill or the tool, record how the work goes today with a number from `kaizen stats`, an eval or the event log. If nothing measures it, add the measurement first.
2. **Change one thing.** Name the number it should move.
3. **Verify.** Compare the same number after the change. Keep the change if it improved, and revert it if it didn't.

Keep evidence collection safe, fast and in one place. Store it under `$XDG_STATE_HOME/kaizen` or in this repository's ledgers. Before adding a new evidence source, check that no existing one already holds the fact.

## Code

- Keep each fact in one place. Read shared rules, lists and types from their source.
- Look for an existing helper, type or test pattern before adding one. Remove duplication in the concern you touch and keep the surrounding architecture in place.
- Use the fewest lines that stay obvious. Return early, keep nesting shallow and write small functions.
- State clear contracts at boundaries. Validate inputs there and use those contracts inside.
- Add only code and branches that serve a current use.
- Explain why in comments. Delete commented-out code and comments that restate a name. Write doc comments when the signature leaves the contract unclear.
- Give errors context and propagate or handle each one.
- Use `#[expect(lint, reason = "...")]` for a justified lint exception.
- Turn a repeated review finding into a lint or a `kaizen check` rule.

## Reuse or build

Look for existing work to reuse, adapt or improve. Build a small version when reuse would bring unnecessary complexity. Record each borrowed file in `NOTICE` with its source, upstream commit and licence notice.

## Commits

Use Conventional Commits in the form `<type>(<scope>)!: <description>`. The scope and breaking-change marker are optional.

- **Types.** `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `style`, `revert`.
- **Scopes.** `cli`, `hooks`, `retro`, `rules`, `skills`, `install`, `ci`, `docs`.
- **Header.** Use 72 characters or fewer. Start the imperative description with a lowercase letter. Use `&` in place of the conjunction and omit the trailing period.
- **Body.** Use the header alone by default. Explain why in one to three lines when needed. Leave a blank line after the header and use at most six nonblank body lines.
- **Footers.** Use `Refs: #<issue>` to link an issue or `Refs: <sha>` when reverting. Use `BREAKING CHANGE: <what breaks>` to describe a breaking change.
- **Attribution.** Keep AI attribution out of commit messages and pull requests.

Commit one logical change at a time with its tests. Keep every commit green with `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. Keep review fixes in separate commits.

When the static binary exceeds the size budget in `.github/workflows/ci.yml`, remove obvious waste once. Then raise the budget in a separate `ci(cli)` commit and report the new size. Don't spend more rebuilds on linker flags.

## Branches and pull requests

Name branches `<type>/<issue>-<slug>`. Add `Closes #<n>` to the pull request and complete the verification and breaking-changes fields. Rebase and merge, then delete the branch. The first commits on `main` were the bootstrap exception.

## Releases

Release notes are generated from the merged pull request titles. Write each title as a Conventional Commit header that reads well to users. Leave the package version to the release.

For a release, bump the Cargo version and lockfile in a `chore: release X.Y.Z` pull request. After it merges, create an annotated `vX.Y.Z` tag on that commit on `main`. The tag workflow publishes only GitHub's generated notes, grouped by release label, and attaches the Linux binary and its SHA-256 checksum. Use a minor release for a Friday retro and a patch for a hotfix.
