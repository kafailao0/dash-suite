//! Terminal protocol helpers: OSC 8 hyperlinks, OSC 52 clipboard, OSC 1337 user vars,
//! Kitty graphics inline image preview, external `$EDITOR` suspend/restore, and signal/panic handling.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use crossterm::cursor::{Hide, MoveTo, RestorePosition, SavePosition, SetCursorStyle, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, KeyCode,
    KeyEvent, KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::style::{
    Attribute, Color as CtColor, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

// ---------------------------------------------------------------------------
// OSC 8 Hyperlinks
// ---------------------------------------------------------------------------

/// Registry mapping URLs to unique `underline_color` RGB tags in ratatui [`Buffer`] cells.
///
/// Cells tagged with a registered `underline_color` can be post-processed with
/// [`emit_osc8_overlay`] after `terminal.draw(...)` to emit real OSC 8 terminal hyperlinks.
/// Because [`crate::theme::remap_buffer_to_latte`] never touches `underline_color`,
/// hyperlinks survive Light-mode remapping intact.
#[derive(Debug, Clone, Default)]
pub struct HyperlinkRegistry {
    url_to_id: HashMap<String, u32>,
    id_to_url: Vec<String>,
}

impl HyperlinkRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all registered URLs (call at the start of each frame before rendering).
    pub fn clear(&mut self) {
        self.url_to_id.clear();
        self.id_to_url.clear();
    }

    /// Register a URL and return its unique `underline_color` tag (`Color::Rgb`).
    ///
    /// Registering the same URL twice returns the same tag color.
    pub fn register(&mut self, url: impl Into<String>) -> Color {
        let url = url.into();
        if let Some(&id) = self.url_to_id.get(&url) {
            return id_to_color(id);
        }
        // 1-based ID so Color::Rgb(0, 0, 0) is never used as a link tag.
        let id = (self.id_to_url.len() as u32) + 1;
        self.id_to_url.push(url.clone());
        self.url_to_id.insert(url, id);
        id_to_color(id)
    }

    /// Look up the URL associated with a cell's `underline_color`.
    pub fn url_for_color(&self, color: Color) -> Option<&str> {
        let id = color_to_id(color)?;
        if id == 0 {
            return None;
        }
        self.id_to_url.get((id - 1) as usize).map(String::as_str)
    }

    /// Return all registered URLs in registration order.
    pub fn urls(&self) -> &[String] {
        &self.id_to_url
    }

    /// Number of registered URLs.
    pub fn len(&self) -> usize {
        self.id_to_url.len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.id_to_url.is_empty()
    }
}

const fn id_to_color(id: u32) -> Color {
    let r = ((id >> 16) & 0xFF) as u8;
    let g = ((id >> 8) & 0xFF) as u8;
    let b = (id & 0xFF) as u8;
    Color::Rgb(r, g, b)
}

const fn color_to_id(color: Color) -> Option<u32> {
    match color {
        Color::Rgb(r, g, b) => Some(((r as u32) << 16) | ((g as u32) << 8) | (b as u32)),
        _ => None,
    }
}

/// Format an ST-terminated OSC 8 hyperlink opening sequence.
pub fn osc8_start(url: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\")
}

/// ST-terminated OSC 8 hyperlink closing sequence.
pub const fn osc8_end() -> &'static str {
    "\x1b]8;;\x1b\\"
}

fn collect_osc8_runs<'a>(
    buf: &Buffer,
    registry: &'a HyperlinkRegistry,
) -> Vec<(u16, u16, u16, &'a str)> {
    if registry.is_empty() {
        return Vec::new();
    }
    let area = buf.area;
    let mut runs = Vec::new();
    for y in area.y..area.y + area.height {
        let mut x = area.x;
        while x < area.x + area.width {
            let cell = &buf[(x, y)];
            let Some(url) = registry.url_for_color(cell.underline_color) else {
                x += 1;
                continue;
            };
            let tag = cell.underline_color;
            let start_x = x;
            let mut end_x = x + 1;
            while end_x < area.x + area.width && buf[(end_x, y)].underline_color == tag {
                end_x += 1;
            }
            runs.push((y, start_x, end_x, url));
            x = end_x;
        }
    }
    runs
}

fn paint_osc8_runs<W: Write>(
    writer: &mut W,
    buf: &Buffer,
    runs: &[(u16, u16, u16, &str)],
) -> io::Result<()> {
    for &(y, start_x, end_x, url) in runs {
        execute!(writer, MoveTo(start_x, y))?;
        write!(writer, "{}", osc8_start(url))?;
        let mut prev_style: Option<(Color, Color, Modifier)> = None;
        for cx in start_x..end_x {
            let c = &buf[(cx, y)];
            let style = (c.fg, c.bg, c.modifier);
            if prev_style != Some(style) {
                write_cell_style(writer, c)?;
                prev_style = Some(style);
            }
            write!(writer, "{}", c.symbol())?;
        }
        write!(writer, "{}", osc8_end())?;
        execute!(writer, SetAttribute(Attribute::Reset), ResetColor)?;
    }
    Ok(())
}

/// Scan `buf` for contiguous cell runs whose `underline_color` is registered in `hyperlinks`,
/// emit OSC 8 hyperlink overlays directly to `writer`, and restore cursor position/visibility.
///
/// - Before painting runs, emits [`Hide`] to prevent cursor flicker.
/// - After painting runs, if `cursor` is `Some((cx, cy))`, moves the cursor to `(cx, cy)` and
///   emits [`Show`]; if `None`, keeps the cursor hidden with [`Hide`].
pub fn emit_osc8_overlay_with_cursor<W: Write>(
    writer: &mut W,
    buf: &Buffer,
    hyperlinks: &HyperlinkRegistry,
    cursor: Option<(u16, u16)>,
) -> io::Result<()> {
    let runs = collect_osc8_runs(buf, hyperlinks);
    if !runs.is_empty() {
        execute!(writer, Hide)?;
        paint_osc8_runs(writer, buf, &runs)?;
    }
    match cursor {
        Some((cx, cy)) => execute!(writer, MoveTo(cx, cy), Show)?,
        None => {
            if !runs.is_empty() {
                execute!(writer, Hide)?;
            }
        }
    }
    writer.flush()
}

/// Scan `buf` for contiguous cell runs whose `underline_color` is registered in `registry`
/// and emit OSC 8 hyperlink overlays directly to `writer`, preserving cursor position via
/// `SavePosition` / `RestorePosition`.
///
/// Prefer [`emit_osc8_overlay_with_cursor`] when you know the desired cursor position/visibility.
pub fn emit_osc8_overlay<W: Write>(
    writer: &mut W,
    buf: &Buffer,
    registry: &HyperlinkRegistry,
) -> io::Result<()> {
    let runs = collect_osc8_runs(buf, registry);
    if runs.is_empty() {
        return Ok(());
    }

    execute!(writer, SavePosition)?;
    paint_osc8_runs(writer, buf, &runs)?;
    execute!(writer, RestorePosition)?;
    writer.flush()
}

fn write_cell_style<W: Write>(writer: &mut W, cell: &ratatui::buffer::Cell) -> io::Result<()> {
    if let Some(fg) = to_crossterm_color(cell.fg) {
        execute!(writer, SetForegroundColor(fg))?;
    } else {
        execute!(writer, SetForegroundColor(CtColor::Reset))?;
    }
    if let Some(bg) = to_crossterm_color(cell.bg) {
        execute!(writer, SetBackgroundColor(bg))?;
    } else {
        execute!(writer, SetBackgroundColor(CtColor::Reset))?;
    }
    if cell.modifier.contains(Modifier::BOLD) {
        execute!(writer, SetAttribute(Attribute::Bold))?;
    }
    if cell.modifier.contains(Modifier::ITALIC) {
        execute!(writer, SetAttribute(Attribute::Italic))?;
    }
    if cell.modifier.contains(Modifier::UNDERLINED) {
        execute!(writer, SetAttribute(Attribute::Underlined))?;
    }
    Ok(())
}

fn to_crossterm_color(color: Color) -> Option<CtColor> {
    match color {
        Color::Reset => None,
        Color::Rgb(r, g, b) => Some(CtColor::Rgb { r, g, b }),
        Color::Indexed(i) => Some(CtColor::AnsiValue(i)),
        Color::Black => Some(CtColor::Black),
        Color::Red => Some(CtColor::DarkRed),
        Color::Green => Some(CtColor::DarkGreen),
        Color::Yellow => Some(CtColor::DarkYellow),
        Color::Blue => Some(CtColor::DarkBlue),
        Color::Magenta => Some(CtColor::DarkMagenta),
        Color::Cyan => Some(CtColor::DarkCyan),
        Color::Gray => Some(CtColor::Grey),
        Color::DarkGray => Some(CtColor::DarkGrey),
        Color::LightRed => Some(CtColor::Red),
        Color::LightGreen => Some(CtColor::Green),
        Color::LightYellow => Some(CtColor::Yellow),
        Color::LightBlue => Some(CtColor::Blue),
        Color::LightMagenta => Some(CtColor::Magenta),
        Color::LightCyan => Some(CtColor::Cyan),
        Color::White => Some(CtColor::White),
    }
}

// ---------------------------------------------------------------------------
// OSC 52 Clipboard Copy
// ---------------------------------------------------------------------------

/// Encode an OSC 52 clipboard copy sequence.
///
/// When `in_tmux` is true, wraps the OSC 52 sequence in a tmux DCS passthrough
/// envelope (`\x1bPtmux;\x1b...\x1b\\`).
pub fn encode_osc52(text: &str, in_tmux: bool) -> String {
    let b64 = BASE64.encode(text.as_bytes());
    let osc = format!("\x1b]52;c;{b64}\x07");
    if in_tmux {
        format!("\x1bPtmux;\x1b{osc}\x1b\\")
    } else {
        osc
    }
}

/// Copy `text` to the host clipboard via OSC 52 (auto-detecting `$TMUX` passthrough).
pub fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let in_tmux = std::env::var_os("TMUX").is_some();
    let seq = encode_osc52(text, in_tmux);
    let mut stdout = io::stdout().lock();
    stdout.write_all(seq.as_bytes())?;
    stdout.flush()
}

// ---------------------------------------------------------------------------
// OSC 1337 User Vars, kitty-mux persistence & OSC 2 Window Title
// ---------------------------------------------------------------------------

/// Transient runtime badge user-var keys cleared on restart (leaving `pin_icon` & `tab_name`).
pub const TRANSIENT_BADGE_USER_VARS: &[&str] = &["pin_badge", "tab_badge", "notify_priority"];

/// All standard user-var keys cleared on full quit by [`clear_terminal_badges_on_quit`].
pub const BADGE_USER_VARS: &[&str] = &[
    "pin_badge",
    "tab_badge",
    "pin_icon",
    "tab_name",
    "notify_priority",
];

/// Pure helper evaluating kitty-mux session detection from environment values.
///
/// Returns `true` when `TMUX` is unset/empty AND (`KMUX_MANAGED == "1"` or non-empty
/// `ZMX_SESSION` or non-empty `KMUX_SESSION`).
pub fn is_kmux_managed_from_env(
    tmux: Option<&str>,
    kmux_managed: Option<&str>,
    zmx_session: Option<&str>,
    kmux_session: Option<&str>,
) -> bool {
    if tmux.is_some_and(|v| !v.trim().is_empty()) {
        return false;
    }
    let kmux_flag = kmux_managed.is_some_and(|v| v.trim() == "1");
    let has_zmx = zmx_session.is_some_and(|v| !v.trim().is_empty());
    let has_kmux = kmux_session.is_some_and(|v| !v.trim().is_empty());
    kmux_flag || has_zmx || has_kmux
}

/// Detect whether the process is running inside a kitty-mux managed session (and not tmux).
pub fn is_kmux_managed() -> bool {
    let tmux = std::env::var("TMUX").ok();
    let kmux_managed = std::env::var("KMUX_MANAGED").ok();
    let zmx_session = std::env::var("ZMX_SESSION").ok();
    let kmux_session = std::env::var("KMUX_SESSION").ok();
    is_kmux_managed_from_env(
        tmux.as_deref(),
        kmux_managed.as_deref(),
        zmx_session.as_deref(),
        kmux_session.as_deref(),
    )
}

/// Best-effort non-blocking `kmux set-var <key> <value>` persistence.
///
/// Spawns a lightweight background thread that runs `kmux set-var` with null stdio and reaps
/// the child process so it never blocks the TUI or leaks zombies. Silently ignores missing `kmux`.
fn kmux_set_var_async(key: &str, value: &str) {
    if cfg!(test) {
        return;
    }
    let key = key.to_string();
    let value = value.to_string();
    let _ = thread::Builder::new()
        .name("kmux-set-var".to_string())
        .spawn(move || {
            let _ = Command::new("kmux")
                .args(["set-var", &key, &value])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
}

/// Best-effort synchronous `kmux set-var <key> <value>` for clean exit teardown.
fn kmux_set_var_sync(key: &str, value: &str) {
    if cfg!(test) {
        return;
    }
    let _ = Command::new("kmux")
        .args(["set-var", key, value])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Encode an ST-terminated OSC 1337 `SetUserVar` sequence:
/// `\x1b]1337;SetUserVar=<key>=<base64(value)>\x1b\\`.
pub fn encode_osc1337_user_var(key: &str, value: &str) -> String {
    let b64 = BASE64.encode(value.as_bytes());
    format!("\x1b]1337;SetUserVar={key}={b64}\x1b\\")
}

/// Write an OSC 1337 `SetUserVar` sequence to `writer` and, when inside a kitty-mux session,
/// persist it asynchronously via `kmux set-var`.
pub fn set_user_var<W: Write>(writer: &mut W, key: &str, value: &str) -> io::Result<()> {
    let seq = encode_osc1337_user_var(key, value);
    writer.write_all(seq.as_bytes())?;
    writer.flush()?;
    if is_kmux_managed() {
        kmux_set_var_async(key, value);
    }
    Ok(())
}

pub fn set_pin_badge<W: Write>(writer: &mut W, value: &str) -> io::Result<()> {
    set_user_var(writer, "pin_badge", value)
}

pub fn set_tab_badge<W: Write>(writer: &mut W, value: &str) -> io::Result<()> {
    set_user_var(writer, "tab_badge", value)
}

pub fn set_pin_icon<W: Write>(writer: &mut W, value: &str) -> io::Result<()> {
    set_user_var(writer, "pin_icon", value)
}

pub fn set_tab_name<W: Write>(writer: &mut W, value: &str) -> io::Result<()> {
    set_user_var(writer, "tab_name", value)
}

pub fn set_notify_priority<W: Write>(writer: &mut W, value: &str) -> io::Result<()> {
    set_user_var(writer, "notify_priority", value)
}

/// Emit a one-shot ST-terminated OSC 1337 `SetUserVar=open_url=<base64(url)>` sequence
/// directly to `writer` (without persisting via `kmux set-var`) so `kitty-mux` opens the
/// HTTP(S) URL in the user's local browser over SSH.
pub fn open_url_via_osc1337<W: Write>(writer: &mut W, url: &str) -> io::Result<()> {
    let seq = encode_osc1337_user_var("open_url", url);
    writer.write_all(seq.as_bytes())?;
    writer.flush()
}

/// Emit a one-shot `open_url` user var directly to stdout.
pub fn open_url_via_kitty_stdout(url: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    open_url_via_osc1337(&mut stdout, url)
}

/// Pure helper determining whether `open_url` should route through Kitty/kitty-mux's
/// `OSC 1337 SetUserVar=open_url` handler instead of spawning a local `xdg-open`/`open` process.
pub fn should_use_kitty_open_url_from_env(
    url: &str,
    is_kmux: bool,
    is_kitty_term: bool,
    has_ssh: bool,
    has_display: bool,
) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    if is_kmux {
        return true;
    }
    if is_kitty_term && (has_ssh || (!cfg!(target_os = "macos") && !has_display)) {
        return true;
    }
    false
}

/// Check the current process environment to decide whether to open HTTP(S) URLs via
/// Kitty / `kitty-mux` (`OSC 1337 SetUserVar=open_url`).
pub fn should_use_kitty_open_url(url: &str) -> bool {
    let has_ssh = std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
        || std::env::var_os("SSH_TTY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("SSH_CLIENT").is_some_and(|v| !v.is_empty());
    let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    should_use_kitty_open_url_from_env(url, is_kmux_managed(), is_kitty(), has_ssh, has_display)
}

/// Encode an ST-terminated OSC 2 window title sequence.
pub fn encode_osc2_title(title: &str) -> String {
    format!("\x1b]2;{title}\x1b\\")
}

/// Set the terminal window title via OSC 2.
pub fn set_window_title<W: Write>(writer: &mut W, title: &str) -> io::Result<()> {
    let seq = encode_osc2_title(title);
    writer.write_all(seq.as_bytes())?;
    writer.flush()
}

/// Clear only transient runtime badges on restart (exit code 75), leaving `pin_icon` and
/// `tab_name` untouched so a pinned kitty-mux tab pill does not flicker unpinned across restart.
pub fn clear_terminal_badges_on_restart<W: Write>(writer: &mut W) -> io::Result<()> {
    let kmux = is_kmux_managed();
    for key in TRANSIENT_BADGE_USER_VARS {
        let seq = encode_osc1337_user_var(key, "");
        writer.write_all(seq.as_bytes())?;
        if kmux {
            kmux_set_var_sync(key, "");
        }
    }
    writer.flush()
}

/// Clear all terminal badge/tab user variables and reset the OSC 2 window title on quit.
pub fn clear_terminal_badges_on_quit<W: Write>(writer: &mut W) -> io::Result<()> {
    let kmux = is_kmux_managed();
    for key in BADGE_USER_VARS {
        let seq = encode_osc1337_user_var(key, "");
        writer.write_all(seq.as_bytes())?;
        if kmux {
            kmux_set_var_sync(key, "");
        }
    }
    let title_seq = encode_osc2_title("");
    writer.write_all(title_seq.as_bytes())?;
    writer.flush()
}

/// Clear all terminal badge/tab user variables on exit (delegates to [`clear_terminal_badges_on_quit`]).
pub fn clear_terminal_badges<W: Write>(writer: &mut W) -> io::Result<()> {
    clear_terminal_badges_on_quit(writer)
}

// ---------------------------------------------------------------------------
// Kitty Graphics Protocol
// ---------------------------------------------------------------------------

/// Detect whether the current terminal supports the Kitty graphics protocol.
pub fn is_kitty() -> bool {
    if std::env::var_os("KITTY_WINDOW_ID").is_some() {
        return true;
    }
    if let Ok(prog) = std::env::var("TERM_PROGRAM") {
        if prog.eq_ignore_ascii_case("kitty") || prog.eq_ignore_ascii_case("ghostty") {
            return true;
        }
    }
    if let Ok(term) = std::env::var("TERM") {
        if term.contains("kitty") {
            return true;
        }
    }
    false
}

/// Query the terminal cell pixel dimensions `(cell_width_px, cell_height_px)` via `TIOCGWINSZ`.
///
/// Falls back cleanly to `(8, 16)` when pixel dimensions are unavailable or on non-Unix platforms.
pub fn query_terminal_cell_size() -> (u16, u16) {
    #[cfg(unix)]
    {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 && ws.ws_xpixel > 0 && ws.ws_ypixel > 0 {
            let cw = ws.ws_xpixel / ws.ws_col;
            let ch = ws.ws_ypixel / ws.ws_row;
            if cw > 0 && ch > 0 {
                return (cw, ch);
            }
        }
    }
    (8, 16)
}

/// Compute aspect-ratio-preserving cell dimensions `(cols, rows)` for an image of
/// `(img_w, img_h)` pixels within `(max_cols, max_rows)` cells given `cell_px` pixel size.
///
/// Scales down proportionally to fit inside `(max_cols, max_rows)` without upscaling small
/// images beyond their natural cell size, clamped to at least `(1, 1)`.
pub fn compute_image_cell_size(
    img_w: u32,
    img_h: u32,
    max_cols: u16,
    max_rows: u16,
    cell_px: (u16, u16),
) -> (u16, u16) {
    if img_w == 0 || img_h == 0 || max_cols == 0 || max_rows == 0 {
        return (1, 1);
    }
    let cell_w = f64::from(cell_px.0.max(1));
    let cell_h = f64::from(cell_px.1.max(1));
    let nat_cols = f64::from(img_w) / cell_w;
    let nat_rows = f64::from(img_h) / cell_h;

    let max_c = f64::from(max_cols);
    let max_r = f64::from(max_rows);
    let scale = 1.0_f64.min(max_c / nat_cols).min(max_r / nat_rows);

    let cols = (nat_cols * scale).ceil().clamp(1.0, max_c) as u16;
    let rows = (nat_rows * scale).ceil().clamp(1.0, max_r) as u16;
    (cols, rows)
}

/// Describes a single Kitty graphics placement of a previously transmitted image ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KittyPlacement {
    pub image_id: u32,
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    /// Optional vertical source crop offset in image pixels (used when `src_h > 0`).
    pub src_y: u32,
    /// Optional vertical source crop height in image pixels (`0` means full image height).
    pub src_h: u32,
}

fn encode_kitty_chunked(header_params: &str, payload_b64: &str) -> String {
    const CHUNK_SIZE: usize = 4096;
    let chunks: Vec<&[u8]> = payload_b64.as_bytes().chunks(CHUNK_SIZE).collect();
    if chunks.is_empty() {
        return format!("\x1b_G{header_params},m=0;\x1b\\");
    }

    let mut out = String::with_capacity(payload_b64.len() + chunks.len() * 32);
    for (idx, chunk) in chunks.iter().enumerate() {
        let chunk_str = std::str::from_utf8(chunk).expect("base64 is valid ASCII");
        let more = if idx + 1 < chunks.len() { 1 } else { 0 };
        if idx == 0 {
            out.push_str(&format!("\x1b_G{header_params},m={more};{chunk_str}\x1b\\"));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk_str}\x1b\\"));
        }
    }
    out
}

/// Transmit PNG image data once to Kitty under `image_id` without displaying it yet (`a=t,q=2`).
///
/// Sets `q=2` (quiet mode) so Kitty suppresses responses and never pollutes `crossterm` stdin.
pub fn encode_kitty_transmit_png(image_id: u32, png_bytes: &[u8]) -> String {
    let header_params = format!("a=t,f=100,i={image_id},q=2");
    let payload_b64 = BASE64.encode(png_bytes);
    encode_kitty_chunked(&header_params, &payload_b64)
}

/// Escape sequence to delete all visible Kitty graphics placements while keeping transmitted
/// image data cached in Kitty (`d=a,q=2`).
pub const fn encode_kitty_delete_placements() -> &'static str {
    "\x1b_Ga=d,d=a,q=2\x1b\\"
}

/// Escape sequence to delete all visible Kitty graphics placements AND free all transmitted
/// image data (`d=A,q=2`).
pub const fn encode_kitty_delete_all_data() -> &'static str {
    "\x1b_Ga=d,d=A,q=2\x1b\\"
}

/// Clear previous Kitty placements, place each visible [`KittyPlacement`] with optional vertical
/// pixel cropping (`y`/`h` when `src_h > 0`), and restore cursor position/visibility.
pub fn emit_kitty_placements<W: Write>(
    writer: &mut W,
    placements: &[KittyPlacement],
    cursor: Option<(u16, u16)>,
) -> io::Result<()> {
    execute!(writer, Hide)?;
    writer.write_all(encode_kitty_delete_placements().as_bytes())?;
    for p in placements {
        execute!(writer, MoveTo(p.col, p.row))?;
        if p.src_h > 0 {
            write!(
                writer,
                "\x1b_Ga=p,i={},p=1,c={},r={},y={},h={},C=1,q=2\x1b\\",
                p.image_id, p.cols, p.rows, p.src_y, p.src_h
            )?;
        } else {
            write!(
                writer,
                "\x1b_Ga=p,i={},p=1,c={},r={},C=1,q=2\x1b\\",
                p.image_id, p.cols, p.rows
            )?;
        }
    }
    match cursor {
        Some((cx, cy)) => execute!(writer, MoveTo(cx, cy), Show)?,
        None => execute!(writer, Hide)?,
    }
    writer.flush()
}

/// Encode an image buffer (PNG, JPEG, GIF, or WebP) into chunked Kitty graphics
/// protocol escape sequences (`\x1b_G...\x1b\\`) sized to `cols` x `rows` cells (`q=2`).
///
/// PNG inputs are transmitted directly with `f=100`; other formats are decoded via
/// the `image` crate and transmitted as 32-bit RGBA (`f=32,s=<w>,v=<h>`).
pub fn encode_kitty_image(bytes: &[u8], cols: u16, rows: u16) -> Result<String> {
    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

    let (header_params, payload_b64) = if bytes.starts_with(PNG_MAGIC) {
        (
            format!("a=T,f=100,c={cols},r={rows},q=2"),
            BASE64.encode(bytes),
        )
    } else {
        let img =
            image::load_from_memory(bytes).context("failed to decode image for Kitty preview")?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        (
            format!("a=T,f=32,s={w},v={h},c={cols},r={rows},q=2"),
            BASE64.encode(rgba.as_raw()),
        )
    };

    Ok(encode_kitty_chunked(&header_params, &payload_b64))
}

/// Escape sequence to delete all visible Kitty graphics images and free cached data (`q=2`).
pub const fn encode_kitty_delete_all() -> &'static str {
    encode_kitty_delete_all_data()
}

/// Delete all visible Kitty graphics images on `writer`.
pub fn delete_kitty_images<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(encode_kitty_delete_all().as_bytes())?;
    writer.flush()
}

// ---------------------------------------------------------------------------
// Terminal enter/restore, External $EDITOR, Signal & Panic Handling
// ---------------------------------------------------------------------------

/// Enable terminal focus change reporting (`FocusGained` / `FocusLost`).
pub fn enable_focus_change<W: Write>(writer: &mut W) -> io::Result<()> {
    execute!(writer, EnableFocusChange)?;
    writer.flush()
}

/// Disable terminal focus change reporting.
pub fn disable_focus_change<W: Write>(writer: &mut W) -> io::Result<()> {
    execute!(writer, DisableFocusChange)?;
    writer.flush()
}

/// Return `true` when `key` is the suite-wide submit shortcut (`Ctrl+Enter` / `C-↵`, without `Alt`).
pub fn is_submit_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Enter
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

/// Enable Kitty keyboard protocol escape-code disambiguation (`CSI u`), so terminals that
/// support it report distinct key events for `Ctrl+Enter`, `Shift+Enter`, `Ctrl+I`, etc.
pub fn push_kitty_keyboard_flags<W: Write>(w: &mut W) -> io::Result<()> {
    execute!(
        w,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )
}

/// Pop Kitty keyboard protocol flags pushed by [`push_kitty_keyboard_flags`].
pub fn pop_kitty_keyboard_flags<W: Write>(w: &mut W) -> io::Result<()> {
    execute!(w, PopKeyboardEnhancementFlags)
}

/// Normalize Kitty CSI-u key events where shifted ASCII letters arrive as lowercase
/// `KeyCode::Char('a'..='z')` with `KeyModifiers::SHIFT` (and no `CONTROL`/`ALT`).
pub fn normalize_kitty_key_event(mut key: KeyEvent) -> KeyEvent {
    if key.modifiers.contains(KeyModifiers::SHIFT)
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
    {
        if let KeyCode::Char(c) = key.code {
            if c.is_ascii_lowercase() {
                key.code = KeyCode::Char(c.to_ascii_uppercase());
            }
        }
    }
    key
}

/// Enter raw mode, the alternate screen, bracketed-paste mode, focus-change reporting,
/// and Kitty CSI-u keyboard disambiguation.
pub fn enter_terminal() -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    let _ = push_kitty_keyboard_flags(&mut stdout);
    Ok(())
}

/// Pop Kitty CSI-u keyboard flags, leave alternate screen, disable focus-change reporting,
/// bracketed paste & raw mode, restore default cursor style, and show cursor.
pub fn restore_terminal() -> io::Result<()> {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = pop_kitty_keyboard_flags(&mut stdout);
    let _ = execute!(
        stdout,
        DisableFocusChange,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        SetCursorStyle::DefaultUserShape,
        Show
    );
    let _ = stdout.flush();
    Ok(())
}

/// Resolve the external editor command string.
///
/// Resolution order: `editor_override` -> `$EDITOR` -> `$VISUAL` -> `"vi"`.
pub fn resolve_editor_cmd(editor_override: Option<&str>) -> String {
    editor_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "vi".to_string())
}

fn split_simple_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                in_token = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '"' => {
                in_token = true;
                while let Some(c) = chars.next() {
                    if c == '"' {
                        break;
                    }
                    if c == '\\' {
                        if let Some(next) = chars.next() {
                            current.push(next);
                        }
                    } else {
                        current.push(c);
                    }
                }
            }
            '\\' => {
                in_token = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                in_token = true;
                current.push(c);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Extract the lowercased executable basename from a shell-style editor command string,
/// handling simple quotes and skipping leading `KEY=VAL` assignments and `env` prefixes.
pub fn editor_program_name(editor_cmd: &str) -> Option<String> {
    let tokens = split_simple_shell_tokens(editor_cmd);
    let mut i = 0;

    while i < tokens.len() {
        let tok = &tokens[i];
        if is_env_assignment(tok) {
            i += 1;
            continue;
        }
        let base = Path::new(tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(tok.as_str())
            .to_ascii_lowercase();
        if base == "env" {
            i += 1;
            while i < tokens.len() {
                let flag = &tokens[i];
                if flag == "--" {
                    i += 1;
                    break;
                }
                if flag == "-u" || flag == "--unset" || flag == "-C" || flag == "--chdir" {
                    i += 2;
                    continue;
                }
                if flag.starts_with('-') {
                    i += 1;
                    continue;
                }
                if is_env_assignment(flag) {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if base.is_empty() {
            return None;
        }
        return Some(base);
    }
    None
}

/// Return `true` when `editor_cmd` invokes Neovim (`nvim` or `nvim-qt`).
pub fn is_nvim_editor(editor_cmd: &str) -> bool {
    matches!(
        editor_program_name(editor_cmd).as_deref(),
        Some("nvim" | "nvim-qt")
    )
}

/// Return `true` when `editor_cmd` invokes a Vim-compatible editor supporting `-p` / `+tabnext`.
pub fn is_vim_like_editor(editor_cmd: &str) -> bool {
    matches!(
        editor_program_name(editor_cmd).as_deref(),
        Some("nvim" | "nvim-qt" | "vim" | "gvim" | "vi" | "view" | "vimdiff")
    )
}

/// Return `true` when `editor_cmd` supports `+<line>` jump arguments.
pub fn editor_supports_plus_line(editor_cmd: &str) -> bool {
    is_vim_like_editor(editor_cmd)
        || matches!(
            editor_program_name(editor_cmd).as_deref(),
            Some("nano" | "emacs" | "emacsclient" | "joe" | "jed" | "less")
        )
}

/// POSIX single-quote a string safely for shell execution.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build a shell command string invoking `editor_cmd` with POSIX-quoted `args`.
pub fn build_editor_shell_command(editor_cmd: &str, args: &[String]) -> String {
    let mut cmd = editor_cmd.trim().to_string();
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&shell_quote(arg));
    }
    cmd
}

/// Run `editor_cmd` in the foreground via `sh -c "{editor_cmd} \"$@\"" sh <args...>` with
/// inherited stdio so `$EDITOR` values containing flags or quotes work cleanly.
pub fn run_editor_foreground(
    editor_cmd: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &[(&str, &str)],
) -> io::Result<std::process::ExitStatus> {
    let trimmed = editor_cmd.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "external editor command is empty",
        ));
    }
    let script = format!("{trimmed} \"$@\"");
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(script)
        .arg("sh")
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.status()
}

/// Suspend the TUI, launch an external editor on `file_path`, wait for it to finish,
/// and unconditionally restore the TUI.
///
/// Editor resolution order: `editor_override` -> `$EDITOR` -> `$VISUAL` -> `"vi"`.
pub fn run_external_editor(file_path: &Path, editor_override: Option<&str>) -> Result<()> {
    let editor_cmd = resolve_editor_cmd(editor_override);
    let args = vec![file_path.to_string_lossy().into_owned()];

    restore_terminal().context("failed to suspend terminal before launching editor")?;

    let status_res = run_editor_foreground(&editor_cmd, &args, None, &[]);

    // Always restore TUI before returning any error from the editor
    let restore_res = enter_terminal();

    let status = status_res.with_context(|| format!("failed to launch editor `{editor_cmd}`"))?;
    restore_res.context("failed to restore terminal after editor exited")?;

    if !status.success() {
        anyhow::bail!("editor `{editor_cmd}` exited with status {status}");
    }
    Ok(())
}

/// Atomic signal flags registered by [`install_signal_handlers_with_restart`].
#[derive(Debug, Clone)]
pub struct SignalFlags {
    /// Flips to `true` on `SIGHUP`, `SIGINT`, or `SIGTERM`.
    pub should_exit: Arc<AtomicBool>,
    /// Flips to `true` on `SIGUSR1` or `SIGUSR2` (clean live restart).
    pub should_restart: Arc<AtomicBool>,
}

/// Install signal handlers for `SIGHUP`, `SIGINT`, `SIGTERM` (exit) and `SIGUSR1` / `SIGUSR2`
/// (restart), plus a panic hook that restores the terminal and clears terminal badges cleanly.
pub fn install_signal_handlers_with_restart() -> Result<SignalFlags> {
    let should_exit = Arc::new(AtomicBool::new(false));
    let should_restart = Arc::new(AtomicBool::new(false));

    #[cfg(unix)]
    {
        use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM, SIGUSR1, SIGUSR2};
        use signal_hook::flag;

        flag::register(SIGHUP, Arc::clone(&should_exit))
            .context("failed to register SIGHUP handler")?;
        flag::register(SIGINT, Arc::clone(&should_exit))
            .context("failed to register SIGINT handler")?;
        flag::register(SIGTERM, Arc::clone(&should_exit))
            .context("failed to register SIGTERM handler")?;
        flag::register(SIGUSR1, Arc::clone(&should_restart))
            .context("failed to register SIGUSR1 handler")?;
        flag::register(SIGUSR2, Arc::clone(&should_restart))
            .context("failed to register SIGUSR2 handler")?;
    }

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut stdout = io::stdout();
        let _ = clear_terminal_badges(&mut stdout);
        let _ = restore_terminal();
        prev_hook(info);
    }));

    Ok(SignalFlags {
        should_exit,
        should_restart,
    })
}

/// Install signal handlers for `SIGHUP`, `SIGINT`, and `SIGTERM` plus a panic hook
/// that restores the terminal and clears terminal badges cleanly.
///
/// Returns an `Arc<AtomicBool>` that flips to `true` when any termination signal is received.
pub fn install_signal_handlers() -> Result<Arc<AtomicBool>> {
    Ok(install_signal_handlers_with_restart()?.should_exit)
}

/// Normalize a `current_exe()` path that Linux marked with `" (deleted)"` after an atomic
/// `mv -f` upgrade so re-exec launches the newly installed binary at the same path.
pub fn resolve_restart_exe_path(exe: &Path) -> std::path::PathBuf {
    if let Some(s) = exe.to_str() {
        if let Some(stripped) = s.strip_suffix(" (deleted)") {
            return std::path::PathBuf::from(stripped);
        }
    }
    exe.to_path_buf()
}

/// Replace the current process image with a fresh launch of the same binary (picking up
/// atomically installed upgrades on disk) and the same CLI arguments.
///
/// Only returns `Err` if `exec` fails (or on non-Unix platforms); callers can fall back to
/// exiting with `EXIT_CODE_RESTART` (75).
pub fn exec_self_restart() -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let raw_exe = std::env::current_exe().context("failed to resolve current_exe")?;
        let exe = resolve_restart_exe_path(&raw_exe);
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let err = Command::new(&exe).args(&args).exec();
        Err(anyhow::anyhow!(
            "failed to exec {} for restart: {err}",
            exe.display()
        ))
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("in-place exec restart is only supported on Unix");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn resolve_restart_exe_path_strips_deleted_suffix() {
        let p = Path::new("/home/user/.local/bin/gdocs-dash (deleted)");
        assert_eq!(
            resolve_restart_exe_path(p),
            std::path::PathBuf::from("/home/user/.local/bin/gdocs-dash")
        );
        let clean = Path::new("/home/user/.local/bin/gdocs-dash");
        assert_eq!(resolve_restart_exe_path(clean), clean);
    }

    #[test]
    fn osc52_encodes_direct_and_tmux_passthrough() {
        let direct = encode_osc52("hello", false);
        assert_eq!(direct, "\x1b]52;c;aGVsbG8=\x07");

        let tmux = encode_osc52("hello", true);
        assert_eq!(tmux, "\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\");
    }

    #[test]
    fn osc1337_user_var_and_clear_badges_are_st_terminated() {
        let seq = encode_osc1337_user_var("tab_badge", "5");
        assert_eq!(seq, "\x1b]1337;SetUserVar=tab_badge=NQ==\x1b\\");
        assert_eq!(encode_osc2_title("gmail-dash"), "\x1b]2;gmail-dash\x1b\\");

        // Quit clears all badge vars + resets OSC 2 window title
        let mut quit_out = Vec::new();
        clear_terminal_badges_on_quit(&mut quit_out).unwrap();
        let quit_text = String::from_utf8(quit_out).unwrap();
        for key in BADGE_USER_VARS {
            assert!(quit_text.contains(&format!("\x1b]1337;SetUserVar={key}=\x1b\\")));
        }
        assert!(quit_text.contains("\x1b]2;\x1b\\"));

        // Restart preserves pin_icon and tab_name while clearing transient badges
        let mut restart_out = Vec::new();
        clear_terminal_badges_on_restart(&mut restart_out).unwrap();
        let restart_text = String::from_utf8(restart_out).unwrap();
        for key in TRANSIENT_BADGE_USER_VARS {
            assert!(restart_text.contains(&format!("\x1b]1337;SetUserVar={key}=\x1b\\")));
        }
        assert!(!restart_text.contains("SetUserVar=pin_icon="));
        assert!(!restart_text.contains("SetUserVar=tab_name="));
    }

    #[test]
    fn is_kmux_managed_from_env_checks_tmux_and_kmux_vars() {
        assert!(!is_kmux_managed_from_env(None, None, None, None));
        assert!(is_kmux_managed_from_env(None, Some("1"), None, None));
        assert!(is_kmux_managed_from_env(
            None,
            None,
            Some("kmux_abc_p1"),
            None
        ));
        assert!(is_kmux_managed_from_env(None, None, None, Some("main")));
        assert!(!is_kmux_managed_from_env(
            None,
            Some("0"),
            Some(""),
            Some("  ")
        ));
        // TMUX suppresses kmux management even when kmux vars are present
        assert!(!is_kmux_managed_from_env(
            Some("/tmp/tmux-1000/default,1,0"),
            Some("1"),
            Some("kmux_abc_p1"),
            Some("main"),
        ));
        // Empty TMUX does not suppress kmux management
        assert!(is_kmux_managed_from_env(Some(""), Some("1"), None, None));
    }

    #[test]
    fn open_url_via_osc1337_and_detection_handle_kmux_and_ssh() {
        let mut out = Vec::new();
        open_url_via_osc1337(&mut out, "https://drive.google.com/file/d/abc/view").unwrap();
        let emitted = String::from_utf8(out).unwrap();
        assert_eq!(
            emitted,
            encode_osc1337_user_var("open_url", "https://drive.google.com/file/d/abc/view")
        );

        // HTTP(S) inside kmux -> true
        assert!(should_use_kitty_open_url_from_env(
            "https://example.com",
            true,
            false,
            false,
            true
        ));
        // HTTP(S) inside Kitty over SSH -> true
        assert!(should_use_kitty_open_url_from_env(
            "http://127.0.0.1:8765",
            false,
            true,
            true,
            false
        ));
        // Non-HTTP URLs (e.g. local file or mailto) -> false
        assert!(!should_use_kitty_open_url_from_env(
            "mailto:user@example.com",
            true,
            true,
            true,
            false
        ));
        // Plain local Linux desktop (no kmux, no SSH, has DISPLAY) -> false (use xdg-open)
        assert!(!should_use_kitty_open_url_from_env(
            "https://example.com",
            false,
            true,
            false,
            true
        ));
    }

    #[test]
    fn hyperlink_registry_and_osc8_overlay_emit_sequences() {
        let mut reg = HyperlinkRegistry::new();
        let c1 = reg.register("https://example.com");
        let c1_dup = reg.register("https://example.com");
        let c2 = reg.register("https://rust-lang.org");

        assert_eq!(c1, c1_dup);
        assert_ne!(c1, c2);
        assert_eq!(reg.url_for_color(c1), Some("https://example.com"));
        assert_eq!(reg.url_for_color(c2), Some("https://rust-lang.org"));

        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        for (i, ch) in "click".chars().enumerate() {
            let cell = &mut buf[(i as u16, 0)];
            cell.set_char(ch);
            cell.underline_color = c1;
        }

        let mut out = Vec::new();
        emit_osc8_overlay(&mut out, &buf, &reg).unwrap();
        let emitted = String::from_utf8(out).unwrap();
        assert!(emitted.contains("\x1b]8;;https://example.com\x1b\\"));
        assert!(emitted.contains("click"));
        assert!(emitted.contains("\x1b]8;;\x1b\\"));
    }

    #[test]
    fn osc8_overlay_with_cursor_restores_position_or_keeps_hidden() {
        let mut reg = HyperlinkRegistry::new();
        let c1 = reg.register("https://accounts.google.com/EmbeddedSetup");
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        for (i, ch) in "Setup".chars().enumerate() {
            let cell = &mut buf[(i as u16, 0)];
            cell.set_char(ch);
            cell.underline_color = c1;
        }

        // Some((12, 5)) -> hides before painting, then moves to (12, 5) (1-based 6;13) and shows
        let mut with_cursor = Vec::new();
        emit_osc8_overlay_with_cursor(&mut with_cursor, &buf, &reg, Some((12, 5))).unwrap();
        let s = String::from_utf8(with_cursor).unwrap();
        assert!(s.starts_with("\x1b[?25l"));
        assert!(s.contains("\x1b]8;;https://accounts.google.com/EmbeddedSetup\x1b\\"));
        assert!(s.ends_with("\x1b[6;13H\x1b[?25h"));

        // None -> hides before painting and stays hidden (no Show sequence)
        let mut without_cursor = Vec::new();
        emit_osc8_overlay_with_cursor(&mut without_cursor, &buf, &reg, None).unwrap();
        let s_none = String::from_utf8(without_cursor).unwrap();
        assert!(s_none.starts_with("\x1b[?25l"));
        assert!(!s_none.contains("\x1b[?25h"));
        assert!(s_none.ends_with("\x1b[?25l"));
    }

    #[test]
    fn kitty_image_encodes_png_directly_in_chunks() {
        let mut fake_png = b"\x89PNG\r\n\x1a\n".to_vec();
        fake_png.extend(vec![0u8; 4000]);
        let seq = encode_kitty_image(&fake_png, 20, 10).unwrap();
        assert!(seq.starts_with("\x1b_Ga=T,f=100,c=20,r=10,q=2,m=1;"));
        assert!(seq.ends_with("\x1b\\"));
        assert!(seq.contains("\x1b_Gm=0;"));
    }

    #[test]
    fn compute_image_cell_size_preserves_aspect_without_upscaling() {
        let cell = (8, 16);
        // Landscape 800x400 -> natural 100x25 -> fit in 60x20 => 60x15
        assert_eq!(compute_image_cell_size(800, 400, 60, 20, cell), (60, 15));
        // Portrait 400x800 -> natural 50x50 -> fit in 60x20 => 20x20
        assert_eq!(compute_image_cell_size(400, 800, 60, 20, cell), (20, 20));
        // Small image 80x64 -> natural 10x4 -> no upscale in 60x20 => 10x4
        assert_eq!(compute_image_cell_size(80, 64, 60, 20, cell), (10, 4));
        // Tiny image clamps to at least (1, 1)
        assert_eq!(compute_image_cell_size(1, 1, 60, 20, cell), (1, 1));
    }

    #[test]
    fn kitty_transmit_delete_and_placements_emit_quiet_sequences() {
        let mut fake_png = b"\x89PNG\r\n\x1a\n".to_vec();
        fake_png.extend(vec![1u8; 4000]);
        let tx = encode_kitty_transmit_png(42, &fake_png);
        assert!(tx.starts_with("\x1b_Ga=t,f=100,i=42,q=2,m=1;"));
        assert!(tx.contains("\x1b_Gm=0;"));
        assert!(tx.ends_with("\x1b\\"));

        assert_eq!(encode_kitty_delete_placements(), "\x1b_Ga=d,d=a,q=2\x1b\\");
        assert_eq!(encode_kitty_delete_all_data(), "\x1b_Ga=d,d=A,q=2\x1b\\");
        assert_eq!(encode_kitty_delete_all(), "\x1b_Ga=d,d=A,q=2\x1b\\");

        let placements = vec![
            KittyPlacement {
                image_id: 42,
                col: 4,
                row: 6,
                cols: 30,
                rows: 10,
                src_y: 0,
                src_h: 0,
            },
            KittyPlacement {
                image_id: 43,
                col: 4,
                row: 18,
                cols: 30,
                rows: 5,
                src_y: 120,
                src_h: 80,
            },
        ];

        // With cursor restored to (10, 3) -> 1-based 4;11
        let mut out = Vec::new();
        emit_kitty_placements(&mut out, &placements, Some((10, 3))).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("\x1b[?25l\x1b_Ga=d,d=a,q=2\x1b\\"));
        assert!(s.contains("\x1b[7;5H\x1b_Ga=p,i=42,p=1,c=30,r=10,C=1,q=2\x1b\\"));
        assert!(s.contains("\x1b[19;5H\x1b_Ga=p,i=43,p=1,c=30,r=5,y=120,h=80,C=1,q=2\x1b\\"));
        assert!(s.ends_with("\x1b[4;11H\x1b[?25h"));

        // With cursor hidden
        let mut out_hidden = Vec::new();
        emit_kitty_placements(&mut out_hidden, &placements[..1], None).unwrap();
        let s_hidden = String::from_utf8(out_hidden).unwrap();
        assert!(!s_hidden.contains("\x1b[?25h"));
        assert!(s_hidden.ends_with("\x1b[?25l"));
    }

    #[test]
    fn is_submit_key_and_normalize_kitty_key_event_work() {
        assert!(is_submit_key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL
        )));
        assert!(is_submit_key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
        assert!(!is_submit_key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE
        )));
        assert!(!is_submit_key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::CONTROL | KeyModifiers::ALT
        )));
        assert!(!is_submit_key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL
        )));

        // Shift + lowercase ascii -> uppercase
        let shifted =
            normalize_kitty_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::SHIFT));
        assert_eq!(shifted.code, KeyCode::Char('O'));
        assert_eq!(shifted.modifiers, KeyModifiers::SHIFT);

        // Ctrl+Shift+o stays untouched
        let ctrl_shifted = normalize_kitty_key_event(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(ctrl_shifted.code, KeyCode::Char('o'));

        // Plain lowercase stays untouched
        let plain =
            normalize_kitty_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert_eq!(plain.code, KeyCode::Char('o'));
    }

    #[test]
    fn editor_helpers_parse_program_capabilities_and_shell_quoting() {
        assert_eq!(editor_program_name("nvim -u NONE").as_deref(), Some("nvim"));
        assert_eq!(
            editor_program_name("FOO=bar env -u VIMINIT /usr/bin/VIM --clean").as_deref(),
            Some("vim")
        );
        assert_eq!(
            editor_program_name(
                "\"/Applications/Visual Studio Code.app/Contents/bin/code\" --wait"
            )
            .as_deref(),
            Some("code")
        );
        assert_eq!(editor_program_name("   "), None);
        assert_eq!(editor_program_name("ONLY=assignment"), None);

        assert!(is_nvim_editor("nvim"));
        assert!(is_nvim_editor("/usr/local/bin/nvim-qt"));
        assert!(!is_nvim_editor("vim"));

        assert!(is_vim_like_editor("nvim"));
        assert!(is_vim_like_editor("vim"));
        assert!(is_vim_like_editor("vi"));
        assert!(is_vim_like_editor("gvim"));
        assert!(is_vim_like_editor("vimdiff"));
        assert!(!is_vim_like_editor("nano"));
        assert!(!is_vim_like_editor("code --wait"));

        assert!(editor_supports_plus_line("nvim"));
        assert!(editor_supports_plus_line("nano"));
        assert!(editor_supports_plus_line("emacsclient -t"));
        assert!(editor_supports_plus_line("less"));
        assert!(!editor_supports_plus_line("code --wait"));

        assert_eq!(shell_quote("simple.md"), "'simple.md'");
        assert_eq!(shell_quote("it's a file.md"), "'it'\\''s a file.md'");
        assert_eq!(
            build_editor_shell_command("nvim -u NONE", &["+12".into(), "my file.md".into()]),
            "nvim -u NONE '+12' 'my file.md'"
        );
    }
}
