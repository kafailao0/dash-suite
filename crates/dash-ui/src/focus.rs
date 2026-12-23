//! Focus-aware cursor blinking and dynamic sync-interval helpers.

use std::time::{Duration, Instant};

/// Interval at which the virtual/soft cursor toggles visibility while the terminal is focused.
pub const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// Window after the last user key interaction during which a focused app uses the faster
/// active sync cadence before falling back to the idle sync cadence.
pub const ACTIVE_INTERACTION_WINDOW: Duration = Duration::from_secs(300);

/// Tracks terminal focus state, cursor blink visibility, and recent user interaction.
#[derive(Debug, Clone)]
pub struct FocusState {
    pub is_focused: bool,
    pub cursor_visible: bool,
    pub last_blink_toggle: Instant,
    pub last_interaction: Instant,
}

impl Default for FocusState {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusState {
    /// Create a new `FocusState` starting focused with a visible cursor.
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            is_focused: true,
            cursor_visible: true,
            last_blink_toggle: now,
            last_interaction: now,
        }
    }

    /// Record a terminal `FocusGained` event: mark focused, show cursor, and refresh interaction.
    pub fn on_focus_gained(&mut self) {
        let now = Instant::now();
        self.is_focused = true;
        self.cursor_visible = true;
        self.last_blink_toggle = now;
        self.last_interaction = now;
    }

    /// Record a terminal `FocusLost` event: mark unfocused and hide cursor.
    pub fn on_focus_lost(&mut self) {
        self.is_focused = false;
        self.cursor_visible = false;
    }

    /// Record a user key interaction: refresh interaction timestamp and reset cursor visible.
    pub fn on_key_interaction(&mut self) {
        let now = Instant::now();
        self.last_interaction = now;
        self.cursor_visible = true;
        self.last_blink_toggle = now;
    }

    /// Advance cursor blink state using `Instant::now()`.
    pub fn tick(&mut self) {
        self.tick_at(Instant::now());
    }

    /// Deterministic blink tick helper for a given `now` instant.
    pub fn tick_at(&mut self, now: Instant) {
        if !self.is_focused {
            self.cursor_visible = false;
            return;
        }
        if now.saturating_duration_since(self.last_blink_toggle) >= CURSOR_BLINK_INTERVAL {
            self.cursor_visible = !self.cursor_visible;
            self.last_blink_toggle = now;
        }
    }

    /// Compute the effective background sync interval given `focused_active` and `unfocused_idle`
    /// cadences.
    pub fn sync_interval(&self, focused_active: Duration, unfocused_idle: Duration) -> Duration {
        dynamic_sync_interval(
            self.is_focused,
            self.last_interaction,
            focused_active,
            unfocused_idle,
        )
    }
}

/// Pure helper computing the dynamic sync interval from focus state and idle elapsed time.
///
/// Returns `focused_active` when `is_focused && idle_elapsed < ACTIVE_INTERACTION_WINDOW`,
/// otherwise `unfocused_idle`.
pub fn dynamic_sync_interval_for_elapsed(
    is_focused: bool,
    idle_elapsed: Duration,
    focused_active: Duration,
    unfocused_idle: Duration,
) -> Duration {
    if is_focused && idle_elapsed < ACTIVE_INTERACTION_WINDOW {
        focused_active
    } else {
        unfocused_idle
    }
}

/// Compute the dynamic sync interval from focus state and `last_interaction`.
///
/// Returns `focused_active` when `is_focused && last_interaction.elapsed() < ACTIVE_INTERACTION_WINDOW`,
/// otherwise `unfocused_idle`.
pub fn dynamic_sync_interval(
    is_focused: bool,
    last_interaction: Instant,
    focused_active: Duration,
    unfocused_idle: Duration,
) -> Duration {
    dynamic_sync_interval_for_elapsed(
        is_focused,
        last_interaction.elapsed(),
        focused_active,
        unfocused_idle,
    )
}

/// Deterministic helper checking whether a focus-gain event should trigger an immediate sync.
pub fn should_sync_on_focus_gain_at(
    last_sync: Option<Instant>,
    now: Instant,
    min_stale: Duration,
) -> bool {
    match last_sync {
        None => true,
        Some(prev) => now.saturating_duration_since(prev) >= min_stale,
    }
}

/// Check whether a focus-gain event should trigger an immediate sync (returns `true` if
/// `last_sync` is `None` or at least `min_stale` has elapsed since `last_sync`).
pub fn should_sync_on_focus_gain(last_sync: Option<Instant>, min_stale: Duration) -> bool {
    should_sync_on_focus_gain_at(last_sync, Instant::now(), min_stale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_state_transitions_and_blink_tick() {
        let mut state = FocusState::new();
        assert!(state.is_focused);
        assert!(state.cursor_visible);

        let base = state.last_blink_toggle;
        // Before 500ms: no toggle
        state.tick_at(base + Duration::from_millis(250));
        assert!(state.cursor_visible);

        // At 500ms: toggles to false
        state.tick_at(base + CURSOR_BLINK_INTERVAL);
        assert!(!state.cursor_visible);

        // Next 500ms: toggles back to true
        state.tick_at(base + CURSOR_BLINK_INTERVAL * 2);
        assert!(state.cursor_visible);

        // Focus lost hides cursor and suppresses blink
        state.on_focus_lost();
        assert!(!state.is_focused);
        assert!(!state.cursor_visible);
        state.tick_at(base + CURSOR_BLINK_INTERVAL * 4);
        assert!(!state.cursor_visible);

        // Focus gained restores focus & cursor visibility
        state.on_focus_gained();
        assert!(state.is_focused);
        assert!(state.cursor_visible);

        // Key interaction resets cursor to visible
        state.cursor_visible = false;
        state.on_key_interaction();
        assert!(state.cursor_visible);
    }

    #[test]
    fn dynamic_sync_interval_switches_between_active_and_idle() {
        let active = Duration::from_secs(30);
        let idle = Duration::from_secs(300);

        // Focused + recently interacted -> active interval
        assert_eq!(
            dynamic_sync_interval_for_elapsed(true, Duration::from_secs(10), active, idle),
            active
        );

        // Focused + idle >= 5 min -> idle interval
        assert_eq!(
            dynamic_sync_interval_for_elapsed(true, ACTIVE_INTERACTION_WINDOW, active, idle),
            idle
        );

        // Unfocused + recently interacted -> idle interval
        assert_eq!(
            dynamic_sync_interval_for_elapsed(false, Duration::from_secs(5), active, idle),
            idle
        );
    }

    #[test]
    fn should_sync_on_focus_gain_checks_staleness() {
        let now = Instant::now();
        let min_stale = Duration::from_secs(15);

        assert!(should_sync_on_focus_gain_at(None, now, min_stale));
        assert!(!should_sync_on_focus_gain_at(
            Some(now - Duration::from_secs(5)),
            now,
            min_stale
        ));
        assert!(should_sync_on_focus_gain_at(
            Some(now - Duration::from_secs(15)),
            now,
            min_stale
        ));
        assert!(should_sync_on_focus_gain_at(
            Some(now - Duration::from_secs(60)),
            now,
            min_stale
        ));
    }
}
