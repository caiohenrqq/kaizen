# Run Codex in a herdr workspace

Use this path when `HERDR_ENV=1`. Herdr's docs recommend one workspace per task, so each ticket's worktree gets its own workspace, grouped under its repository in the sidebar. The owner sees the agent's status there, can jump to it with the agent picker, and can take it over. Run `herdr --skill` once for the full CLI reference.

1. **Open the worktree's workspace.** Open it without moving the owner's focus. Pass the main checkout as `--cwd` so herdr groups it with that repository. Done when the command returns a root pane ID.

   ```sh
   pane=$(herdr worktree open --cwd "<main checkout>" --path "<worktree>" --label "<repo> #<issue>" --no-focus | jq -r '.result.root_pane.pane_id')
   ```

   For a short review-only task without its own worktree, such as a second opinion, split a sibling pane instead: `herdr pane split --current --direction right --cwd "<dir>" --no-focus`.

2. **Start Codex through the launcher.** Type the command into the pane. Don't use `herdr agent start`: it runs plain `codex` and skips the account isolation. Set `KAIZEN_DELEGATED=1` so the hook treats the session as delegated. Add `resume "<session-id>"` after the account to continue a session for review fixes.

   ```sh
   herdr pane send-text "$pane" "KAIZEN_DELEGATED=1 codex-account <account> --dangerously-bypass-approvals-and-sandbox -c model_reasoning_effort='\"medium\"'"
   herdr pane send-keys "$pane" Enter
   ```

   Done when `herdr agent get "$pane"` reports agent `codex` with status `idle` or `done`; both mean it waits for input.
3. **Handle a blocked agent.** Status `blocked` means Codex shows a dialog, such as folder trust on the first run in a new worktree. Report the dialog to the owner and wait. Never answer it yourself.
4. **Send the task.** Run this in the host's background mode, and work on independent tasks until it returns.

   ```sh
   herdr agent prompt "$pane" "<task>" --wait --timeout <milliseconds>
   ```

5. **Read the result from the rollout.** Find the session ID in the newest `~/.codex/sessions/YYYY/MM/DD/rollout-*-<id>.jsonl` and read the last assistant message there. The screen cuts long reports.
6. **Quit cleanly.** Send `/quit` and Enter. Then confirm the exit: `herdr agent get "$pane"` must fail with `agent_not_found`, and the pane must show the shell prompt. If Codex still runs, send Enter and check again. Type nothing else into the pane until it has exited, because text sent during shutdown is lost. Then close the pane, or for a workspace run `herdr worktree remove` after the branch merges. Closing a running pane skips the session end, so its tokens are lost, and an unchecked quit can leave Codex idle for hours.
