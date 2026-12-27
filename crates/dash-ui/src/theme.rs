//! Catppuccin Mocha/Latte theming, custom tints, `ThemeWatcher`, and Light-mode buffer remapping.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

// ---------------------------------------------------------------------------
// Catppuccin Mocha 24-bit RGB palette
// ---------------------------------------------------------------------------

pub const MOCHA_ROSEWATER: Color = Color::Rgb(245, 224, 220);
pub const MOCHA_FLAMINGO: Color = Color::Rgb(242, 205, 205);
pub const MOCHA_PINK: Color = Color::Rgb(245, 194, 231);
pub const MOCHA_MAUVE: Color = Color::Rgb(203, 166, 247);
pub const MOCHA_RED: Color = Color::Rgb(243, 139, 168);
pub const MOCHA_MAROON: Color = Color::Rgb(235, 160, 172);
pub const MOCHA_PEACH: Color = Color::Rgb(250, 179, 135);
pub const MOCHA_YELLOW: Color = Color::Rgb(249, 226, 175);
pub const MOCHA_GREEN: Color = Color::Rgb(166, 227, 161);
pub const MOCHA_TEAL: Color = Color::Rgb(148, 226, 213);
pub const MOCHA_SKY: Color = Color::Rgb(137, 220, 235);
pub const MOCHA_SAPPHIRE: Color = Color::Rgb(116, 199, 236);
pub const MOCHA_BLUE: Color = Color::Rgb(137, 180, 250);
pub const MOCHA_LAVENDER: Color = Color::Rgb(180, 190, 254);

pub const MOCHA_TEXT: Color = Color::Rgb(205, 214, 244);
pub const MOCHA_SUBTEXT1: Color = Color::Rgb(186, 194, 222);
pub const MOCHA_SUBTEXT0: Color = Color::Rgb(166, 173, 200);
pub const MOCHA_OVERLAY2: Color = Color::Rgb(147, 153, 178);
pub const MOCHA_OVERLAY1: Color = Color::Rgb(127, 132, 156);
pub const MOCHA_OVERLAY0: Color = Color::Rgb(108, 112, 134);
pub const MOCHA_SURFACE2: Color = Color::Rgb(88, 91, 112);
pub const MOCHA_SURFACE1: Color = Color::Rgb(69, 71, 90);
pub const MOCHA_SURFACE0: Color = Color::Rgb(49, 50, 68);
pub const MOCHA_BASE: Color = Color::Rgb(30, 30, 46);
pub const MOCHA_MANTLE: Color = Color::Rgb(24, 24, 37);
pub const MOCHA_CRUST: Color = Color::Rgb(17, 17, 27);

// ---------------------------------------------------------------------------
// Catppuccin Latte 24-bit RGB palette
// ---------------------------------------------------------------------------

pub const LATTE_ROSEWATER: Color = Color::Rgb(220, 138, 120);
pub const LATTE_FLAMINGO: Color = Color::Rgb(221, 120, 120);
pub const LATTE_PINK: Color = Color::Rgb(234, 118, 203);
pub const LATTE_MAUVE: Color = Color::Rgb(136, 57, 239);
pub const LATTE_RED: Color = Color::Rgb(210, 15, 57);
pub const LATTE_MAROON: Color = Color::Rgb(230, 69, 83);
pub const LATTE_PEACH: Color = Color::Rgb(254, 100, 11);
pub const LATTE_YELLOW: Color = Color::Rgb(223, 142, 29);
pub const LATTE_GREEN: Color = Color::Rgb(64, 160, 43);
pub const LATTE_TEAL: Color = Color::Rgb(23, 146, 153);
pub const LATTE_SKY: Color = Color::Rgb(4, 165, 229);
pub const LATTE_SAPPHIRE: Color = Color::Rgb(32, 159, 181);
pub const LATTE_BLUE: Color = Color::Rgb(30, 102, 245);
pub const LATTE_LAVENDER: Color = Color::Rgb(114, 135, 253);

pub const LATTE_TEXT: Color = Color::Rgb(76, 79, 105);
pub const LATTE_SUBTEXT1: Color = Color::Rgb(92, 95, 119);
pub const LATTE_SUBTEXT0: Color = Color::Rgb(108, 111, 133);
pub const LATTE_OVERLAY2: Color = Color::Rgb(124, 127, 147);
pub const LATTE_OVERLAY1: Color = Color::Rgb(140, 143, 161);
pub const LATTE_OVERLAY0: Color = Color::Rgb(156, 160, 176);
pub const LATTE_SURFACE2: Color = Color::Rgb(172, 176, 190);
pub const LATTE_SURFACE1: Color = Color::Rgb(188, 192, 204);
pub const LATTE_SURFACE0: Color = Color::Rgb(204, 208, 218);
pub const LATTE_BASE: Color = Color::Rgb(239, 241, 245);
pub const LATTE_MANTLE: Color = Color::Rgb(230, 233, 239);
pub const LATTE_CRUST: Color = Color::Rgb(220, 224, 232);

// ---------------------------------------------------------------------------
// Custom tint colors (Mocha defaults + Latte remapping targets)
// ---------------------------------------------------------------------------

/// Subtle green-tinted selection background (Mocha).
pub const TINT_SELECTION_BG: Color = Color::Rgb(36, 52, 46);
/// Subtle green-tinted selection background (Latte).
pub const LATTE_TINT_SELECTION_BG: Color = Color::Rgb(218, 236, 224);

/// Subtle warm draft card background tint (Mocha).
pub const TINT_DRAFT_BG: Color = Color::Rgb(54, 44, 42);
/// Subtle warm draft card background tint (Latte).
pub const LATTE_TINT_DRAFT_BG: Color = Color::Rgb(245, 234, 222);

/// Warm draft unfocused background tint (Mocha).
pub const TINT_DRAFT_UNFOCUSED_BG: Color = Color::Rgb(38, 33, 24);
/// Warm draft unfocused background tint (Latte).
pub const LATTE_TINT_DRAFT_UNFOCUSED_BG: Color = Color::Rgb(245, 240, 228);

/// Warm draft focused background tint (Mocha).
pub const TINT_DRAFT_FOCUSED_BG: Color = Color::Rgb(49, 42, 29);
/// Warm draft focused background tint (Latte).
pub const LATTE_TINT_DRAFT_FOCUSED_BG: Color = Color::Rgb(240, 232, 212);

/// Warm draft muted gold accent (Mocha).
pub const MOCHA_DRAFT_MUTED_GOLD: Color = Color::Rgb(166, 142, 94);
/// Warm draft muted gold accent (Latte).
pub const LATTE_DRAFT_MUTED_GOLD: Color = Color::Rgb(168, 128, 48);

/// Active tab background tint (Mocha).
pub const TINT_ACTIVE_TAB_BG: Color = Color::Rgb(56, 58, 82);
/// Active tab background tint (Latte).
pub const LATTE_TINT_ACTIVE_TAB_BG: Color = Color::Rgb(212, 218, 234);

/// Subtle quote/card tint (Mocha).
pub const TINT_QUOTE_BG: Color = Color::Rgb(36, 37, 52);
/// Subtle quote/card tint (Latte).
pub const LATTE_TINT_QUOTE_BG: Color = Color::Rgb(228, 232, 240);

/// Subtle unread highlight tint (Mocha).
pub const TINT_UNREAD_BG: Color = Color::Rgb(38, 41, 58);
/// Subtle unread highlight tint (Latte).
pub const LATTE_TINT_UNREAD_BG: Color = Color::Rgb(224, 230, 244);

/// Search match / highlight tint (Mocha).
pub const TINT_HIGHLIGHT_BG: Color = Color::Rgb(64, 58, 42);
/// Search match / highlight tint (Latte).
pub const LATTE_TINT_HIGHLIGHT_BG: Color = Color::Rgb(248, 236, 198);

// Calibrated Google Sheets grid palette (Mocha dark mode)
pub const SHEET_ACTIVE_CELL_BG: Color = Color::Rgb(0x28, 0x3b, 0x5c);
pub const SHEET_ACTIVE_EDIT_CELL_BG: Color = Color::Rgb(0x23, 0x43, 0x36);
pub const SHEET_VISUAL_CELL_BG: Color = Color::Rgb(0x32, 0x38, 0x56);
pub const SHEET_FROZEN_BG: Color = Color::Rgb(0x24, 0x27, 0x3a);
pub const SHEET_HEADER_ACTIVE_BG: Color = Color::Rgb(0x36, 0x3a, 0x4f);
pub const SHEET_ALT_ROW_BG: Color = Color::Rgb(0x22, 0x22, 0x33);
pub const SHEET_GRID_LINE: Color = Color::Rgb(0x3e, 0x41, 0x55);

// Calibrated Google Sheets grid palette (Latte light mode equivalents)
pub const LATTE_SHEET_ACTIVE_CELL_BG: Color = Color::Rgb(0xc6, 0xd8, 0xf5);
pub const LATTE_SHEET_ACTIVE_EDIT_CELL_BG: Color = Color::Rgb(0xc5, 0xe8, 0xc8);
pub const LATTE_SHEET_VISUAL_CELL_BG: Color = Color::Rgb(0xd5, 0xd9, 0xef);
pub const LATTE_SHEET_FROZEN_BG: Color = Color::Rgb(0xe0, 0xe3, 0xeb);
pub const LATTE_SHEET_HEADER_ACTIVE_BG: Color = Color::Rgb(0xce, 0xd4, 0xe4);
pub const LATTE_SHEET_ALT_ROW_BG: Color = Color::Rgb(0xe8, 0xea, 0xf0);
pub const LATTE_SHEET_GRID_LINE: Color = Color::Rgb(0xbc, 0xc0, 0xcc);

// ---------------------------------------------------------------------------
// Semantic style helpers (preserving native terminal transparency via Color::Reset)
// ---------------------------------------------------------------------------

/// Base transparent style (`fg: MOCHA_TEXT, bg: Color::Reset`).
pub fn base_style() -> Style {
    Style::default().fg(MOCHA_TEXT).bg(Color::Reset)
}

/// Primary readable text style on transparent background.
pub fn text_style() -> Style {
    Style::default().fg(MOCHA_TEXT)
}

/// Secondary / subtext style.
pub fn subtext_style() -> Style {
    Style::default().fg(MOCHA_SUBTEXT0)
}

/// Muted metadata style.
pub fn muted_style() -> Style {
    Style::default().fg(MOCHA_OVERLAY1)
}

/// Dimmed / disabled style.
pub fn dim_style() -> Style {
    Style::default().fg(MOCHA_OVERLAY0)
}

/// Primary accent style (Mauve).
pub fn accent_style() -> Style {
    Style::default().fg(MOCHA_MAUVE)
}

/// Bold key-hint style (Peach + Bold).
pub fn key_hint_style() -> Style {
    Style::default()
        .fg(MOCHA_PEACH)
        .add_modifier(Modifier::BOLD)
}

/// Key-hint label style (Subtext0).
pub fn key_label_style() -> Style {
    Style::default().fg(MOCHA_SUBTEXT0)
}

/// Unfocused pane border style.
pub fn border_style() -> Style {
    Style::default().fg(MOCHA_SURFACE2)
}

/// Focused pane border style.
pub fn focused_border_style() -> Style {
    Style::default().fg(MOCHA_BLUE)
}

/// Cursor / active row style (Surface0 background).
pub fn cursor_row_style() -> Style {
    Style::default().bg(MOCHA_SURFACE0).fg(MOCHA_TEXT)
}

/// Multi-selected row style (green-tinted selection background).
pub fn selected_row_style() -> Style {
    Style::default().bg(TINT_SELECTION_BG).fg(MOCHA_TEXT)
}

/// Active tab style.
pub fn active_tab_style() -> Style {
    Style::default()
        .bg(TINT_ACTIVE_TAB_BG)
        .fg(MOCHA_BLUE)
        .add_modifier(Modifier::BOLD)
}

/// Inactive tab style.
pub fn inactive_tab_style() -> Style {
    Style::default().fg(MOCHA_SUBTEXT0).bg(Color::Reset)
}

/// Draft card style.
pub fn draft_card_style() -> Style {
    Style::default().bg(TINT_DRAFT_BG).fg(MOCHA_TEXT)
}

/// Success style (Green).
pub fn success_style() -> Style {
    Style::default().fg(MOCHA_GREEN)
}

/// Warning style (Yellow).
pub fn warning_style() -> Style {
    Style::default().fg(MOCHA_YELLOW)
}

/// Error style (Red).
pub fn error_style() -> Style {
    Style::default().fg(MOCHA_RED)
}

/// Info style (Sky).
pub fn info_style() -> Style {
    Style::default().fg(MOCHA_SKY)
}

/// Heading style (Blue + Bold).
pub fn heading_style() -> Style {
    Style::default().fg(MOCHA_BLUE).add_modifier(Modifier::BOLD)
}

/// Inline code style (Teal on Surface0).
pub fn code_style() -> Style {
    Style::default().fg(MOCHA_TEAL).bg(MOCHA_SURFACE0)
}

/// Hyperlink style (Sapphire + Underlined).
pub fn link_style() -> Style {
    Style::default()
        .fg(MOCHA_SAPPHIRE)
        .add_modifier(Modifier::UNDERLINED)
}

/// Floating modal background style (transparent `Color::Reset` background).
pub fn modal_bg_style() -> Style {
    Style::default().fg(MOCHA_TEXT).bg(Color::Reset)
}

// ---------------------------------------------------------------------------
// ThemeMode & ThemeWatcher
// ---------------------------------------------------------------------------

/// Active color scheme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    #[cfg(unix)]
    ino: u64,
    mtime: Option<SystemTime>,
    len: u64,
}

/// Stat-guarded watcher for `~/.cache/theme-mode`.
///
/// Polling [`ThemeWatcher::poll`] only issues a `stat` syscall and avoids
/// reading the file unless its inode, modification time, or length changed.
/// Falls back cleanly to [`ThemeMode::Dark`] if the file is missing or unreadable.
#[derive(Debug, Clone)]
pub struct ThemeWatcher {
    path: PathBuf,
    last_stamp: Option<FileStamp>,
    mode: ThemeMode,
}

impl ThemeWatcher {
    /// Create a watcher targeting `~/.cache/theme-mode` (respecting `$XDG_CACHE_HOME`).
    pub fn new() -> Self {
        let path = default_theme_mode_path();
        Self::with_path(path)
    }

    /// Create a watcher targeting a custom path (useful for tests).
    pub fn with_path(path: PathBuf) -> Self {
        let mut watcher = Self {
            path,
            last_stamp: None,
            mode: ThemeMode::Dark,
        };
        watcher.poll();
        watcher
    }

    /// Return the currently cached [`ThemeMode`] without touching the filesystem.
    pub fn mode(&self) -> ThemeMode {
        self.mode
    }

    /// Path being watched.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Poll the watched file using a cheap `stat` check. Re-reads only when
    /// inode, mtime, or file size changes.
    pub fn poll(&mut self) -> ThemeMode {
        let Ok(meta) = fs::metadata(&self.path) else {
            self.last_stamp = None;
            self.mode = ThemeMode::Dark;
            return self.mode;
        };

        let stamp = FileStamp {
            #[cfg(unix)]
            ino: {
                use std::os::unix::fs::MetadataExt;
                meta.ino()
            },
            mtime: meta.modified().ok(),
            len: meta.len(),
        };

        if self.last_stamp == Some(stamp) {
            return self.mode;
        }

        self.last_stamp = Some(stamp);
        self.mode = match fs::read_to_string(&self.path) {
            Ok(content) => parse_theme_mode(&content),
            Err(_) => ThemeMode::Dark,
        };
        self.mode
    }
}

impl Default for ThemeWatcher {
    fn default() -> Self {
        Self::new()
    }
}

fn default_theme_mode_path() -> PathBuf {
    resolve_theme_mode_path(
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        dirs::home_dir().as_deref(),
    )
}

fn resolve_theme_mode_path(xdg_cache_home: Option<&str>, home_dir: Option<&Path>) -> PathBuf {
    if let Some(xdg_cache) = xdg_cache_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg_cache).join("theme-mode");
    }
    if let Some(home) = home_dir {
        return home.join(".cache").join("theme-mode");
    }
    PathBuf::from(".cache/theme-mode")
}

fn parse_theme_mode(raw: &str) -> ThemeMode {
    if raw.trim().eq_ignore_ascii_case("light") {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    }
}

// ---------------------------------------------------------------------------
// Mocha -> Latte buffer remapping
// ---------------------------------------------------------------------------

/// Map a known Catppuccin Mocha (or custom tint) RGB color to its Catppuccin Latte equivalent.
///
/// Unknown RGB colors and non-RGB colors (such as `Color::Reset`) are returned unchanged.
pub const fn mocha_to_latte(color: Color) -> Color {
    match color {
        // Palette colors
        MOCHA_ROSEWATER => LATTE_ROSEWATER,
        MOCHA_FLAMINGO => LATTE_FLAMINGO,
        MOCHA_PINK => LATTE_PINK,
        MOCHA_MAUVE => LATTE_MAUVE,
        MOCHA_RED => LATTE_RED,
        MOCHA_MAROON => LATTE_MAROON,
        MOCHA_PEACH => LATTE_PEACH,
        MOCHA_YELLOW => LATTE_YELLOW,
        MOCHA_GREEN => LATTE_GREEN,
        MOCHA_TEAL => LATTE_TEAL,
        MOCHA_SKY => LATTE_SKY,
        MOCHA_SAPPHIRE => LATTE_SAPPHIRE,
        MOCHA_BLUE => LATTE_BLUE,
        MOCHA_LAVENDER => LATTE_LAVENDER,
        MOCHA_TEXT => LATTE_TEXT,
        MOCHA_SUBTEXT1 => LATTE_SUBTEXT1,
        MOCHA_SUBTEXT0 => LATTE_SUBTEXT0,
        MOCHA_OVERLAY2 => LATTE_OVERLAY2,
        MOCHA_OVERLAY1 => LATTE_OVERLAY1,
        MOCHA_OVERLAY0 => LATTE_OVERLAY0,
        MOCHA_SURFACE2 => LATTE_SURFACE2,
        MOCHA_SURFACE1 => LATTE_SURFACE1,
        MOCHA_SURFACE0 => LATTE_SURFACE0,
        MOCHA_BASE => LATTE_BASE,
        MOCHA_MANTLE => LATTE_MANTLE,
        MOCHA_CRUST => LATTE_CRUST,
        // Custom tints
        TINT_SELECTION_BG => LATTE_TINT_SELECTION_BG,
        Color::Rgb(58, 76, 112) => Color::Rgb(0xc5, 0xd5, 0xf4),
        TINT_DRAFT_BG => LATTE_TINT_DRAFT_BG,
        TINT_DRAFT_UNFOCUSED_BG => LATTE_TINT_DRAFT_UNFOCUSED_BG,
        TINT_DRAFT_FOCUSED_BG => LATTE_TINT_DRAFT_FOCUSED_BG,
        MOCHA_DRAFT_MUTED_GOLD => LATTE_DRAFT_MUTED_GOLD,
        TINT_ACTIVE_TAB_BG => LATTE_TINT_ACTIVE_TAB_BG,
        TINT_QUOTE_BG => LATTE_TINT_QUOTE_BG,
        TINT_UNREAD_BG => LATTE_TINT_UNREAD_BG,
        TINT_HIGHLIGHT_BG => LATTE_TINT_HIGHLIGHT_BG,
        // Calibrated Sheet grid palette
        SHEET_ACTIVE_CELL_BG => LATTE_SHEET_ACTIVE_CELL_BG,
        SHEET_ACTIVE_EDIT_CELL_BG => LATTE_SHEET_ACTIVE_EDIT_CELL_BG,
        SHEET_VISUAL_CELL_BG => LATTE_SHEET_VISUAL_CELL_BG,
        SHEET_FROZEN_BG => LATTE_SHEET_FROZEN_BG,
        SHEET_HEADER_ACTIVE_BG => LATTE_SHEET_HEADER_ACTIVE_BG,
        SHEET_ALT_ROW_BG => LATTE_SHEET_ALT_ROW_BG,
        SHEET_GRID_LINE => LATTE_SHEET_GRID_LINE,
        // Preserve unknown RGBs and non-RGB colors
        other => other,
    }
}

/// Post-process a rendered ratatui [`Buffer`], remapping known Catppuccin Mocha
/// `fg` and `bg` RGB values (plus custom tints) to Catppuccin Latte.
///
/// - Unknown RGB colors are left untouched.
/// - `Color::Reset` is left untouched (preserves terminal transparency).
/// - `underline_color` is **NEVER** modified (reserved for OSC 8 hyperlink tracking).
pub fn remap_buffer_to_latte(buf: &mut Buffer) {
    for cell in &mut buf.content {
        // Never remap Kitty Unicode placeholder cells (`U+10EEEE`), whose `fg` RGB encodes
        // the 24-bit Kitty image ID!
        if cell.symbol().contains('\u{10EEEE}') {
            continue;
        }
        cell.fg = mocha_to_latte(cell.fg);
        cell.bg = mocha_to_latte(cell.bg);
        // Intentionally do NOT touch cell.underline_color (OSC 8 hyperlink IDs).
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn remaps_known_mocha_and_custom_tints_but_preserves_unknown_and_underline_color() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));

        // Cell 0: Known Mocha fg + bg + OSC 8 underline_color that happens to equal a Mocha color
        buf[(0, 0)]
            .set_char('A')
            .set_fg(MOCHA_TEXT)
            .set_bg(MOCHA_BASE);
        buf[(0, 0)].underline_color = MOCHA_PEACH;

        // Cell 1: Custom tints
        buf[(1, 0)]
            .set_char('B')
            .set_fg(MOCHA_PEACH)
            .set_bg(TINT_SELECTION_BG);
        buf[(1, 0)].underline_color = Color::Rgb(0, 0, 1);

        // Cell 2: DocPage Visual SELECTION_TINT_BG (58, 76, 112) -> (0xc5, 0xd5, 0xf4)
        buf[(2, 0)]
            .set_char('C')
            .set_fg(MOCHA_TEXT)
            .set_bg(Color::Rgb(58, 76, 112));

        // Cell 3: Kitty Unicode placeholder cell (must preserve fg image ID untouched!)
        buf[(3, 0)]
            .set_symbol("\u{10EEEE}\u{0305}\u{0305}")
            .set_fg(MOCHA_BLUE)
            .set_bg(Color::Reset);

        remap_buffer_to_latte(&mut buf);

        assert_eq!(buf[(2, 0)].bg, Color::Rgb(0xc5, 0xd5, 0xf4));
        assert_eq!(buf[(3, 0)].fg, MOCHA_BLUE);

        // Cell 2: Unknown custom RGB values
        let unknown_fg = Color::Rgb(12, 34, 56);
        let unknown_bg = Color::Rgb(78, 90, 123);
        buf[(2, 0)]
            .set_char('C')
            .set_fg(unknown_fg)
            .set_bg(unknown_bg);

        // Cell 3: Reset background + Draft tint fg/bg check
        buf[(3, 0)]
            .set_char('D')
            .set_fg(MOCHA_GREEN)
            .set_bg(Color::Reset);

        remap_buffer_to_latte(&mut buf);

        assert_eq!(buf[(0, 0)].fg, LATTE_TEXT);
        assert_eq!(buf[(0, 0)].bg, LATTE_BASE);
        // underline_color must NEVER be modified even if it matches a Mocha RGB!
        assert_eq!(buf[(0, 0)].underline_color, MOCHA_PEACH);

        assert_eq!(buf[(1, 0)].fg, LATTE_PEACH);
        assert_eq!(buf[(1, 0)].bg, LATTE_TINT_SELECTION_BG);
        assert_eq!(buf[(1, 0)].underline_color, Color::Rgb(0, 0, 1));

        assert_eq!(buf[(2, 0)].fg, unknown_fg);
        assert_eq!(buf[(2, 0)].bg, unknown_bg);

        assert_eq!(buf[(3, 0)].fg, LATTE_GREEN);
        assert_eq!(buf[(3, 0)].bg, Color::Reset);
    }

    #[test]
    fn remaps_warm_draft_tints_and_muted_gold_to_latte() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
        buf[(0, 0)]
            .set_char('D')
            .set_fg(MOCHA_DRAFT_MUTED_GOLD)
            .set_bg(TINT_DRAFT_UNFOCUSED_BG);
        buf[(0, 0)].underline_color = TINT_DRAFT_FOCUSED_BG;

        buf[(1, 0)]
            .set_char('F')
            .set_fg(MOCHA_TEXT)
            .set_bg(TINT_DRAFT_FOCUSED_BG);

        remap_buffer_to_latte(&mut buf);

        assert_eq!(buf[(0, 0)].fg, LATTE_DRAFT_MUTED_GOLD);
        assert_eq!(buf[(0, 0)].bg, LATTE_TINT_DRAFT_UNFOCUSED_BG);
        // underline_color must remain untouched
        assert_eq!(buf[(0, 0)].underline_color, TINT_DRAFT_FOCUSED_BG);
        assert_eq!(buf[(1, 0)].fg, LATTE_TEXT);
        assert_eq!(buf[(1, 0)].bg, LATTE_TINT_DRAFT_FOCUSED_BG);
    }

    #[test]
    fn theme_watcher_missing_file_defaults_to_dark_and_detects_changes() {
        let dir = std::env::temp_dir().join(format!("dash_ui_theme_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("theme-mode");
        let _ = fs::remove_file(&path);

        let mut watcher = ThemeWatcher::with_path(path.clone());
        assert_eq!(watcher.mode(), ThemeMode::Dark);
        assert_eq!(watcher.poll(), ThemeMode::Dark);

        fs::write(&path, "light\n").unwrap();
        assert_eq!(watcher.poll(), ThemeMode::Light);

        fs::write(&path, "dark\n").unwrap();
        assert_eq!(watcher.poll(), ThemeMode::Dark);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn theme_mode_path_prefers_xdg_then_dot_cache() {
        let p1 = resolve_theme_mode_path(Some("/tmp/xdg-cache"), Some(Path::new("/Users/alice")));
        assert_eq!(p1, PathBuf::from("/tmp/xdg-cache/theme-mode"));

        let p2 = resolve_theme_mode_path(Some("   "), Some(Path::new("/Users/alice")));
        assert_eq!(p2, PathBuf::from("/Users/alice/.cache/theme-mode"));

        let p3 = resolve_theme_mode_path(None, Some(Path::new("/Users/alice")));
        assert_eq!(p3, PathBuf::from("/Users/alice/.cache/theme-mode"));
    }
}
