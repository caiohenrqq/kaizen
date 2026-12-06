---
name: kaizen-hotfix
description: Hotfix a shared kaizen rule when evidence repeats or the owner asks for an immediate change.
---

# Hotfix a shared rule

Use this workflow when you have repeated evidence for the same issue or the owner asks for a rule change. Route project-specific lessons to the owning project.

1. In the kaizen checkout, edit or add one rule in `rules/AGENTS.md`. Give it a review-by date more than 14 days ahead, such as three months out; the command refuses an earlier one. Leave the edit unstaged and leave Core to the owner.
2. Run `kaizen hotfix --rule <ID> --evidence "<redacted one-line summary>"`. Cite counts or a redacted observation. Keep private details, secrets, and raw session text out of the rule and the evidence.
3. Check the command result. A hotfix starts as a trial for the Friday retro. The command opens an auto-merge PR and follows the default branch after merge. If another worktree holds the branch, the current worktree follows its tip detached. The owner handles the patch release.
4. Search `skills/` for text that restates the old rule. A hotfix changes only the rule, so update those skills in a normal pull request.
