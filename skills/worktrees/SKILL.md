---
name: worktrees
description: Use when preparing separate Git worktrees for tickets that agents will handle in parallel.
---

# Use Git worktrees

Written from zero. Use GIT-003 for ticket isolation and GIT-007 for the branch name.

1. From the main checkout, find the local exclude file with `git rev-parse --git-path info/exclude`. Add `/.worktrees/` to that file once.
2. Fetch the default branch. Create one worktree at `.worktrees/<n>` per parallel ticket, where `<n>` is the issue number.

   ```sh
   git worktree add -b "<type>/<n>-<slug>" ".worktrees/<n>" "origin/<default>"
   ```

3. Give each agent its worktree path and branch. Assign one agent at a time to shared services such as fixed Compose ports or a shared browser session. Release the service before the next agent starts.
4. Rebase onto the latest default branch before opening the pull request. Rerun the checks after resolving conflicts.
5. Once the work is integrated, check the worktree for retained changes. From the main checkout run `git worktree remove ".worktrees/<n>"`. Inspect any changes that prevent removal.
