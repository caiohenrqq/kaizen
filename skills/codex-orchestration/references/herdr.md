# Run Codex in a herdr pane

Use this path when `HERDR_ENV=1`. The owner can watch the pane and take it over. Run `herdr --skill` once for the full CLI reference.

1. **Open a pane.** Split a sibling pane in the worktree without moving the owner's focus. Done when the command returns a pane ID.

   ```sh
   pane=$(herdr pane split --current --direction right --cwd "<worktree>" --no-focus | jq -r '.result.pane.pane_id')
   ```

2. **Start Codex through the launcher.** Type the command into the pane. Don't use `herdr agent start`: it runs plain `codex` and skips the account isolation. Set `KAIZEN_DELEGATED=1` so the hook treats the session as delegated. Add `resume "<session-id>"` after the account to continue a session for review fixes.

   ```sh
   herdr pane send-text "$pane" "KAIZEN_DELEGATED=1 codex-account <account> --dangerously-bypass-approvals-and-sandbox -c model_reasoning_effort='\"medium\"'"
   herdr pane send-keys "$pane" Enter
   ```

   Done when `herdr agent get "$pane"` reports agent `codex` with status `idle`.
3. **Handle a blocked agent.** Status `blocked` means Codex shows a dialog, such as folder trust on the first run in a new worktree. Report the dialog to the owner and wait. Never answer it yourself.
4. **Send the task.** Run this in the host's background mode, and work on independent tasks until it returns.

   ```sh
   herdr agent prompt "$pane" "<task>" --wait --timeout <milliseconds>
   ```

5. **Read the result from the rollout.** Find the session ID in the newest `~/.codex/sessions/YYYY/MM/DD/rollout-*-<id>.jsonl` and read the last assistant message there. The screen cuts long reports.
6. **Quit cleanly.** Send `/quit` and Enter, then Enter again if the pane still shows Codex. Close the pane with `herdr pane close "$pane"` only after Codex exits. Closing a running pane skips the session end, so its tokens are lost.
