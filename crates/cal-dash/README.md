# cal-dash

A fast, keyboard-first terminal client for **Google Calendar**, built in Rust (`ratatui` + `crossterm` + `tokio` + `reqwest`) on 100% official public Google Calendar API v3 and Google People API endpoints, sharing OAuth 2.0 credentials across `dash-suite`.

## Screenshots

### Week Grid — Dual Timezones, Cascading Overlaps, Working Locations & Event Inspector
![cal-dash week view](../../docs/screenshots/cal-week.png)

### Month Grid — Work Location Icons, OOO/All-Day Strips & Day Agenda
![cal-dash month view](../../docs/screenshots/cal-month.png)

### Schedule View (Cozy) — Chronological Agenda with Dual-TZ Times & Guest Counts
![cal-dash schedule view](../../docs/screenshots/cal-schedule.png)

### Year 12-Month Heatmap — Activity Density, OOO Blocks & Day Agenda
![cal-dash year heatmap](../../docs/screenshots/cal-year.png)

### Interactive Move / Find-Time Mode (`f`) — Candidate Slots (`[1]`–`[9]`) & `Moving Event` Inspector
![cal-dash move mode](../../docs/screenshots/cal-move.png)

> Captured from 100% synthetic offline fixtures via `./scripts/capture-screenshots.sh cal`.

## Highlights

- **Six Views (`v`)**:
  - **Day (`d`)**, **Week 5-day / 7-day (`w`, toggle with `W`)**, and **4-Day (`f`)** hourly time grids with zoomable density (`+`/`-` for 2/4/6 rows per hour), cascading & side-by-side peer overlap layout, conflict `⚠` markers, Working Location & All-Day/OOO header strips, and a live pink current-time hairline.
  - **Month (`m`)** overview with Selected Day Events bottom strip and `Enter` drill-down into Day view.
  - **Year (`y`)** 12-month density heatmap (`1–2` teal, `3–4` blue, `5+` mauve, `OOO` maroon) with Selected Day Events strip and `Enter` drill-down into Month view.
  - **Schedule (`s`)** chronological agenda with Cozy / Compact density toggle (`+`/`-`).
- **Dual Timezone Gutter & Picker (`z` / `Z`)**: Display a primary IANA timezone alongside an optional secondary reference timezone (with `+1`/`-1` day-rollover badges in the time gutter and dual-TZ ranges in the Event Inspector).
- **Single & Recurring RSVP (`y` / `m` / `n` / `r`)**: Optimistic instant RSVP updates for single events, or scoped recurring RSVP (`This event`, `This and following`, `All events`) with optional attendee notes.
- **Full Event Authoring (`a` / `A` / `X` / `e` / `E` / `d`)**: Structured `EventForm` modal for timed, all-day, recurring (`RRULE`), and Out-of-Office (auto-decline) events with `@`/attendee autocomplete via Google People API, plus direct Markdown-with-frontmatter `$EDITOR` editing (`E`) and recurring-scope Edit/Delete prompts.
- **Interactive Move / Find-Time Mode (`f`)**: Queries Google Calendar `/freeBusy` for all required guests, scores candidate open slots against working hours, highlights options `1`–`9` directly on the time grid, and moves events in one keystroke.
- **Natural-Language Quick Command (`q`)**: Powered by `agy -p --output-format json --json-schema` with loaded 28-day calendar context, `[SELECTED]` deictic resolution, `@` contact autocomplete, preview diffing with checkable batch actions, `Ctrl-e` handoff to `EventForm`, and `y` (notify) / `s` (silent) apply.
- **3-Tier Meeting Notifications & Terminal Badges**:
  - Persistent OSC 1337 / `kitty-mux` tab badge (`cal·<M>m` / `cal·now`, pin icon `󰃭`).
  - T−5m in-app countdown banner (`s` snooze 5m, `x` dismiss, `J` join Meet).
  - T−0m `MeetingStartAlert` modal (plus manual trigger via `N`).
- **Cross-Dash Link Picker (`O`) & `gmail-dash` Handoff (`K`)**:
  - `O` extracts prioritized links (Google Meet → Docs/Sheets/Drive attachments → Google Maps → Calendar & body links) and opens Docs/Sheets in `gdocs-dash` or Drive files in `drive-dash` (in-place or in a new `kmux` tab), plus `J` for Google Meet and `M` for Google Maps.
  - `gmail-dash` opens ICS calendar invites directly in `cal-dash` via `K` (and routes Google Calendar links in `O` Link Picker to `cal-dash --event <url>`).

## Quick Start & Google Cloud OAuth Setup

`cal-dash` shares Google OAuth 2.0 PKCE (`S256`) credentials with `gmail-dash`, `drive-dash`, and `gdocs-dash` in `~/.config/dash-suite/google/`:

1. Open [Google Cloud Console](https://console.cloud.google.com/apis/library) and enable:
   - **Google Calendar API** (required; uses `https://www.googleapis.com/auth/calendar`, which also satisfies `gmail-dash`'s `calendar.events` scope)
   - **People API** (optional, enabled by default for attendee autocomplete)
2. Create a **Desktop app** OAuth 2.0 Client ID under **APIs & Services → Credentials** and save it to `~/.config/dash-suite/google/client_secret.json` (`chmod 600`), or paste it in the in-app OAuth wizard (`L`).
3. Authenticate via CLI or inside the TUI:

```bash
cal-dash --login
```

## CLI Usage

```bash
# Launch cal-dash (defaults to Week view)
cal-dash

# Jump directly to a date or event (event ID, iCalUID, or Google Calendar eid URL)
cal-dash --date 2026-05-12
cal-dash --event "https://calendar.google.com/calendar/event?eid=<base64>"

# Named account isolation, custom config, and offline cache browsing
cal-dash --account work
cal-dash --config ~/.config/cal-dash/work.toml
cal-dash --offline
```

| Flag | Description |
| --- | --- |
| `--login` | Run headless OAuth 2.0 PKCE login and store token in `~/.config/dash-suite/google/` |
| `--port <u16>` | Override OAuth loopback port (default: `8765`) |
| `--client-secret <path>` | Override path to Google OAuth Desktop `client_secret.json` |
| `--account <name>` | Isolate credentials, cache, and UI state under `accounts/<name>/` |
| `--config <path>` | Use a custom `config.toml` path |
| `--offline` | Browse cached events and year heatmaps without network sync |
| `--event <id-or-url>` | Focus a specific event ID, iCalendar UID, or Google Calendar URL on startup |
| `--date <YYYY-MM-DD>` | Jump directly to a specific date on startup |
| `--poll-interval <secs>` | Background sync interval in seconds (`0` disables periodic sync; default: `600`) |

## Configuration (`config.toml`)

See [`examples/cal-dash-config.toml`](../../examples/cal-dash-config.toml) for a complete, commented template (`~/.config/cal-dash/config.toml` by default):

| Key | Default | Description |
| --- | --- | --- |
| `oauth_port` | `8765` | Loopback port for OAuth 2.0 PKCE callback |
| `client_secret_path` | `~/.config/dash-suite/google/client_secret.json` | Shared Google OAuth Desktop credentials JSON |
| `enable_contacts` | `true` | Enable Google People API contact autocomplete scopes |
| `open_command` | *(unset)* | Browser opener override (falls back to `xdg-open` / `open`) |
| `editor` | *(unset)* | External editor override for `E` (falls back to `$VISUAL` → `$EDITOR` → `nvim`) |
| `default_view` | `"week"` | Startup view (`day`, `week`, `month`, `year`, `schedule`, `four_day`) |
| `seven_day_mode` | `false` | Show 7-day full week (Sun–Sat) instead of 5-day workweek (Mon–Fri) |
| `show_declined` | `true` | Show declined events (`D` toggles live) |
| `preferred_location` | *(unset)* | Default office name pre-filled in the Working Location modal (`w`) |
| `[nl_command]` | `agy`, `effort = "low"`, `timeout_secs = 45` | CLI binary, optional `model`, `effort`, and timeout for `q` Quick Command |

## Keybindings

Press `?` anytime for the full searchable Help modal.

### Navigation & Views

| Key | Action |
| --- | --- |
| `h` / `l` / `←` / `→` | Move day (or prev/next day in Schedule) |
| `j` / `k` / `↑` / `↓` | Move event (Grid/Schedule) or ±7 days (Month/Year) |
| `[` / `]` | Cycle events on the selected day (Month / Year) |
| `{` / `}` | Jump ±1 month in Year view |
| `<` / `>` | Jump previous / next period (day / week / month / year) |
| `t` | Jump to Today and scroll to current time |
| `g` / `G` | Jump to start / end of day, month, year, or schedule |
| `Ctrl-d` / `Ctrl-u` | Scroll grid half-page or ±10 events in Schedule |
| `+` / `-` | Zoom grid density (`2`/`4`/`6` rows/hr) or Cozy/Compact in Schedule |
| `v` | Open View Picker (`d` Day, `w` Week, `m` Month, `y` Year, `s` Schedule, `f` 4 Days) |
| `W` | Toggle 5-day workweek / 7-day full week (Week & Month) |
| `D` | Toggle visibility of declined events |
| `z` / `Z` | Pick Primary / Secondary timezone (dual gutter) |
| `Tab` / `u` | Jump to next event needing RSVP |
| `/` | Live search filter (`Enter` keep, `Esc` clear) |

### Events, Authoring, Move Mode & Quick Command

| Key | Action |
| --- | --- |
| `q` | Natural-Language Quick Command modal (`agy -p`) |
| `a` / `A` / `X` | Create timed/all-day event / recurring event / Out of Office |
| `e` / `E` | Edit selected event in `EventForm` / directly in `$EDITOR` |
| `d` | Delete selected event (or recurring series) |
| `y` / `m` / `n` / `r` | RSVP Yes / Maybe / No / Recurring RSVP modal with note & scope |
| `f` | Interactive Move / Find-Time mode (`/freeBusy`; `1`–`9` pick slot, `g` toggle guests, `h`/`l` shift) |
| `w` | Set Working Location (`Home` / `Office` / `Custom`) |
| `Enter` / `o` | Open Event Details popup (or drill Month→Day, Year→Month) |
| `J` / `M` / `O` | Join Google Meet / Open Google Maps / Prioritized Link Picker (`gdocs-dash` / `drive-dash` / browser) |
| `s` / `x` / `N` | Snooze upcoming banner 5m / Dismiss banner / Open `MeetingStartAlert` manually |
| `R` / `L` / `?` / `Esc` (`Q`) | Force refresh / OAuth Login wizard / Help / Exit or Restart (`75`) |

## License

MIT — see [`LICENSE`](../../LICENSE).
