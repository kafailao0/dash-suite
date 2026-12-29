# gdocs-dash

A Vim-first terminal client for browsing, searching, reading, reviewing, commenting on, and editing **Google Docs** and **Google Sheets**, built in Rust (`ratatui` + `crossterm` + `tokio` + `reqwest`) on 100% official public Google Workspace REST APIs.

## Demo Screencast

![dash-suite subtitled screencast showcasing drive-dash, Google Docs, and Google Sheets](../../docs/demo/dash_suite_demo.gif)

> Recorded from 100% synthetic offline fixtures (`59s`, looping) showcasing `drive-dash`, the unified `gdocs-dash` triage dashboard, multi-tab Google Docs reading/commenting/WYSIWYG Vim editing, and dark-mode Google Sheets viewing & editing.

## Official Public APIs Only

`gdocs-dash` exclusively uses documented public Google Workspace REST APIs:

- **Google Drive API v3** (`files.*`, `comments.*`, `replies.*`, `permissions.*`, `changes.*`, `about.get`)
- **Google Docs API v1** (`documents.get` with `includeTabsContent=true`, `suggestionsViewMode=SUGGESTIONS_INLINE`, and lightweight `fields=revisionId` sync probes; `documents.batchUpdate` with `writeControl.targetRevisionId`)
- **Google Sheets API v4** (`spreadsheets.get` with incremental 500-row × 80-col chunks, `spreadsheets.values:batchUpdate`, `spreadsheets.batchUpdate`)

### Public API Design Notes
- **Direct Mode Writes**: Docs edits use Direct mode via `docs.batchUpdate` with optimistic revision control (`writeControl.targetRevisionId`). Non-overlapping remote edits auto-rebase via Patience alignment; overlapping edits open a conflict resolution prompt. Existing Google Docs suggestions render read-only inline (toggle clean vs inline-diff view via `C` -> `e` Hide suggested edits).
- **Comments Anchoring**: Drive API v3 comments anchor visually to prose/cells via `quotedFileContent` (falling back cleanly to doc-level cards when no text match exists). Creating comments with `c` quotes your Visual selection or active paragraph/cell (or doc-level when focused on Comments); `C` opens the live Comment Filter & Sort modal.
- **Smart Chips**: Person, RichLink, Date, and Dropdown Smart Chips render read-only pills from official API payloads.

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

# Open a specific Google Doc (optionally at ?tab=t.X) or Sheet directly by URL or ID
gdocs-dash "https://docs.google.com/document/d/<DOC_ID>/edit?tab=t.0"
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
| `j` / `k`, `J` / `K`, `u` / `d`, `gg` / `G` | Navigate files & jump between triage sections (`Needs Attention` / `Recent` / `Snoozed`) |
| `1`–`4`, `Tab` / `S-Tab`, `h` / `l` | Switch tabs (`Action & Recent`, `Owned`, `Shared`, `Starred`) |
| `T` | Cycle type filter (`All → Docs → Sheets`) |
| `/` / `Esc` | Live local filter + Drive remote search or paste Doc/Sheet URL/ID / Clear marks → search → Exit / Restart (`Esc → y` quit, `Esc → r` restart; `SIGUSR1` also restarts cleanly) |
| `↵` / `C-↵` / `S-↵` | Open selected Doc/Sheet (or fold section) / Single-file mode / Open in new `kmux` tab (& mark read) |
| `O` | Open Link Picker for selected file & cached links |
| `I` | Open selected Google Doc directly in external editor |
| `x` / `C-x` / `X` | Mark & advance / Toggle mark all visible / Clear marks |
| `m` / `*` / `z` | Toggle read/unread / Star / Snooze (`1`–`6`, `z`=∞, `u`=wake) or quick-unsnooze (all batch-capable) |
| `n` / `N` | Create new Google Doc (with optional initial Markdown) / Google Sheet |
| `p` / `B` / `y` / `Y` / `R` | Sharing & Permissions / Browser / Copy URL / Copy Markdown `[Title](url)` / Refresh |
| `q` / `Q` | Launch `✦ AI` (`agy`) in `kmux` split / new tab with selected Doc/Sheet context & persisted conversations |

### Google Docs (`DocPage`)
| Key | Action |
| --- | --- |
| `h` / `j` / `k` / `l`, `w`/`b`/`e`, `0`/`^`/`$`/`%`, `{`/`}`, `f<ch>`/`;`/`,`, `gg`/`G` | Always-on Vim Normal character cursor navigation (skips UI chrome) |
| `v` / `V`, `o`, `y` | Char/Line Visual selection, swap ends, clean paragraph yank (OSC 52) |
| `t`, `o`, `<` / `>` / `gt` / `gT`, `[` / `]` | Fold heading / Tabs & Outline modal / Switch doc sub-tabs / Adjust prose width (±8 cols) |
| `/`, `n` / `N`, `*` / `#` | Live incremental search & whole-word search under cursor |
| `Tab` / `S-Tab`, `J` / `K` | Cycle `Doc (split) → Comments (split) → Doc (full-width)` / Step comment threads from either column |
| `C`, `c`, `r` / `i` / `D` / `X` | Comment Filter & Sort modal / New comment (inline composer) / Reply (inline), Edit own, Resolve-Reopen, Delete own |
| `q` / `Q`, `r` / `w` / `W` / `D` | Inline streaming `✦ AI` Q&A thread (anchored to selection/paragraph, `C-o` model) / Cycle AI threads / Follow up, Resume CLI in `kmux` split/tab, Dismiss |
| `n` / `p`, `e` / `E`, `t` / `T`, `↵` | In Comments: step messages, expand long messages, fold thread/all, jump to anchor & focus Doc |
| `M` / `i` / `I` | In-TUI WYSIWYG Vim Editor (`EDIT · NORMAL` / `EDIT · INSERT`, carries Visual) / External editor multi-tab Markdown sync |
| `C-b` / `C-i` / ``C-` `` / `C-k` | Bold / Italic / Inline Code / 2-field Hyperlink modal (Insert & Visual; Markdown auto-triggers also active) |
| `t` (in Edit Mode) | Contextual 1-key Table Menu (rows/cols/merge/unmerge), merge Visual cells, or Insert Table outside a table |
| `C-↵`, `C-q`, `C-x`, `u` / `C-r` | Save or Retry / Discard edit session / Discard failed batch / Burst Undo & Redo |
| `P` (or `↵` on image), `O`, `p`, `z`, `R`, `C-s` (Viewing), `S-↵` | Full-screen Zoom Image Viewer / Link Picker / Share / Snooze / Refresh / Star / Pop out to new `kmux` tab |

### Google Sheets (`SheetPage`)
| Key | Action |
| --- | --- |
| `[count] h` / `j` / `k` / `l`, `w`/`b`/`{`/`}`, `0`/`^`/`$`, `gg`/`[n]G`, `:` | Merge-aware Vim grid navigation (skips hidden rows/cols), block jumps & `:` Go-To (`:C34`, `:A1:D10`, `:'Tab'!B2`, `:42`) |
| `o`, `<` / `>` / `gt` / `gT` | Searchable Worksheet Tabs modal (`a` add, `r` rename, `x` delete w/ confirm) & tab switch |
| `[` / `]`, `W`, `|`, `=` | Adjust active col width ±4 (Comments: resize split) / Multi-line wrap (up to 4 lines) / Wrapped row dividers / Raw formulas |
| `M` / `I` | Toggle Viewing ↔ Editing (2-col green rail) / External editor TSV bulk edit |
| `↵` / `i` / `a` / `I` / `s` / `F2` | Cell-anchored floating multi-line editor (`↵` toggles Checkbox / opens Dropdown; `S-↵` NL, `Tab`/`↵` save+move, `Esc` save+stay, `C-c` cancel) |
| `b` / `C-i` / `C-k`, `t`, `N` | Format menu (bold/italic/strike/align/fills) / Quick italic / 2-field Link / Table menu (rows/cols/merge/sort/freeze) / Multi-line Cell Note (`C-↵` save) |
| `v`, `y` / `Y` / `p` / `d` / `x` | Visual range (live Count/Sum/Avg/Min/Max stats) / Yank TSV / Cell deep link (`&range=`) / A1-shifted paste / Cut / Clear |
| `u` / `C-r`, `C-↵`, `C-s`, `C-q`, `R` | Unified Undo & Redo / Save or Retry / Star (Viewing) / Discard / Refresh from API |
| `Tab`, `J` / `K`, `C` / `c` / `r` / `i` / `D` / `X`, `O`, `p`, `z`, `S-↵` | Comments sidebar parity (inline New/Reply) / Prioritized Link Picker / Share (Viewing) / Snooze / Pop out to new `kmux` tab |
| `q` / `Q`, `r` / `w` / `W` / `D` | Inline streaming `✦ AI` Q&A thread (anchored to cell/Visual range) / Cycle AI threads / Follow up, Resume CLI in `kmux` split/tab, Dismiss |

## License

MIT — see [`LICENSE`](../../LICENSE).
