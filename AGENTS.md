# Repository Guidelines for Agents

## Auto Commit After Each Change

Automatically create a concise, descriptive git commit after each logical change:

1. **Verify before committing**:
   - Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` and ensure all pass cleanly.
2. **Check for sensitive or local files**:
   - Inspect `git status` before staging and never commit secrets, OAuth credentials/tokens (`*token*.json`, `*client_secret*.json`, `*credentials*.json`, `.env*`), local state/cache (`state.json`, `cache/`), or build artifacts (`/target`).
3. **Commit promptly**:
   - Stage only the files belonging to the logical change and commit with a clear, concise message describing *what* changed and *why*.
   - Do not push to a remote unless explicitly asked by the user.

## Restart & Live Verify After Each Change

When a change affects `gmail-dash` or `keep-dash` (or shared `dash-ui` behavior):

1. **Build and atomically install release binaries**:
   - Run `cargo build --release --workspace` and atomically install updated binaries to `~/.local/bin/` using a temp file + `chmod 755` + `mv -f` (avoiding `ETXTBSY` while panes are running).
2. **Restart running panes cleanly**:
   - Restart any active `gmail-dash` / `keep-dash` panes in place without leaving stray panes or detached `zmx` sessions (verify pane/session lists before and after).
3. **Perform read-only live verification**:
   - Run a non-destructive live check (e.g., `kmux capture` / `kmux screenshot`) confirming the updated behavior, layout, and keybindings work cleanly before finishing. Never perform destructive actions against live user accounts or log private content.

## README Screenshots & Screencasts

- Update README screenshots automatically after each major change (when in doubt, ask the user whether to update):
  - Refresh any existing screenshots affected by UI/keybinding changes **and** capture/add dedicated screenshots actively showcasing the new features in action (e.g., new modals, inline panels, chord bars, AI cards/threads, views) — not just idle base views.
  - Always capture against 100% synthetic demo fixtures (`scripts/capture-screenshots.sh`) and visually inspect every screenshot before committing to verify crisp landscape framing and zero private user data, real pane/session names, or host paths.
- Screencasts are expensive — always ask the user before recording or updating one; never update screencasts automatically.
