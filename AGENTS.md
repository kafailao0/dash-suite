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
