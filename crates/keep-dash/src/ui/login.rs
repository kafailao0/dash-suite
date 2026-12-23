//! Shared transparent Google Keep Login TUI built on `dash_ui::login`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::login::{render_login_modal, LoginField, LoginGuideLine, LoginModalSpec};
use dash_ui::terminal::HyperlinkRegistry;
use dash_ui::vi_input::{ViAction, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// Google EmbeddedSetup URL where users sign in to obtain an `oauth_token` cookie.
pub const KEEP_EMBEDDED_SETUP_URL: &str = "https://accounts.google.com/EmbeddedSetup";

/// Action emitted by [`KeepLoginModal::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepLoginAction {
    None,
    Close,
    Submit { email: String, token: String },
    OpenSetupUrl(String),
    CopySetupUrl(String),
}

/// Transparent floating Google Keep Sign-In modal sharing `dash_ui::login` chrome with `gmail-dash`.
#[derive(Debug, Clone)]
pub struct KeepLoginModal {
    pub open: bool,
    pub fields: [LoginField; 2],
    /// 0 = Google Email, 1 = OAuth / Master Token
    pub focused: usize,
    pub busy: bool,
    pub spinner_tick: usize,
    pub status: Option<String>,
    pub error: Option<String>,
}

impl Default for KeepLoginModal {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepLoginModal {
    pub fn new() -> Self {
        Self {
            open: false,
            fields: [
                LoginField::new("Google Email", "you@gmail.com"),
                LoginField::new("OAuth / Master Token", "oauth2_4/... or aas_et/...").masked(true),
            ],
            focused: 0,
            busy: false,
            spinner_tick: 0,
            status: None,
            error: None,
        }
    }

    /// Open the modal, optionally pre-filling a known email address, starting in Vi Insert mode.
    pub fn open_with_email(&mut self, email: Option<&str>) {
        if let Some(addr) = email {
            if !addr.trim().is_empty() {
                self.fields[0].set_value(addr.trim());
            }
        }
        self.fields[0].input_mut().set_mode(ViMode::Insert);
        self.fields[1].input_mut().set_mode(ViMode::Insert);
        self.focused = if self.fields[0].value().trim().is_empty() {
            0
        } else {
            1
        };
        self.busy = false;
        self.spinner_tick = 0;
        self.status = None;
        self.error = None;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.busy = false;
        self.status = None;
        self.error = None;
    }

    pub fn set_busy(&mut self, msg: impl Into<String>) {
        self.busy = true;
        self.error = None;
        self.status = Some(msg.into());
    }

    pub fn set_error(&mut self, err: impl Into<String>) {
        self.busy = false;
        self.status = None;
        self.error = Some(err.into());
    }

    pub fn tick(&mut self) {
        if self.busy {
            self.spinner_tick = self.spinner_tick.wrapping_add(1);
        }
    }

    pub fn active_vi_mode(&self) -> ViMode {
        self.fields[self.focused].input().mode()
    }

    pub fn handle_paste(&mut self, text: &str) {
        if !self.open || self.busy {
            return;
        }
        self.error = None;
        self.fields[self.focused].insert_str(text);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> KeepLoginAction {
        if !self.open {
            return KeepLoginAction::None;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // Ctrl-q closes the login modal anytime
        if ctrl && key.code == KeyCode::Char('q') {
            self.close();
            return KeepLoginAction::Close;
        }

        if self.busy {
            if key.code == KeyCode::Esc {
                self.close();
                return KeepLoginAction::Close;
            }
            return KeepLoginAction::None;
        }

        if ctrl {
            match key.code {
                KeyCode::Char('o') => {
                    return KeepLoginAction::OpenSetupUrl(KEEP_EMBEDDED_SETUP_URL.to_string());
                }
                KeyCode::Char('y') => {
                    return KeepLoginAction::CopySetupUrl(KEEP_EMBEDDED_SETUP_URL.to_string());
                }
                KeyCode::Char('r') => {
                    self.fields[1].toggle_reveal();
                    return KeepLoginAction::None;
                }
                KeyCode::Char('s') => {
                    return self.try_submit();
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.focused = 1 - self.focused;
                self.fields[self.focused]
                    .input_mut()
                    .set_mode(ViMode::Insert);
                return KeepLoginAction::None;
            }
            _ => {}
        }

        match self.fields[self.focused].input_mut().handle_key(key) {
            ViAction::Submit => {
                if self.focused == 0 && self.fields[1].value().trim().is_empty() {
                    self.focused = 1;
                    self.fields[1].input_mut().set_mode(ViMode::Insert);
                    KeepLoginAction::None
                } else {
                    self.try_submit()
                }
            }
            ViAction::Escape => {
                self.close();
                KeepLoginAction::Close
            }
            ViAction::Handled => {
                self.error = None;
                KeepLoginAction::None
            }
            ViAction::Ignored => KeepLoginAction::None,
        }
    }

    fn try_submit(&mut self) -> KeepLoginAction {
        let email = self.fields[0].value().trim().to_string();
        let token = self.fields[1].value().trim().to_string();

        if email.is_empty() {
            self.focused = 0;
            self.fields[0].input_mut().set_mode(ViMode::Insert);
            self.error = Some("Please enter your Google Email.".to_string());
            return KeepLoginAction::None;
        }
        if token.is_empty() {
            self.focused = 1;
            self.fields[1].input_mut().set_mode(ViMode::Insert);
            self.error = Some(
                "Please paste your oauth_token cookie or aas_et/... master token.".to_string(),
            );
            return KeepLoginAction::None;
        }

        self.set_busy("Signing in to Google Keep...");
        KeepLoginAction::Submit { email, token }
    }

    /// Render the transparent Google Keep Login modal using `dash_ui::login::render_login_modal`.
    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }

        let guide_lines = [
            LoginGuideLine::with_link(
                "1. Sign in at ",
                "EmbeddedSetup",
                KEEP_EMBEDDED_SETUP_URL,
                " (Ctrl-o open · Ctrl-y copy).",
            ),
            LoginGuideLine::text(
                "2. Copy oauth_token cookie from DevTools -> Cookies (or aas_et/...).",
            ),
        ];

        let hints: [(&str, &str); 6] = [
            ("Enter", "Login"),
            ("Tab", "Next"),
            ("Ctrl-r", "Show"),
            ("Ctrl-o", "Open"),
            ("Ctrl-y", "Copy"),
            ("Esc", "Close"),
        ];

        let spec = LoginModalSpec {
            title: " Google Keep Sign-In ",
            subtitle: Some("Authenticate your Google Keep adapter to sync notes & checklists."),
            guide_lines: &guide_lines,
            fields: &self.fields,
            focused_field: if self.busy { None } else { Some(self.focused) },
            extra_lines: &[],
            status: self.status.as_deref(),
            busy: self.busy,
            spinner_idx: self.spinner_tick,
            error: self.error.as_deref(),
            hints: &hints,
        };

        render_login_modal(area, buf, &spec, hyperlinks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn login_modal_renders_transparent_registers_osc8_link_and_masks_token() {
        let mut modal = KeepLoginModal::new();
        modal.open_with_email(Some("user@example.com"));
        modal.handle_paste("oauth2_4/secret-cookie");

        assert_eq!(modal.fields[0].value(), "user@example.com");
        assert_eq!(modal.fields[1].value(), "oauth2_4/secret-cookie");
        assert!(modal.fields[1].masked);
        assert!(!modal.fields[1].revealed);
        assert!(modal.fields[1].display_value().chars().all(|c| c == '•'));

        let area = Rect::new(0, 0, 88, 26);
        let mut buf = Buffer::empty(area);
        let mut hyperlinks = HyperlinkRegistry::new();

        let cursor = modal.render(area, &mut buf, &mut hyperlinks);
        assert!(cursor.is_some());

        // EmbeddedSetup OSC 8 link must be registered
        assert_eq!(hyperlinks.urls(), &[KEEP_EMBEDDED_SETUP_URL.to_string()]);

        // Every cell must have transparent Color::Reset background
        for y in 0..area.height {
            for x in 0..area.width {
                assert_eq!(
                    buf[(x, y)].bg,
                    Color::Reset,
                    "expected transparent bg at ({x}, {y})"
                );
            }
        }

        // Token must not appear in cleartext before reveal
        let screen: String = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("Google Keep Sign-In"));
        assert!(screen.contains("EmbeddedSetup"));
        assert!(screen.contains("(or aas_et/...)."));
        assert!(screen.contains("Esc Close"));
        assert!(!screen.contains("secret-cookie"));

        // Ctrl-r toggles reveal
        let act = modal.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(act, KeepLoginAction::None);
        assert!(modal.fields[1].revealed);
        assert_eq!(modal.fields[1].display_value(), "oauth2_4/secret-cookie");
    }

    #[test]
    fn login_modal_navigation_submit_and_vi_escape_flow() {
        let mut modal = KeepLoginModal::new();
        modal.open_with_email(None);
        assert_eq!(modal.focused, 0);
        assert_eq!(modal.active_vi_mode(), ViMode::Insert);

        modal.handle_paste("alice@example.com");
        // Enter on field 0 when token is empty advances to field 1
        let act = modal.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(act, KeepLoginAction::None);
        assert_eq!(modal.focused, 1);

        // Ctrl-o & Ctrl-y return URL actions
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            KeepLoginAction::OpenSetupUrl(KEEP_EMBEDDED_SETUP_URL.to_string())
        );
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            KeepLoginAction::CopySetupUrl(KEEP_EMBEDDED_SETUP_URL.to_string())
        );

        // Esc in Insert -> Normal, then Esc in Normal -> Close
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            KeepLoginAction::None
        );
        assert_eq!(modal.active_vi_mode(), ViMode::Normal);
        assert!(modal.open);
        assert_eq!(
            modal.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            KeepLoginAction::Close
        );
        assert!(!modal.open);

        // Re-open, fill token, and submit with Ctrl-s
        modal.open_with_email(Some("alice@example.com"));
        modal.handle_paste("aas_et/test-master-token");
        let submit = modal.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(
            submit,
            KeepLoginAction::Submit {
                email: "alice@example.com".to_string(),
                token: "aas_et/test-master-token".to_string(),
            }
        );
        assert!(modal.busy);
    }
}
