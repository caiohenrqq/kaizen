---
name: ai-pitfalls
description: Use when writing CI fixtures, waiting on background work, or checking that an agent's report matches the evidence.
---

# Avoid common agent mistakes

Written from zero.

- **Match CI tool versions.** Read the runner configuration. Run test fakes with the runner's version of each tool. Kaizen's retro fixture had to support jq 1.7, so it supplies a generated SHA with `--arg`. [Fixture fix](https://github.com/caiohenrqq/kaizen/commit/68e0309)
- **Wait for the process you started.** Keep its process handle or PID and wait for that child. If you must discover a process, check that the search excludes its own command line. Kaizen's Codex hook trust probe reaps the child it launched with `Child::wait`.
- **Wait for the final state.** Wait for the outcome you need, such as a merged pull request, and not a step before it, such as green checks. Check the waiter while it runs. Kaizen PR #105 had green checks but could not merge because it was behind its base branch, so a waiter on check status never finished.
- **Verify each claim.** Run the check and read its exit status and output before reporting a pass. Report proposals and unverified results as such. Kaizen's CLI help test checks the actual program output against the README.
- **Use the existing checks.** Apply CODE-011 before you add a tool. Kaizen runs the existing rule validator in CI.
- **Apply new conventions to the next change.** Use GIT-010 when you review merged work. Kaizen's commit-message hook checks the commit being made.
