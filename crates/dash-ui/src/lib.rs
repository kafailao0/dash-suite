//! Reusable TUI component library for the `dash-suite` applications.
//!
//! Provides:
//! - [`theme`]: Catppuccin Mocha/Latte palette, custom tints, `ThemeWatcher`, and buffer remapping.
//! - [`footer`]: 2-row dynamic status + context-sensitive key-hint footer with toasts.
//! - [`vi_input`]: Reusable single-line and multi-line Vi-modal text input widget.
//! - [`modals`]: Searchable Help, Exit/Restart, Discard Changes, and Link Picker modals.
//! - [`cross_dash`]: Shared Google Workspace URL classification and cross-dash launcher helpers.
//! - [`ai`]: Shared `agy` CLI runner, streaming NDJSON parser, `q` AI chord bar, intent modal, and `AgyModal`.
//! - [`terminal`]: OSC 8 hyperlinks, OSC 52 clipboard, OSC 1337 user vars, Kitty graphics,
//!   external `$EDITOR` suspend/restore, and signal/panic terminal restoration.

pub mod ai;
pub mod cross_dash;
pub mod focus;
pub mod footer;
pub mod login;
pub mod modals;
pub mod terminal;
pub mod theme;
pub mod vi_input;
