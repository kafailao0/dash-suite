//! Guided 2-step OAuth 2.0 Login Wizard built on the shared `dash_ui::login` chrome.
//! Supports smart JSON credential paste, clickable OSC 8 Google Cloud Console & Sign-In links,
//! optional scope toggles, and manual redirect URL paste (no `scp` or `ssh -L` required).

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::login::{render_login_modal, LoginField, LoginGuideLine, LoginModalSpec};
use dash_ui::terminal::{copy_to_clipboard, HyperlinkRegistry};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line, Span};

use crate::auth::parse_client_credentials_json;

pub const URL_ENABLE_GMAIL_API: &str =
    "https://console.cloud.google.com/apis/library/gmail.googleapis.com";
pub const URL_CREATE_CREDENTIALS: &str = "https://console.cloud.google.com/apis/credentials";
pub const URL_TEST_USERS: &str = "https://console.cloud.google.com/auth/audience";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoginStep {
    #[default]
    Credentials,
    Authorize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialField {
    #[default]
    ClientId,
    ClientSecret,
    FilePath,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AuthSessionStatus {
    #[default]
    Starting,
    Waiting {
        auth_url: String,
        ssh_tunnel_cmd: String,
        port: u16,
    },
    Exchanging,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginModalAction {
    None,
    Close,
    SavePairAndStart {
        client_id: String,
        client_secret: String,
    },
    SaveJsonAndStart(String),
    SavePathAndStart(PathBuf),
    ToggleScopes {
        calendar: bool,
        drive: bool,
        contacts: bool,
        filters: bool,
    },
    BackToCredentials,
    RestartSession,
    SubmitRedirect(String),
    CopyAuthUrl(String),
    OpenAuthUrl(String),
}

#[derive(Debug, Clone)]
pub struct LoginModal {
    pub open: bool,
    pub step: LoginStep,
    pub use_file_path: bool,
    pub cred_field: CredentialField,
    pub client_id: LoginField,
    pub client_secret: LoginField,
    pub path_input: LoginField,
    pub redirect_input: LoginField,

    pub enable_calendar: bool,
    pub enable_drive: bool,
    pub enable_contacts: bool,
    pub enable_filters: bool,

    pub session: AuthSessionStatus,
    pub status_note: Option<String>,
    pub error: Option<String>,
    pub spinner_tick: usize,
}

impl Default for LoginModal {
    fn default() -> Self {
        Self {
            open: false,
            step: LoginStep::Credentials,
            use_file_path: false,
            cred_field: CredentialField::ClientId,
            client_id: LoginField::new(
                "Client ID",
                "1234567890-abc.apps.googleusercontent.com (or paste JSON)",
            ),
            client_secret: LoginField::new("Client Secret", "GOCSPX-...").masked(true),
            path_input: LoginField::new("Secret JSON Path", "/path/to/client_secret.json"),
            redirect_input: LoginField::new(
                "Redirect URL",
                "Paste http://127.0.0.1:8765/?state=...&code=... here",
            ),
            enable_calendar: false,
            enable_drive: false,
            enable_contacts: false,
            enable_filters: false,
            session: AuthSessionStatus::Starting,
            status_note: None,
            error: None,
            spinner_tick: 0,
        }
    }
}

impl LoginModal {
    pub fn open_wizard(
        &mut self,
        secret_path: String,
        has_valid_credentials: bool,
        calendar: bool,
        drive: bool,
        contacts: bool,
        filters: bool,
    ) {
        self.open = true;
        self.use_file_path = false;
        self.cred_field = CredentialField::ClientId;
        self.client_secret.revealed = false;
        self.enable_calendar = calendar;
        self.enable_drive = drive;
        self.enable_contacts = contacts;
        self.enable_filters = filters;
        self.path_input.set_value(&secret_path);
        self.client_id.input_mut().clear();
        self.client_id.input_mut().set_mode(ViMode::Insert);
        self.client_secret.input_mut().clear();
        self.client_secret.input_mut().set_mode(ViMode::Insert);
        self.redirect_input.input_mut().clear();
        self.redirect_input.input_mut().set_mode(ViMode::Insert);
        self.status_note = None;
        self.error = None;

        if has_valid_credentials {
            self.step = LoginStep::Authorize;
            self.session = AuthSessionStatus::Starting;
        } else {
            self.step = LoginStep::Credentials;
            self.session = AuthSessionStatus::Starting;
        }
    }

    pub fn enter_step_authorize(&mut self) {
        self.step = LoginStep::Authorize;
        self.session = AuthSessionStatus::Starting;
        self.redirect_input.input_mut().clear();
        self.redirect_input.input_mut().set_mode(ViMode::Insert);
        self.error = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
        self.status_note = None;
    }

    pub fn tick(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub fn active_vi_mode(&self) -> Option<ViMode> {
        if !self.open {
            return None;
        }
        match self.step {
            LoginStep::Credentials => match self.cred_field {
                CredentialField::ClientId => Some(self.client_id.input().mode()),
                CredentialField::ClientSecret => Some(self.client_secret.input().mode()),
                CredentialField::FilePath => Some(self.path_input.input().mode()),
            },
            LoginStep::Authorize => Some(self.redirect_input.input().mode()),
        }
    }

    /// Handle bracketed paste (`Event::Paste`) into the active wizard field.
    pub fn handle_paste(&mut self, text: &str) -> LoginModalAction {
        if !self.open {
            return LoginModalAction::None;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return LoginModalAction::None;
        }
        self.error = None;

        match self.step {
            LoginStep::Credentials => {
                // Smart paste: detect a pasted Google OAuth client_secret.json blob
                if trimmed.starts_with('{') {
                    match parse_client_credentials_json(trimmed) {
                        Ok(creds) => {
                            self.use_file_path = false;
                            self.client_id.set_value(&creds.client_id);
                            self.client_secret.set_value(&creds.client_secret);
                            self.status_note = Some(
                                "Parsed Google OAuth JSON credentials — saving & continuing..."
                                    .to_string(),
                            );
                            return LoginModalAction::SaveJsonAndStart(trimmed.to_string());
                        }
                        Err(err) => {
                            self.error = Some(format!("Invalid OAuth JSON pasted: {err}"));
                            return LoginModalAction::None;
                        }
                    }
                }

                match self.cred_field {
                    CredentialField::ClientId => {
                        self.client_id.input_mut().set_mode(ViMode::Insert);
                        self.client_id.insert_str(trimmed);
                    }
                    CredentialField::ClientSecret => {
                        self.client_secret.input_mut().set_mode(ViMode::Insert);
                        self.client_secret.insert_str(trimmed);
                    }
                    CredentialField::FilePath => {
                        self.path_input.input_mut().set_mode(ViMode::Insert);
                        self.path_input.insert_str(trimmed);
                    }
                }
                LoginModalAction::None
            }
            LoginStep::Authorize => {
                self.redirect_input.input_mut().set_mode(ViMode::Insert);
                self.redirect_input.insert_str(trimmed);
                LoginModalAction::None
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LoginModalAction {
        if !self.open {
            return LoginModalAction::None;
        }

        // Ctrl-q closes the wizard from anywhere
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
            self.close();
            return LoginModalAction::Close;
        }

        match self.step {
            LoginStep::Credentials => self.handle_credentials_key(key),
            LoginStep::Authorize => self.handle_authorize_key(key),
        }
    }

    fn handle_credentials_key(&mut self, key: KeyEvent) -> LoginModalAction {
        let is_normal = self.active_vi_mode() == Some(ViMode::Normal);

        // Alt-1/2/3/4 (or 1/2/3/4 in Normal mode) toggles optional scopes
        let scope_digit = if key.modifiers.contains(KeyModifiers::ALT) || is_normal {
            match key.code {
                KeyCode::Char('1') => Some(1),
                KeyCode::Char('2') => Some(2),
                KeyCode::Char('3') => Some(3),
                KeyCode::Char('4') => Some(4),
                _ => None,
            }
        } else {
            None
        };
        if let Some(d) = scope_digit {
            match d {
                1 => self.enable_calendar = !self.enable_calendar,
                2 => self.enable_drive = !self.enable_drive,
                3 => self.enable_contacts = !self.enable_contacts,
                4 => self.enable_filters = !self.enable_filters,
                _ => {}
            }
            return LoginModalAction::ToggleScopes {
                calendar: self.enable_calendar,
                drive: self.enable_drive,
                contacts: self.enable_contacts,
                filters: self.enable_filters,
            };
        }

        // Ctrl-p (or 'p' in Normal mode) toggles File Path mode
        if (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p'))
            || (is_normal && key.code == KeyCode::Char('p'))
        {
            self.use_file_path = !self.use_file_path;
            self.cred_field = if self.use_file_path {
                CredentialField::FilePath
            } else {
                CredentialField::ClientId
            };
            self.error = None;
            return LoginModalAction::None;
        }

        // Ctrl-r toggles revealing Client Secret
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            self.client_secret.toggle_reveal();
            return LoginModalAction::None;
        }

        // Ctrl-s submits credentials
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            return self.submit_credentials();
        }

        // Tab / Shift-Tab switches between Client ID and Client Secret
        if !self.use_file_path && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            self.cred_field = match self.cred_field {
                CredentialField::ClientId => CredentialField::ClientSecret,
                CredentialField::ClientSecret | CredentialField::FilePath => {
                    CredentialField::ClientId
                }
            };
            return LoginModalAction::None;
        }

        let action = match self.cred_field {
            CredentialField::ClientId => self.client_id.input_mut().handle_key(key),
            CredentialField::ClientSecret => self.client_secret.input_mut().handle_key(key),
            CredentialField::FilePath => self.path_input.input_mut().handle_key(key),
        };

        match action {
            ViAction::Submit => {
                if !self.use_file_path
                    && self.cred_field == CredentialField::ClientId
                    && self.client_secret.value().trim().is_empty()
                {
                    let id_text = self.client_id.value().to_string();
                    if id_text.trim().starts_with('{') {
                        return self.handle_paste(&id_text);
                    }
                    self.cred_field = CredentialField::ClientSecret;
                    self.client_secret.input_mut().set_mode(ViMode::Insert);
                    return LoginModalAction::None;
                }
                self.submit_credentials()
            }
            ViAction::Escape => {
                self.close();
                LoginModalAction::Close
            }
            ViAction::Handled | ViAction::Ignored => LoginModalAction::None,
        }
    }

    fn submit_credentials(&mut self) -> LoginModalAction {
        self.error = None;
        if self.use_file_path {
            let p = self.path_input.value().trim().to_string();
            if p.is_empty() {
                self.error = Some("Enter a path to client_secret.json".to_string());
                return LoginModalAction::None;
            }
            return LoginModalAction::SavePathAndStart(PathBuf::from(p));
        }

        let id = self.client_id.value().trim().to_string();
        if id.starts_with('{') {
            return self.handle_paste(&id);
        }
        let secret = self.client_secret.value().trim().to_string();
        if id.is_empty() || secret.is_empty() {
            self.error = Some("Both Client ID and Client Secret are required".to_string());
            return LoginModalAction::None;
        }
        LoginModalAction::SavePairAndStart {
            client_id: id,
            client_secret: secret,
        }
    }

    fn handle_authorize_key(&mut self, key: KeyEvent) -> LoginModalAction {
        let is_normal = self.redirect_input.input().mode() == ViMode::Normal;

        // Ctrl-b returns to Step 1 (Credentials)
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('b') {
            self.step = LoginStep::Credentials;
            self.error = None;
            self.status_note = None;
            return LoginModalAction::BackToCredentials;
        }

        // Ctrl-r restarts OAuth session (fresh link/listener)
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
            self.error = None;
            self.session = AuthSessionStatus::Starting;
            return LoginModalAction::RestartSession;
        }

        // Ctrl-o (or 'o' in Normal mode) opens Google Sign-In URL
        if (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o'))
            || (is_normal && key.code == KeyCode::Char('o'))
        {
            if let AuthSessionStatus::Waiting { ref auth_url, .. } = self.session {
                return LoginModalAction::OpenAuthUrl(auth_url.clone());
            }
            return LoginModalAction::None;
        }

        // Ctrl-y (or 'y' in Normal mode) copies Google Sign-In URL
        if (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('y'))
            || (is_normal && key.code == KeyCode::Char('y'))
        {
            if let AuthSessionStatus::Waiting { ref auth_url, .. } = self.session {
                let url = auth_url.clone();
                let _ = copy_to_clipboard(&url);
                return LoginModalAction::CopyAuthUrl(url);
            }
            return LoginModalAction::None;
        }

        match self.redirect_input.input_mut().handle_key(key) {
            ViAction::Submit => {
                let pasted = self.redirect_input.value().trim().to_string();
                if pasted.is_empty() {
                    self.error = Some(
                        "Paste the browser redirect URL (or authorization code) first".to_string(),
                    );
                    return LoginModalAction::None;
                }
                self.error = None;
                self.session = AuthSessionStatus::Exchanging;
                LoginModalAction::SubmitRedirect(pasted)
            }
            ViAction::Escape => {
                self.close();
                LoginModalAction::Close
            }
            ViAction::Handled | ViAction::Ignored => LoginModalAction::None,
        }
    }

    /// Render the transparent 2-step LoginModal centered in `area` via `dash_ui::login`.
    /// Returns optional cursor `(x, y)` for the focused input.
    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }

        match self.step {
            LoginStep::Credentials => self.render_step_credentials(area, buf, hyperlinks),
            LoginStep::Authorize => self.render_step_authorize(area, buf, hyperlinks),
        }
    }

    fn render_step_credentials(
        &self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        let guide_lines = vec![
            LoginGuideLine::with_link(
                "1. ",
                "Enable Gmail API",
                URL_ENABLE_GMAIL_API,
                " in Google Cloud Console",
            ),
            LoginGuideLine::with_link(
                "2. ",
                "Create Desktop OAuth Client",
                URL_CREATE_CREDENTIALS,
                " (Desktop App)",
            ),
            LoginGuideLine::with_link(
                "3. ",
                "Add your Gmail under Test users",
                URL_TEST_USERS,
                " (OAuth Audience)",
            ),
        ];

        let (fields, focused_field) = if self.use_file_path {
            (vec![self.path_input.clone()], Some(0))
        } else {
            let idx = match self.cred_field {
                CredentialField::ClientSecret => 1,
                CredentialField::ClientId | CredentialField::FilePath => 0,
            };
            (
                vec![self.client_id.clone(), self.client_secret.clone()],
                Some(idx),
            )
        };

        let scope_toggle = |num: &str, label: &str, on: bool| -> Vec<Span<'static>> {
            let mark = if on { "[x]" } else { "[ ]" };
            let mstyle = if on {
                theme::success_style()
                    .bg(Color::Reset)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme::muted_style().bg(Color::Reset)
            };
            vec![
                Span::styled(mark, mstyle),
                Span::styled(format!(" {label}"), theme::text_style().bg(Color::Reset)),
                Span::styled(
                    format!(" (Alt-{num})  "),
                    theme::muted_style().bg(Color::Reset),
                ),
            ]
        };
        let mut scope_spans = vec![Span::styled(
            "Scopes: ",
            theme::muted_style().bg(Color::Reset),
        )];
        scope_spans.extend(scope_toggle("1", "Calendar", self.enable_calendar));
        scope_spans.extend(scope_toggle("2", "Drive", self.enable_drive));
        scope_spans.extend(scope_toggle("3", "Contacts", self.enable_contacts));
        scope_spans.extend(scope_toggle("4", "Filters", self.enable_filters));
        let extra_lines = vec![Line::from(scope_spans)];

        let path_toggle_label = if self.use_file_path {
            "ID/Secret"
        } else {
            "File Path"
        };
        let hints = [
            ("Tab", "Field"),
            ("Enter", "Continue"),
            ("Ctrl-p", path_toggle_label),
            ("Ctrl-r", "Show Secret"),
            ("Esc", "Close"),
        ];

        let spec = LoginModalSpec {
            title: " Gmail Sign-In — Step 1 of 2: Google OAuth Credentials ",
            subtitle: Some(
                "Paste Client ID & Secret below, OR paste the entire client_secret.json blob.",
            ),
            guide_lines: &guide_lines,
            fields: &fields,
            focused_field,
            extra_lines: &extra_lines,
            status: self.status_note.as_deref(),
            busy: false,
            spinner_idx: self.spinner_tick,
            error: self.error.as_deref(),
            hints: &hints,
        };

        render_login_modal(area, buf, &spec, hyperlinks)
    }

    fn render_step_authorize(
        &self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        let mut guide_lines = Vec::new();
        let mut fields = Vec::new();
        let mut focused_field = None;
        let status_owned: String;
        let status_opt: Option<&str>;
        let busy: bool;

        match &self.session {
            AuthSessionStatus::Starting => {
                status_owned = "Preparing OAuth 2.0 sign-in session...".to_string();
                status_opt = Some(&status_owned);
                busy = true;
            }
            AuthSessionStatus::Exchanging => {
                status_owned = "Exchanging authorization code for OAuth token...".to_string();
                status_opt = Some(&status_owned);
                busy = true;
            }
            AuthSessionStatus::Waiting { auth_url, port, .. } => {
                guide_lines.push(LoginGuideLine::with_link(
                    "1. ",
                    "Click here or press Ctrl-o to open Google Sign-In",
                    auth_url.clone(),
                    "",
                ));
                guide_lines.push(LoginGuideLine::text(format!(
                    "2. Browser redirects to http://127.0.0.1:{port}/?code=... (\"can't be reached\" is normal!)"
                )));
                guide_lines.push(LoginGuideLine::text(
                    "3. Copy that URL from your browser address bar, paste below, and press Enter.",
                ));
                fields.push(self.redirect_input.clone());
                focused_field = Some(0);
                status_owned = format!("Also listening on 127.0.0.1:{port} if running locally");
                status_opt = Some(&status_owned);
                busy = true;
            }
        }

        let hints = [
            ("Enter", "Submit URL"),
            ("Ctrl-y", "Copy Link"),
            ("Ctrl-o", "Open"),
            ("Ctrl-b", "Credentials"),
            ("Esc", "Close"),
        ];

        let spec = LoginModalSpec {
            title: " Gmail Sign-In — Step 2 of 2: Authorize & Paste Redirect ",
            subtitle: Some(
                "No ssh -L needed! Open Google Sign-In, then paste the redirected address bar URL.",
            ),
            guide_lines: &guide_lines,
            fields: &fields,
            focused_field,
            extra_lines: &[],
            status: status_opt,
            busy,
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

    #[test]
    fn login_wizard_renders_transparent_and_registers_osc8_links() {
        let mut modal = LoginModal::default();
        modal.open_wizard(
            "/tmp/missing.json".to_string(),
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(modal.step, LoginStep::Credentials);

        // Alt-4 toggles Gmail Filters scope
        let toggle_act = modal.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::ALT));
        assert_eq!(
            toggle_act,
            LoginModalAction::ToggleScopes {
                calendar: false,
                drive: false,
                contacts: false,
                filters: true,
            }
        );
        assert!(modal.enable_filters);

        let mut buf = Buffer::empty(Rect::new(0, 0, 90, 26));
        let mut reg = HyperlinkRegistry::new();
        let cursor = modal.render(buf.area, &mut buf, &mut reg);
        assert!(cursor.is_some());
        // Step 1 registers all 3 Google Cloud Console links (Gmail API, Credentials, Test users)
        assert_eq!(reg.len(), 3);
        assert_eq!(buf[(45, 13)].bg, Color::Reset);

        // Smart JSON paste parses and triggers SaveJsonAndStart
        let json = r#"{"installed":{"client_id":"cid-123","client_secret":"sec-456"}}"#;
        let act = modal.handle_paste(json);
        assert_eq!(act, LoginModalAction::SaveJsonAndStart(json.to_string()));
        assert_eq!(modal.client_id.value(), "cid-123");
        assert_eq!(modal.client_secret.value(), "sec-456");

        // Step 2 renders transparent with clickable auth URL
        modal.enter_step_authorize();
        modal.session = AuthSessionStatus::Waiting {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth?client_id=cid-123".to_string(),
            ssh_tunnel_cmd: "ssh -L 8765:127.0.0.1:8765 host".to_string(),
            port: 8765,
        };
        reg.clear();
        let cursor2 = modal.render(buf.area, &mut buf, &mut reg);
        assert!(cursor2.is_some());
        assert_eq!(reg.len(), 1);
        assert_eq!(buf[(45, 13)].bg, Color::Reset);
    }
}
