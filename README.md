# dash-suite

A Rust workspace for fast, keyboard-first terminal dashboards built on [ratatui](https://ratatui.rs/) and [crossterm](https://github.com/crossterm-rs/crossterm). MIT-licensed, with zero hardcoded user data, secrets, or domains.

## Workspace Layout

- **`crates/dash-auth`** — Shared Google OAuth 2.0 PKCE (`S256`) authentication crate with a unified credential store at `~/.config/dash-suite/google/` (and per-account isolation under `accounts/<name>/`), incremental scope merging (`include_granted_scopes=true`), shared-disk token reload, and automatic one-time migration from legacy `~/.config/gmail-dash/` credentials.
- **`crates/dash-ui`** — Shared terminal UI library: Catppuccin Mocha/Latte theming with live `~/.cache/theme-mode` switching, 2-row context-sensitive footer, reusable single/multi-line `ViInput` editor, shared transparent Login modal (`dash-ui::login`), floating modals (Help, Exit/Restart, Discard, Link Picker), and terminal integrations (OSC 8 hyperlinks, OSC 52 clipboard, OSC 1337 user vars, Kitty graphics inline images, `$EDITOR` round-trip, and signal/panic cleanup).
- **`crates/gmail-dash`** — Full-width, two-screen terminal Gmail client featuring incremental Gmail History API sync, local caching, three cycleable inbox layouts, structured HTML/Markdown/table rendering, Calendar RSVP & Google Docs comment cards, docked Markdown composer with contact autocomplete, and multi-account XDG isolation.
- **`crates/drive-dash`** — Yazi-inspired 2-column (`Current | Preview`, optional 3-column parent toggle via `z`) terminal Google Drive file manager sharing Google OAuth login with `gmail-dash`, featuring persistent root tabs (`My Drive`, `Shared`, `Drives`, `Starred`, `Recent`, `Trash`), rich Markdown/CSV/code/Kitty inline image & PDF previews, background upload/download task queue, `$EDITOR` edit-and-sync-back with conflict checks, and a full Sharing & Permissions modal.
- **`crates/gdocs-dash`** — Vim-first terminal client for **Google Docs** and **Google Sheets** built on 100% official public Workspace REST APIs (Drive v3, Docs v1, Sheets v4), featuring an action-first triage Dashboard (`Needs Attention` / `Recent` / `Snoozed`), multi-tab Docs reader with merged box-drawing tables, Smart Chip pills, read-only inline suggestion diffs, Kitty inline images + zoom modal, synchronized Drive v3 comments sidebar, in-TUI WYSIWYG Vim editor with surgical UTF-16 `docs.batchUpdate` diffing & revision-conflict rebasing, Sheets viewer/editor with dark-mode cell fills, floating multi-line cell editor, A1-shifting formula paste, and a Sharing & Permissions modal.
- **`crates/cal-dash`** — Keyboard-first terminal **Google Calendar** dashboard sharing Google OAuth via `dash-auth`, featuring 6 views (Day, Week 5d/7d, Month, Year 12-month heatmap, Schedule, 4-Day), dual primary/secondary timezone gutter (`z`/`Z`), cascading & peer overlap grids, single & recurring RSVP (`y`/`m`/`n`/`r`), `EventForm` & `$EDITOR` Markdown authoring (`a`/`A`/`X`/`e`/`E`), interactive Move / Find-Time via `/freeBusy` (`f`), natural-language Quick Command via `agy -p` (`q`), 3-tier meeting alerts & tab badges, cross-dash Link Picker (`O` → `gdocs-dash` / `drive-dash` / Meet / Maps), and `gmail-dash` `K` invite handoff.
- **`crates/keep-dash`** — Single-column card-stream terminal Google Keep notes & checklists dashboard with in-place Vi editing, `$EDITOR` Markdown diff reconciliation, color-coded cards, shared Login TUI (`dash-ui::login`), and a JSON-over-stdio CLI adapter backend.

## Demo Screencast (`drive-dash` · `gdocs-dash` Docs & Sheets)

![dash-suite subtitled screencast showcasing drive-dash, Google Docs, and Google Sheets](docs/demo/dash_suite_demo.gif)

> Recorded from 100% synthetic offline fixtures under [`assets/demo/`](assets/demo/) (`59s`, looping) showcasing:
> 1. **`drive-dash`** — 2-column & 3-column Miller Drive browser, CSV Sheet & Markdown Doc previews, native Kitty inline image previews, persistent root tabs, and direct `o`/`O` handoff to `gdocs-dash`.
> 2. **`gdocs-dash` Dashboard** — Unified Docs & Sheets triage (`Needs Attention`, `Recent`, `Snoozed`), type pills (`T`), and live incremental `/` search.
> 3. **Google Docs Reader & WYSIWYG Vim Editor** — Multi-tab pills, Smart Chips, inline suggestions, merged box-drawing tables, Kitty inline diagrams, synchronized Drive v3 comments + Filter/Outline modals (`C`, `o`), and in-place WYSIWYG Vim editing (`M`/`i`).
> 4. **Google Sheets Viewer & Grid Editor** — Calibrated dark-mode cell fills, frozen rows/columns, Visual range live statistics (`v`), inline formula toggle (`=`), rounded semantic Dropdown pickers (`↵`), 1-key Checkboxes (`Space`), and cell-anchored multi-line editing.

## Screenshots

### `gmail-dash` — Inbox (Card Layout)
![gmail-dash inbox](docs/screenshots/gmail-inbox.png)

### `gmail-dash` — Thread Detail (Tables, OSC 8 Links & Folded Quotes)
![gmail-dash thread detail](docs/screenshots/gmail-thread.png)

### `gmail-dash` — Inline `✦ AI Summary` Card & `q` AI Chord Bar
![gmail-dash AI summary card and chord bar](docs/screenshots/gmail-ai-summary.png)

### `drive-dash` — Google Drive File Manager (2-Column Browser & Sheet CSV Preview)
![drive-dash browser](docs/screenshots/drive-browser.png)

### `drive-dash` — Kitty Inline Image Preview & Persistent Root Tabs
![drive-dash kitty image preview](docs/screenshots/drive-preview.png)

### `drive-dash` — Shared `✦ Launch agy` AI Launcher Modal (`q` / `Q`)
![drive-dash agy AI launcher modal](docs/screenshots/drive-ai-launcher.png)

### `gdocs-dash` — Unified Google Docs & Sheets Dashboard (Triage Grouping & Comments Preview)
![gdocs-dash dashboard](docs/screenshots/gdocs-dashboard.png)

### `gdocs-dash` — Google Docs Reader (Multi-Tab, Smart Chips, Suggestions, Kitty Inline Image & Comments)
![gdocs-dash doc reader](docs/screenshots/gdocs-doc.png)

### `gdocs-dash` — Inline Streaming `✦ AI` Q&A Thread & Docked Follow-Up Composer (`q` / `r`)
![gdocs-dash inline streaming AI thread and follow-up composer](docs/screenshots/gdocs-ai-thread.png)

### `gdocs-dash` — Google Sheets Viewer & Editor (Dark-Mode Fills, Formulas, Cell Notes & Comments)
![gdocs-dash sheet viewer](docs/screenshots/gdocs-sheet.png)

### `cal-dash` — Google Calendar Week Grid (Dual Timezones, Overlaps, Working Locations & Event Inspector)
![cal-dash week view](docs/screenshots/cal-week.png)

### `cal-dash` — Month Grid, Schedule (Cozy), Year Heatmap & Interactive Move Mode (`f`)
![cal-dash month view](docs/screenshots/cal-month.png)
![cal-dash schedule view](docs/screenshots/cal-schedule.png)
![cal-dash year heatmap](docs/screenshots/cal-year.png)
![cal-dash move mode](docs/screenshots/cal-move.png)

### `keep-dash` — Google Keep Card Stream (Pill Tabs, Color Cards & CJK Alignment)
![keep-dash card stream](docs/screenshots/keep-stream.png)

> All screenshots above are generated from 100% synthetic demo fixtures under [`assets/demo/`](assets/demo/) via [`scripts/capture-screenshots.sh`](scripts/capture-screenshots.sh).

## Google Cloud Console OAuth 2.0 Setup

`gmail-dash`, `drive-dash`, `gdocs-dash`, and `cal-dash` authenticate directly with Google APIs using your own OAuth 2.0 Desktop App credentials and **share a single Google login** via `dash-auth` (`~/.config/dash-suite/google/`, no third-party relay server):

1. Open the [Google Cloud Console](https://console.cloud.google.com/) and create (or select) a project.
2. Enable the APIs you want under *APIs & Services → Library*:
   - **Gmail API** (for `gmail-dash`)
   - **Google Drive API** (for `drive-dash`, `gdocs-dash`, and Docs comment reply/resolve in `gmail-dash`)
   - **Google Docs API** and **Google Sheets API** (for `gdocs-dash`)
   - **Google Calendar API** (for `cal-dash` and Calendar RSVP in `gmail-dash`)
   - Optional: **People API** (for contact autocomplete in `gmail-dash` and `cal-dash`).
3. Configure the **OAuth consent screen** (*External* or *Internal*) and add your Google account under *Test users* if the app is in Testing mode.
4. Go to *APIs & Services → Credentials → Create Credentials → OAuth client ID*, choose **Desktop app**, and copy your **Client ID** / **Client Secret** (or download the JSON file).
5. Either paste them directly into the in-app OAuth wizard on first launch (which writes `~/.config/dash-suite/google/client_secret.json` with `0600` permissions automatically — no `scp` required), or save the file manually with restricted permissions:

```bash
mkdir -p ~/.config/dash-suite/google
chmod 700 ~/.config/dash-suite/google
cp /path/to/downloaded_client_secret.json ~/.config/dash-suite/google/client_secret.json
chmod 600 ~/.config/dash-suite/google/client_secret.json
```

Tokens are persisted to `~/.config/dash-suite/google/token.json` with `0600` permissions (or under `~/.config/dash-suite/google/accounts/<name>/token.json` when using `--account`). Legacy credentials in `~/.config/gmail-dash/` are automatically moved into `~/.config/dash-suite/google/` on first run.

## Login & CLI Usage

### Guided In-App OAuth 2.0 Wizard (Recommended)

On first launch (or anytime from the Inbox by pressing `L`), `gmail-dash` opens a 2-step guided OAuth 2.0 wizard:

1. **Step 1 — Google OAuth Credentials**: Paste your **Client ID** and **Client Secret**, or paste the full downloaded `client_secret.json` (`{...}`) directly into the form. `gmail-dash` validates and saves credentials with `0600` permissions automatically — no `scp` or manual file editing needed. Toggle optional Calendar/Drive/Contacts scopes inline (`A-1`/`2`/`3`), or press `C-p` to point to an existing file path. (Auto-skipped when valid credentials already exist; press `C-b` in Step 2 to return.)
2. **Step 2 — Authorize & Paste Redirect URL**: Open (`C-o`) or copy (`C-y`) the clickable Google Sign-In URL. On a local machine, the loopback callback completes automatically; on a remote/headless SSH host, simply paste the browser's `http://127.0.0.1:...` redirect URL (or raw authorization code) into the input box — no `ssh -L` port forwarding required.

### CLI Login (`--login` + `ssh -L` Alternative)

Alternatively, `gmail-dash --login` runs the OAuth 2.0 PKCE (`S256`) flow from the CLI on a local loopback listener (`127.0.0.1:8765` by default). On a remote/headless server, forward the loopback port over SSH from your local machine before opening the printed authorization URL in your browser:

```bash
# On your local machine, forward the OAuth callback port:
ssh -L 8765:127.0.0.1:8765 <host>

# On the remote host, run the login flow:
gmail-dash --login
```

Opt in to additional scopes during login as needed (or sign in via `cal-dash --login`, `drive-dash --login`, or `gdocs-dash --login` to merge scopes into the same shared token):

```bash
gmail-dash --login --calendar --drive --contacts
cal-dash --login
```

### CLI Options

| Flag | Description |
| --- | --- |
| `--login` | Run interactive/headless OAuth 2.0 PKCE login and save `token.json` |
| `--port <u16>` | Override OAuth loopback port (default: `8765` or `oauth_port` in config) |
| `--account <name>` | Isolate config, token, cache, and state under `accounts/<name>/` |
| `--calendar` | Enable Google Calendar RSVP scope/integration |
| `--drive` | Enable Google Drive Docs comment reply/resolve scope/integration |
| `--contacts` | Enable Google People API contact autocomplete scope/integration |
| `--client-secret <path>` | Override path to Google OAuth Desktop `client_secret.json` |
| `--config <path>` | Use a custom `config.toml` path |
| `--thread <id>` | Open directly to a specific Gmail thread ID on startup |
| `--offline` | Browse cached threads without OAuth login or network sync |

## Configuration (`config.toml`)

See [examples/gmail-dash-config.toml](examples/gmail-dash-config.toml) for a complete, commented template. By default, configuration is read from `$XDG_CONFIG_HOME/gmail-dash/config.toml` (typically `~/.config/gmail-dash/config.toml`).

| Key | Default | Description |
| --- | --- | --- |
| `client_secret_path` | `~/.config/dash-suite/google/client_secret.json` | Path to shared Google OAuth Desktop credentials JSON (`~/` expanded) |
| `oauth_port` | `8765` | Loopback port for OAuth 2.0 PKCE callback |
| `open_command` | *(unset)* | Command for opening links/attachments (falls back to `xdg-open`/`open`) |
| `editor` | *(unset)* | External editor override (falls back to `$EDITOR` → `$VISUAL` → `vi`) |
| `badge_tab` | `"Primary"` | Tab whose unread count is published to terminal badges/title |
| `enable_calendar` | `false` | Enable Calendar invite RSVP actions |
| `enable_drive` | `false` | Enable Google Docs comment reply/resolve actions |
| `enable_contacts` | `false` | Enable People API contact syncing |
| `[[tabs]]` | 8 Gmail tabs | Custom list of tabs (`name`, `query`, optional `label_id`) |

Custom tabs can be added or reordered with `[[tabs]]` entries:

```toml
[[tabs]]
name = "Primary"
query = "in:inbox category:primary"
label_id = "CATEGORY_PERSONAL"

[[tabs]]
name = "Needs Reply"
query = "in:inbox is:unread -category:promotions"
```

## Keybindings

The 2-row dynamic footer always displays only the keybindings valid in the current context, with `? Help` pinned on the right.

### Screen 1 — Inbox List

| Keys | Action |
| --- | --- |
| `j` / `k` | Move cursor down / up |
| `u` / `d` | Half-page scroll up / down |
| `g` / `G` | Jump to top / bottom |
| `.` | Jump to next unread thread |
| `↵` | Open selected thread (or switch tab on a teaser card) |
| `1`–`8`, `Tab`/`S-Tab`, `h`/`l` | Switch tabs |
| `v` | Cycle inbox layout (`OneRow` → `TwoRow` → `Card`) |
| `x` / `C-x` / `X` | Toggle select / select all / clear selection |
| `A` / `#` / `*` / `m` | Archive / Trash / Star / Toggle read-unread |
| `U` | Undo last in-session Archive, Trash, or Read/Unread action |
| `c` | Open category/label picker modal |
| `D` | Dismiss Updates/Forums teaser card |
| `n` | Compose new email |
| `q` | Arm `✦ AI` chord bar (`qs` open & summarize, `qw`/`qW` launch `agy` in `kmux` split/tab) |
| `/` / `S` / `f` | Live local filter / Gmail server search (`Tab` toggles `✦ NL Mode`) / Toggle unread-only |
| `O` / `y` | Open Link Picker / Copy thread ID (OSC 52) |
| `R` / `L` | Force sync / Open 2-step OAuth 2.0 Login Wizard |
| `?` / `Esc` | Help modal / Clear filter or selection, or open Exit/Restart modal |

### Screen 2 — Thread Detail

| Keys | Action |
| --- | --- |
| `Esc` | Return to Inbox List |
| `j` / `k`, `u` / `d`, `g` / `G` | Scroll line / half-page / top & bottom |
| `C-j` / `C-k` | Next / previous thread |
| `n` / `p` (or `N`) | Next / previous message (or find match when `/` search is active) |
| `/` | Find text within thread |
| `↵` / `E` / `Z` | Fold/unfold focused message / all messages / quoted history |
| `h` / `l` | Pan wide data tables horizontally |
| `[` / `]` | Narrow / widen reading column (persisted in `state.json`) |
| `r` / `a` / `f` | Reply / Reply All / Forward |
| `q` | Arm `✦ AI` chord bar (`qs`/`qS` `✦ AI Summary` card, `qr`/`qa` Draft Reply/Reply All, `qw`/`qW` `agy` split/tab) |
| `e` / `v` / `S` / `D` | On focused draft card: edit inline / edit in external editor / send / discard |
| `Y` / `M` / `N` | Calendar invite RSVP: Yes / Maybe / No |
| `K` | Open focused Calendar invite directly in `cal-dash` (`--event` & `--date`) |
| `r` / `D` | On Google Docs card: reply / resolve comment |
| `A` / `c` / `*` / `#` / `U` / `m` | Archive / Label / Star / Trash / Undo / Mark unread & return |
| `O` / `y` / `i` / `R` | Link Picker / Copy message ID / Preview image or attachment / Refresh |

### Docked Composer

| Keys | Action |
| --- | --- |
| `Tab` / `S-Tab` | Switch between `To`, `Cc`, `Bcc`, `Subject`, and Markdown body (`ViInput`) |
| `C-↵` | Send message (`multipart/alternative` plain + HTML via Markdown) |
| `C-o` | Save as Gmail draft |
| `C-v` | Open message headers + Markdown body in external editor |
| `q` (Normal mode) | `✦ AI Revise` draft via `agy -p` (preserves `u` undo) |
| `C-z` | Toggle quoted text |
| `Esc` | Cancel (prompts to discard if modified) |

## Intentionally Omitted in v1

- **Snooze** and **Emoji Reactions**: The official Gmail REST API v1 does not expose native Snooze or emoji reaction endpoints. Both are intentionally omitted rather than emulated against undocumented or fragile APIs.

## Terminal Integration

- **Theme Auto-Switching**: Uses Catppuccin Mocha by default (with transparent terminal background `Color::Reset`) and polls `~/.cache/theme-mode` (stat-guarded on inode + mtime). When Light mode is active, buffers are remapped to Catppuccin Latte while preserving unknown RGBs and `underline_color` tags.
- **OSC 8 Hyperlinks**: Clickable links rendered cleanly in supporting terminals alongside the keyboard Link Picker (`O`).
- **OSC 52 Clipboard**: Copies URLs and IDs directly to the host clipboard, automatically wrapping with DCS passthrough (`\x1bPtmux;...`) when `$TMUX` is set.
- **OSC 1337 Badges (`kitty-mux` / Kitty)**: Publishes unread counts for `badge_tab` via ST-terminated `SetUserVar` (`pin_badge`, `tab_badge`, `pin_icon`, `tab_name`, `notify_priority`) plus OSC 2 window title, and clears them cleanly on exit.
- **Kitty Graphics Protocol**: Lazily downloads and previews inline images/attachments (`i`) inside Kitty, falling back to saving/opening via `open_command` on other terminals.
- **External Editor Round-Trip**: Cleanly suspends raw mode, Kitty CSI-u flags, and alternate screen to edit drafts in your external editor (`$EDITOR` → `$VISUAL` → `vi`), then restores the TUI and reloads changes.

## drive-dash (Google Drive File Manager)

`drive-dash` is a Yazi-inspired Google Drive TUI that shares Google OAuth 2.0 credentials with `gmail-dash` via `~/.config/dash-suite/google/`. It defaults to a spacious **2-column (`Current | Preview`)** layout (press `z` anytime or set `show_parent = true` for Yazi's 3-column `Parent | Current | Preview` view) and adapts automatically on narrow panes.

### Configuration (`config.toml`)

See [examples/drive-dash-config.toml](examples/drive-dash-config.toml) for a commented template (`~/.config/drive-dash/config.toml` by default):

| Key | Default | Description |
| --- | --- | --- |
| `client_secret_path` | `~/.config/dash-suite/google/client_secret.json` | Shared Google OAuth Desktop credentials JSON (`~/` expanded) |
| `download_dir` | `~/Downloads` | Default local download directory (`s`) |
| `icons` | `"nerd"` | Icon set: `"nerd"`, `"unicode"`, or `"ascii"` |
| `inline_images` | `true` | Kitty graphics inline previews for images, PDFs, and Slides thumbnails |
| `show_parent` | `false` | Show optional 3rd left Parent column (toggle live with `z`) |
| `cache_max_mb` | `200` | Disk cache LRU cap (`~/.cache/drive-dash/blobs/`) |
| `export_formats` | `pdf` / `xlsx` / `pdf` | Default download export formats for Docs / Sheets / Slides |

### CLI Options

| Flag | Description |
| --- | --- |
| `--login` | Run OAuth 2.0 PKCE login and save to shared `~/.config/dash-suite/google/token.json` |
| `--account <name>` | Isolate credentials, cache, and UI state under `accounts/<name>/` |
| `--open <id-or-url>` | Jump directly to a Google Drive file/folder ID or URL on startup |
| `--offline` | Browse cached Drive listings and previews without network calls |
| `--config <path>` | Use a custom `config.toml` path |

### Keybindings

| Keys | Action |
| --- | --- |
| `j` / `k`, `C-d` / `C-u`, `gg` / `G` | Move cursor / half-page scroll / top & bottom |
| `h` / `l` / `↵` | Parent folder / Enter folder, open Workspace doc in `gdocs-dash`, or open viewer |
| `J` / `K`, `PgDn` / `PgUp` | Scroll right-hand preview pane |
| `1`–`6`, `Tab` / `S-Tab`, `gm`/`gs`/`gd`/`g*`/`gr`/`gt` | Switch persistent root tabs (`My Drive`, `Shared`, `Drives`, `Starred`, `Recent`, `Trash`) |
| `gf` | Jump to selected item's parent folder (from Search, Recent, or Starred) |
| `Space` / `v` / `C-a` | Toggle select / Visual range select / Select all |
| `s` / `U` | Download (with Workspace export format picker) / Upload (`Tab` complete, `C-f` visual picker) |
| `e` | Edit non-Workspace file in external editor with remote `modifiedTime` conflict check & sync-back |
| `a` / `r` / `y` / `x` / `p` | Create (`/` folder, file, or `Tab` for Doc/Sheet/Slides) / Rename / Copy / Cut / Paste |
| `*` / `d` / `u` / `D` | Toggle Star / Move to Trash / Undo or Restore / Permanent Delete (confirmed) |
| `f` / `/` / `S` / `z` | Live local filter / Global Drive search (`type:pdf`, `starred`, `owner:me`) / Sort / Toggle 2-col vs 3-col |
| `i` / `P` / `O` / `cc`/`cn`/`ci` | Inspector modal / Sharing & Permissions modal / Open in new tab or Link Picker / Copy link, name, or ID |
| `q` / `Q` | Launch `✦ AI` (`agy`) in `kmux` split / new tab with selected item(s) or Viewer context (`C-o` model, `C-g` Editor) |
| `w` / `R` / `L` / `?` / `Esc` | Background Tasks queue / Refresh / OAuth Login wizard / Help / Exit or Restart (`C-c` also opens Exit) |

### Terminal Badges (`kitty-mux` / Kitty)

`drive-dash` sets OSC 1337 `pin_icon` to `󰊶` (`\u{f02b6}`) and window title `drive-dash`.

## keep-dash (Google Keep Notes & Checklists)

### Architecture & Shared Login TUI

The official Google Keep API is restricted to Google Workspace Enterprise accounts, lacks `update`/`patch` endpoints for modifying notes, and does not grant personal `@gmail.com` access. `keep-dash` connects to Google Keep (or any custom notes store) through a clean **JSON-over-stdio CLI adapter** (`protocol v1`) and shares the transparent **Login TUI** (`dash_ui::login`) with `gmail-dash`:

- On first launch when unauthenticated (or anytime via `L`), `keep-dash` opens the shared transparent Login modal where you enter your Google email and OAuth/master token (`oauth2_4/...` or `aas_et/...`).
- Credentials are handed directly to your configured CLI adapter via `op: "login"` (never committed or stored inside the repo).

### Configuration (`config.toml`)

See [examples/keep-dash-config.toml](examples/keep-dash-config.toml) for a full template (`~/.config/keep-dash/config.toml` by default):

```toml
# editor = "nvim"
# open_command = "xdg-open"

[cli]
command = ["/path/to/gkeep-venv/bin/python", "/path/to/gkeep-adapter.py"]
batch_args = [] # optional: non-empty enables JSONL multi-step batch mode

[cli.env]
# KEEP_ADAPTER_PROFILE = "default"
```

### External CLI Protocol (Version `1`)

For each operation, `keep-dash` spawns `cli.command` and writes a single JSON line to stdin:

```json
{"version":1,"op":"list","params":{}}
```

The adapter writes a single JSON response envelope to stdout:

```json
{"ok":true,"data":[...]}
```

On failure, return `{"ok":false,"error":"human-readable message"}` (or a non-zero exit code). Prefix authentication errors with `NOT_AUTHENTICATED:` so `keep-dash` automatically opens the in-app Login modal.

**Supported operations (20 + batch)**:
- Auth:
  - `auth-status` (`params: {}`) → `{"ok":true,"data":{"authenticated":true,"email":"user@example.com"}}`
  - `login` (`params: {"email":"...","token":"..."}`) → `{"ok":true,"data":{"authenticated":true,"email":"user@example.com"}}`
- Read: `list`, `get` (`note_id`), `search` (`query`)
- Notes: `create` (`title`, `kind`, `body`, `items`, `pinned`, `color`, `labels`), `update` (`note_id`, optional `title`/`body`/`labels`)
- Checklist items: `add-item` (`note_id`, `text`, `checked`, `index`), `update-item` (`note_id`, `item_id`, `text`), `remove-item` (`note_id`, `item_id`), `set-items-checked` (`note_id`, `updates: [[item_id, checked], ...]`), `reorder-items` (`note_id`, `item_ids`)
- Metadata & lifecycle: `pin`, `unpin`, `set-color` (`note_id`, `color`), `archive`, `unarchive`, `trash`, `untrash`, `delete` (all take `note_id`; `delete` returns `{"ok":true}`)

**Single-process batch mode (`$EDITOR` checklist reconciliation)**:
- When `cli.batch_args` is empty, `keep-dash` sends one JSON object: `{"version":1,"op":"batch","note_id":"...","steps":[...]}` and expects a single `{"ok":true,"data":<Note>}` response.
- When `cli.batch_args` is non-empty, `keep-dash` appends `batch_args`, writes newline-delimited v1 `CliRequest` objects (JSONL) to stdin, and parses either a single `CliResponse<Note>` or one `CliResponse<Note>` per line.

Minimal working Python adapter skeleton:

```python
#!/usr/bin/env python3
import json, sys

req = json.loads(sys.stdin.readline())
op, params = req["op"], req.get("params", {})

if op == "auth-status":
    print(json.dumps({"ok": True, "data": {"authenticated": False, "email": None}}))
elif op == "login":
    print(json.dumps({"ok": True, "data": {"authenticated": True, "email": params["email"]}}))
elif op == "list":
    print(json.dumps({"ok": True, "data": []}))
elif op == "delete":
    print(json.dumps({"ok": True}))
else:
    print(json.dumps({"ok": False, "error": f"unsupported op: {op}"}))
```

### CLI Options

| Flag | Description |
| --- | --- |
| `--note <id>` | Focus and unfold a specific note ID on startup |
| `--config <path>` | Use a custom `config.toml` path |

### Keybindings

| Keys | Action |
| --- | --- |
| `1`–`5`, `Tab` / `S-Tab` | Switch tabs (`All`, `Pinned`, `Lists`, `Archive`, `Trash`) |
| `j` / `k`, `J` / `K` | Move across notes & checklist items / jump next & previous note |
| `g` / `G`, `C-d` / `C-u` | Top / bottom, half-page down / up |
| `z` / `Z` | Fold/unfold focused note / all notes |
| `Space` / `x` | Toggle checklist item checked/unchecked |
| `H` | Toggle visibility of completed checklist items |
| `C-j`/`C-k`, `A-j`/`A-k`, `[`/`]` | Reorder selected checklist item down / up |
| `d` | Remove selected checklist item |
| `↵` / `e`, `t` | Edit selected item or body / edit note title in place (Vi Insert mode) |
| `o` / `I`, `n` / `N` | Insert item below/above / create new text note (`n`) or checklist (`N`) |
| `C-↵` / `Esc` | Save in-place edit / exit Insert → Normal → cancel (with discard prompt) |
| `v` / `C-v` | Edit focused note/checklist in external editor (auto-diffs checklist changes) |
| `p` / `c` / `f` / `a` | Pin / Color Picker / Quick color filter / Archive |
| `D` / `u` | Move to Trash (or permanent delete in Trash) / Undo delete or restore |
| `O` / `y` / `Y` | Link Picker / Copy item or line / Copy full Markdown (OSC 52) |
| `/` / `S` / `R` / `L` / `?` / `Esc` | Local filter / Backend search / Sync / Login modal / Help / Clear or Exit modal |

### Terminal Badges (`kitty-mux` / Kitty)

`keep-dash` sets OSC 1337 `pin_icon` to `󰌵` (`\u{f0335}`) and publishes the total unchecked item count across active pinned checklists via `pin_badge` (and OSC 2 window title `keep-dash` / `keep-dash·N`).

## Build & Install

```bash
cargo build --release --workspace
install -Dm755 target/release/gmail-dash ~/.local/bin/gmail-dash
install -Dm755 target/release/drive-dash ~/.local/bin/drive-dash
install -Dm755 target/release/gdocs-dash ~/.local/bin/gdocs-dash
install -Dm755 target/release/cal-dash ~/.local/bin/cal-dash
install -Dm755 target/release/keep-dash ~/.local/bin/keep-dash
```

See [`crates/gdocs-dash/README.md`](crates/gdocs-dash/README.md) ([`examples/gdocs-dash-config.toml`](examples/gdocs-dash-config.toml)) and [`crates/cal-dash/README.md`](crates/cal-dash/README.md) ([`examples/cal-dash-config.toml`](examples/cal-dash-config.toml)) for full CLI flags, Google Cloud OAuth setup, and keybinding references.

### Optional Restart Wrapper (Exit Code `75`)

Choosing **Restart** (`r`) in the Exit modal exits cleanly with code `75`. To have your shell automatically relaunch `gmail-dash`, `drive-dash`, `gdocs-dash`, `cal-dash`, or `keep-dash` (for example after rebuilding or changing configuration), wrap them in a small function:

```bash
dash-loop() {
  local bin="$1"; shift
  while true; do
    "$bin" "$@"
    rc=$?
    [ "$rc" -eq 75 ] || return "$rc"
  done
}
# Usage: dash-loop gmail-dash | dash-loop drive-dash | dash-loop gdocs-dash | dash-loop cal-dash | dash-loop keep-dash
```

## License

MIT — see [LICENSE](LICENSE).
