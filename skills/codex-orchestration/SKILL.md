---
name: codex-orchestration
description: Use when delegating a planned change to Codex, resuming its session on another account, or reviewing its work.
---

# Orchestrate Codex

Written from zero. Use the [codex-account launcher](https://github.com/caiohenrqq/codex-account).

1. **Plan.** Use AGENT-004 to choose who plans and reviews. Give Codex the worktree, branch, issue, acceptance criteria, files in scope, commands to verify the change, and any limits on commits or publishing.
2. **Run.** Apply AGENT-001 through AGENT-003. Check usage with `codex-account usage personal`. Start with the configured default account and put `-C <repo>` immediately after `exec`.

   ```sh
   codex-account personal exec -C "<repo>" --dangerously-bypass-approvals-and-sandbox \
     -c 'model_reasoning_effort="medium"' "<task>" < /dev/null
   ```

   Close stdin as shown (AGENT-012): from a non-interactive shell, Codex otherwise waits on "Reading additional input from stdin..." and does nothing. Within two minutes, confirm the output shows the session ID and the task before waiting on it.

   When `HERDR_ENV=1`, read [herdr workspaces](references/herdr.md) and run Codex in the worktree's own herdr workspace instead.

   Implement with `--dangerously-bypass-approvals-and-sandbox`: the owner chose it so approval prompts never block a run, and it lets Codex run Docker-based checks. Nothing enforces the scope then, so every brief names the worktree and forbids commits, pushes and other agents. Use the same flag for reviews and second opinions (AGENT-010), and forbid edits in their brief. Apply PREF-004 when selecting effort. Name the concrete risk when you select high. Apply AGENT-006 and AGENT-009 when choosing the model or changing verification.
3. **Resume.** Save the session ID and the output location. If personal reaches its limit, check secondary and run `codex-account secondary exec -C "<repo>" resume "<session-id>" "<remaining task>" < /dev/null`. When Codex stops at its limit and offers a cheaper model, leave that prompt unanswered: quit with `/quit` and resume the same session on the other account. If the launcher refuses an account because of its usage reserve, use another account and report the refusal under AGENT-003; set `CODEX_ACCOUNT_IGNORE_RESERVE` only when the owner asks. Use the same ID for review fixes under AGENT-005. For a long run, use the host's background mode with a completion notification. Work on independent tasks until the notification arrives.
4. **Review.** Read the diff against the scope. Apply the `reviewing-code` skill. Use AGENT-008 to verify reported checks. For AGENT-007, give an independent reviewer the diff, risk areas, and verified results. Resolve their findings and check the resulting diff before closing the task.
5. **Commit.** Plan the commits yourself, even when Codex proposes a split. Name the one behaviour each commit adds. Split a commit whose header needs `&` to join two actions, or whose changes span two scopes, such as `install` and `cli`. Then check that each commit passes its checks alone.
