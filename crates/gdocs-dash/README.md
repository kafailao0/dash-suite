# gdocs-dash

A Vim-first terminal client for browsing, searching, reading, reviewing, commenting on, and editing **Google Docs** and **Google Sheets**, built in Rust (`ratatui` + `crossterm` + `tokio` + `reqwest`) on 100% official public Google Workspace REST APIs.

## Official Public APIs Only

`gdocs-dash` exclusively uses documented public Google Workspace REST APIs:

- **Google Drive API v3** (`files.*`, `comments.*`, `replies.*`, `permissions.*`, `changes.*`, `about.get`)
- **Google Docs API v1** (`documents.get` with `includeTabsContent=true` & `suggestionsViewMode=SUGGESTIONS_INLINE`, `documents.batchUpdate` with `writeControl.targetRevisionId`)
- **Google Sheets API v4** (`spreadsheets.get` with incremental row chunks, `spreadsheets.values:batchUpdate`, `spreadsheets.batchUpdate`)

### Public API Design Notes
- **Direct Mode Writes**: Docs edits use Direct mode via `docs.batchUpdate` with optimistic revision control (`writeControl.targetRevisionId`). Non-overlapping remote edits auto-rebase cleanly; overlapping edits open a conflict resolution prompt. Existing Google Docs suggestions render read-only inline (`H` toggles clean vs inline-diff view).
- **Comments Anchoring**: Drive API v3 comments anchor visually to prose/cells via `quotedFileContent` (falling back cleanly to doc-level cards when no text match exists). Creating comments with `c` quotes your Visual selection or active line/cell; `C` creates an unanchored doc-level comment.
- **Smart Chips**: Person, RichLink, and Date Smart Chips render read-only pills from official API payloads.

## Google Cloud OAuth Setup

1. Open [Google Cloud Console](https://console.cloud.google.com/apis/library) and enable:
   - **Google Drive API**
   - **Google Docs API**
   - **Google Sheets API**
2. Go to **APIs & Services → Credentials** → **Create Credentials → OAuth client ID → Desktop app**.
3. Download the JSON file to `~/.config/dash-suite/google/client_secret.json` (shared across `dash-suite` apps) or paste credentials inside the in-TUI login wizard.
4. Authenticate via CLI or inside the TUI:

```bash
gdocs-dash auth login
# or
gdocs-dash --login
```

## CLI Usage

```bash
# Unified Docs & Sheets dashboard
gdocs-dash

# Open a specific Google Doc or Sheet directly by URL or ID
gdocs-dash "https://docs.google.com/document/d/<DOC_ID>/edit"
gdocs-dash --doc <DOC_ID>
gdocs-dash --sheet <SHEET_ID> --gid 0

# Named account isolation & offline cache browsing
gdocs-dash --account work
gdocs-dash --offline
```

## Keybindings Overview

Press `?` in any view for the searchable contextual help overlay.

### Dashboard (`DocList`)
| Key | Action |
| --- | --- |
| `j` / `k`, `gg` / `G`, `Ctrl+d` / `Ctrl+u` | Navigate grouped files (`Needs Attention` / `Recent` / `Snoozed`) |
| `1`–`4`, `Tab` / `Shift+Tab`, `h` / `l` | Switch tabs (`Action & Recent`, `Owned`, `Shared`, `Starred`) |
| `T` | Cycle type filter (`All → Docs → Sheets`) |
| `/` / `Esc` | Search Drive / clear active search, or open Exit / Restart modal (`Esc → r` restarts; `SIGUSR1` also restarts cleanly in place) |
| `o` / `Enter` | Open selected Doc or Sheet in `gdocs-dash` |
| `O` | Open selected Doc or Sheet in a new `kmux` tab |
| `n` / `N` | Create new Google Doc / Google Sheet |
| `s` / `z` / `p` | Star / Snooze locally / Sharing & Permissions modal |
| `B` / `y` / `r` | Open in browser / Copy link (OSC 52) / Refresh |

### Google Docs (`DocPage`)
| Key | Action |
| --- | --- |
| `j` / `k` / `h` / `l`, `0` / `$`, `gg` / `G` | Always-on Vim Normal cursor navigation |
| `v` / `V`, `y` | Visual char/line selection & OSC 52 yank |
| `t`, `o`, `[` / `]` / `gt` / `gT` | Toggle heading fold / Tabs & Outline modal / switch Doc tabs |
| `/`, `n` / `N`, `*` / `#` | In-doc search & word-under-cursor search |
| `Tab` / `Shift+Tab` | Cycle `Doc (split) → Comments (split) → Doc (full-width)` |
| `c` / `C`, `r` / `e` / `x` | Quoted / doc-level comment; Reply / Edit / Resolve-Reopen in Comments |
| `f` / `S` / `H` | Cycle comment filter (`Open`, `Open+Resolved`, `For you`, `Hidden`) / Sort / Toggle inline suggestions |
| `M` / `i` | Enter In-TUI WYSIWYG Vim Editor (Normal / Insert) |
| `Ctrl+B` / `Ctrl+I` / ``Ctrl+` `` / `Ctrl+K` | Bold / Italic / Inline Code / Link (in Edit Mode) |
| `Alt+r`/`R`, `Alt+c`/`C`, `Alt+m`/`u` | Structural table row/col insert/delete & merge/unmerge (in Edit Mode) |
| `Ctrl+S`, `u` / `Ctrl+R` | Save now (idle auto-save also enabled) / Undo & Redo |
| `z` / `Z`, `O`, `p` | Zoom embedded image / Link Picker (cross-opens Docs & Sheets) / Sharing modal |

### Google Sheets (`SheetPage`)
| Key | Action |
| --- | --- |
| `h` / `j` / `k` / `l`, `0` / `$`, `gg` / `G` | Vim grid navigation (incremental chunk loading on scroll) |
| `[` / `]` / `gt` / `gT`, `+` / `R` / `X` | Switch / Add / Rename / Delete worksheet tabs |
| `i` / `Enter` | Open untruncated floating multi-line cell editor (`Shift+Enter` newline, `Tab`/`Enter` save+move, `Esc` save+stay) |
| `v`, `y` / `p`, `x` | Visual range / Yank & Paste with automatic relative A1 formula shifting / Clear |
| `u` / `Ctrl+R`, `Ctrl+S` | Undo & Redo / Flush batched updates now (idle auto-save enabled) |
| `o` / `D`, `m` / `M`, `E` | Insert/Delete row, Merge/Unmerge range, Edit cell note |
| `W`, `Tab`, `c` / `C`, `O`, `P` | Toggle wrap / Comments & Notes sidebar / Comment / Link Picker / Sharing modal |

## License

MIT — see [`LICENSE`](../../LICENSE).
