//! Guided 2-step Google Workspace OAuth 2.0 Login Wizard built on `dash_ui::login`.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_auth::parse_client_credentials_json;
use dash_ui::login::{render_login_modal, LoginField, LoginGuideLine, LoginModalSpec};
use dash_ui::terminal::{copy_to_clipboard, HyperlinkRegistry};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line, Span};

pub const URL_ENABLE_APIS: &str =
    "https://console.cloud.google.com/apis/library/docs.googleapis.com";
pub const URL_CREATE_CREDENTIALS: &str = "https://console.cloud.google.com/apis/credentials";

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
            path_input: LoginField::new(
                "Secret JSON Path",
                "~/.config/dash-suite/google/client_secret.json",
            ),
            redirect_input: LoginField::new(
                "Redirect URL",
                "Paste http://127.0.0.1:8765/?state=...&code=... here",
            ),
            session: AuthSessionStatus::Starting,
            status_note: None,
            error: None,
            spinner_tick: 0,
        }
    }
}

impl LoginModal {
    pub fn open_for_state(&mut self, has_client_secret: bool, existing_secret_path: Option<&str>) {
        self.open = true;
        self.error = None;
        self.status_note = None;
        self.spinner_tick = 0;
        self.client_secret.revealed = false;
        self.redirect_input.input_mut().clear();
        self.redirect_input.input_mut().set_mode(ViMode::Insert);

        if let Some(p) = existing_secret_path {
            self.path_input.set_value(p);
        }

        if has_client_secret {
            self.step = LoginStep::Authorize;
            self.session = AuthSessionStatus::Starting;
        } else {
            self.step = LoginStep::Credentials;
            self.use_file_path = false;
            self.cred_field = CredentialField::ClientId;
            self.client_id.input_mut().set_mode(ViMode::Insert);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
        self.status_note = None;
    }

    pub fn tick(&mut self) {
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
    }

    pub fn handle_paste(&mut self, pasted: &str) -> LoginModalAction {
        let trimmed = pasted.trim();
        if trimmed.is_empty() {
            return LoginModalAction::None;
        }
        self.error = None;
        match self.step {
            LoginStep::Credentials => {
                if !self.use_file_path
                    && trimmed.starts_with('{')
                    && parse_client_credentials_json(trimmed).is_ok()
                {
                    return LoginModalAction::SaveJsonAndStart(trimmed.to_string());
                }
                match self.cred_field {
                    CredentialField::ClientId => self.client_id.insert_str(trimmed),
                    CredentialField::ClientSecret => self.client_secret.insert_str(trimmed),
                    CredentialField::FilePath => self.path_input.insert_str(trimmed),
                }
                LoginModalAction::None
            }
            LoginStep::Authorize => {
                self.redirect_input.insert_str(trimmed);
                if trimmed.contains("code=") && trimmed.contains("state=") {
                    let val = self.redirect_input.value().trim().to_string();
                    self.session = AuthSessionStatus::Exchanging;
                    return LoginModalAction::SubmitRedirect(val);
                }
                LoginModalAction::None
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LoginModalAction {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return LoginModalAction::Close;
        }

        match self.step {
            LoginStep::Credentials => self.handle_credentials_key(key),
            LoginStep::Authorize => self.handle_authorize_key(key),
        }
    }

    fn handle_credentials_key(&mut self, key: KeyEvent) -> LoginModalAction {
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            if !self.use_file_path {
                self.cred_field = match self.cred_field {
                    CredentialField::ClientId => CredentialField::ClientSecret,
                    CredentialField::ClientSecret => CredentialField::ClientId,
                    CredentialField::FilePath => CredentialField::ClientId,
                };
            }
            return LoginModalAction::None;
        }

        if key.code == KeyCode::Char('f') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.use_file_path = !self.use_file_path;
            self.cred_field = if self.use_file_path {
                CredentialField::FilePath
            } else {
                CredentialField::ClientId
            };
            self.error = None;
            return LoginModalAction::None;
        }

        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.client_secret.toggle_reveal();
            return LoginModalAction::None;
        }

        if key.code == KeyCode::Esc {
            let active_mode = self.active_cred_field().input().mode();
            if active_mode == ViMode::Normal {
                return LoginModalAction::Close;
            }
        }

        if key.code == KeyCode::Enter {
            return self.submit_credentials();
        }

        let action = self.active_cred_field_mut().input_mut().handle_key(key);
        match action {
            ViAction::Submit => self.submit_credentials(),
            ViAction::Escape => LoginModalAction::Close,
            _ => LoginModalAction::None,
        }
    }

    fn submit_credentials(&mut self) -> LoginModalAction {
        self.error = None;
        if self.use_file_path {
            let raw = self.path_input.value().trim();
            if raw.is_empty() {
                self.error = Some("Enter the path to your downloaded client_secret.json".into());
                return LoginModalAction::None;
            }
            return LoginModalAction::SavePathAndStart(PathBuf::from(raw));
        }

        let id = self.client_id.value().trim().to_string();
        if id.starts_with('{') {
            if let Err(err) = parse_client_credentials_json(&id) {
                self.error = Some(format!("Invalid JSON: {err}"));
                return LoginModalAction::None;
            }
            return LoginModalAction::SaveJsonAndStart(id);
        }

        let secret = self.client_secret.value().trim().to_string();
        if id.is_empty() {
            self.error = Some("Client ID is required".into());
            self.cred_field = CredentialField::ClientId;
            return LoginModalAction::None;
        }
        if secret.is_empty() {
            self.cred_field = CredentialField::ClientSecret;
            self.error = Some("Client Secret is required".into());
            return LoginModalAction::None;
        }
        LoginModalAction::SavePairAndStart {
            client_id: id,
            client_secret: secret,
        }
    }

    fn handle_authorize_key(&mut self, key: KeyEvent) -> LoginModalAction {
        if key.code == KeyCode::Esc && self.redirect_input.input().mode() == ViMode::Normal {
            return LoginModalAction::Close;
        }

        if key.code == KeyCode::Char('o') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let AuthSessionStatus::Waiting { auth_url, .. } = &self.session {
                return LoginModalAction::OpenAuthUrl(auth_url.clone());
            }
            return LoginModalAction::None;
        }

        if key.code == KeyCode::Char('y') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let AuthSessionStatus::Waiting { auth_url, .. } = &self.session {
                let _ = copy_to_clipboard(auth_url);
                self.status_note = Some("Copied OAuth URL to clipboard".into());
                return LoginModalAction::CopyAuthUrl(auth_url.clone());
            }
            return LoginModalAction::None;
        }

        if key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.step = LoginStep::Credentials;
            self.error = None;
            return LoginModalAction::BackToCredentials;
        }

        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.session = AuthSessionStatus::Starting;
            self.error = None;
            return LoginModalAction::RestartSession;
        }

        if key.code == KeyCode::Enter {
            let val = self.redirect_input.value().trim().to_string();
            if !val.is_empty() {
                self.session = AuthSessionStatus::Exchanging;
                return LoginModalAction::SubmitRedirect(val);
            }
            if let AuthSessionStatus::Waiting { auth_url, .. } = &self.session {
                return LoginModalAction::OpenAuthUrl(auth_url.clone());
            }
            return LoginModalAction::None;
        }

        let action = self.redirect_input.input_mut().handle_key(key);
        match action {
            ViAction::Submit => {
                let val = self.redirect_input.value().trim().to_string();
                if !val.is_empty() {
                    self.session = AuthSessionStatus::Exchanging;
                    return LoginModalAction::SubmitRedirect(val);
                }
                LoginModalAction::None
            }
            ViAction::Escape => LoginModalAction::Close,
            _ => LoginModalAction::None,
        }
    }

    fn active_cred_field(&self) -> &LoginField {
        match self.cred_field {
            CredentialField::ClientId => &self.client_id,
            CredentialField::ClientSecret => &self.client_secret,
            CredentialField::FilePath => &self.path_input,
        }
    }

    fn active_cred_field_mut(&mut self) -> &mut LoginField {
        match self.cred_field {
            CredentialField::ClientId => &mut self.client_id,
            CredentialField::ClientSecret => &mut self.client_secret,
            CredentialField::FilePath => &mut self.path_input,
        }
    }

    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        if !self.open {
            return None;
        }

        match self.step {
            LoginStep::Credentials => {
                let guide = vec![
                    LoginGuideLine::with_link(
                        "1. Enable Drive, Docs, and Sheets APIs in ",
                        "Google Cloud Console",
                        URL_ENABLE_APIS,
                        "",
                    ),
                    LoginGuideLine::with_link(
                        "2. Create Desktop OAuth client credentials at ",
                        "Credentials",
                        URL_CREATE_CREDENTIALS,
                        "",
                    ),
                    LoginGuideLine::text(
                        "3. Paste Client ID & Secret below, paste full JSON, or Ctrl+F for file path",
                    ),
                ];

                let fields = if self.use_file_path {
                    vec![self.path_input.clone()]
                } else {
                    vec![self.client_id.clone(), self.client_secret.clone()]
                };
                let active_idx = if self.use_file_path {
                    0
                } else if self.cred_field == CredentialField::ClientSecret {
                    1
                } else {
                    0
                };
                let hints = [
                    ("Enter", "Continue"),
                    ("Tab", "Switch field"),
                    ("Ctrl+F", "JSON path"),
                    ("Ctrl+R", "Reveal"),
                    ("Esc", "Close"),
                ];

                let spec = LoginModalSpec {
                    title: " Google Workspace Login — Step 1/2: OAuth Credentials ",
                    subtitle: Some(
                        "Shared with dash-suite (~/.config/dash-suite/google/) · Drive + Docs + Sheets",
                    ),
                    guide_lines: &guide,
                    fields: &fields,
                    focused_field: Some(active_idx),
                    extra_lines: &[],
                    status: self.status_note.as_deref(),
                    busy: false,
                    spinner_idx: 0,
                    error: self.error.as_deref(),
                    hints: &hints,
                };
                render_login_modal(area, buf, &spec, hyperlinks)
            }
            LoginStep::Authorize => {
                let mut extra_lines = Vec::new();
                let mut busy = true;
                let status_line = match &self.session {
                    AuthSessionStatus::Starting => {
                        Some("Starting local OAuth loopback listener...".to_string())
                    }
                    AuthSessionStatus::Waiting {
                        auth_url,
                        ssh_tunnel_cmd,
                        port,
                    } => {
                        let url_tag = hyperlinks.register(auth_url.clone());
                        extra_lines.push(Line::from(vec![
                            Span::styled("  OAuth URL: ", theme::subtext_style()),
                            Span::styled(
                                "Open Google Sign-In in Browser (click or Ctrl+O)",
                                theme::accent_style()
                                    .add_modifier(Modifier::UNDERLINED)
                                    .underline_color(url_tag),
                            ),
                        ]));
                        extra_lines.push(Line::from(vec![
                            Span::styled(
                                format!("  Loopback : http://127.0.0.1:{port}  "),
                                theme::dim_style(),
                            ),
                            Span::styled("(SSH? ", theme::dim_style()),
                            Span::styled(ssh_tunnel_cmd.clone(), theme::info_style()),
                            Span::styled(")", theme::dim_style()),
                        ]));
                        Some(self.status_note.clone().unwrap_or_else(|| {
                            "Waiting for browser callback — or paste the redirect URL below"
                                .to_string()
                        }))
                    }
                    AuthSessionStatus::Exchanging => {
                        Some("Exchanging authorization code for OAuth tokens...".to_string())
                    }
                };
                if self.error.is_some() {
                    busy = false;
                }

                let guide = vec![
                    LoginGuideLine::text(
                        "Authorize gdocs-dash to access Drive, Google Docs, and Google Sheets.",
                    ),
                    LoginGuideLine::text(
                        "On a remote/SSH session, copy the URL (Ctrl+Y) or paste the redirected localhost URL below.",
                    ),
                ];
                let fields = [self.redirect_input.clone()];
                let hints = [
                    ("Ctrl+O", "Open URL"),
                    ("Ctrl+Y", "Copy URL"),
                    ("Enter", "Submit"),
                    ("Ctrl+B", "Back"),
                    ("Ctrl+R", "Retry"),
                    ("Esc", "Close"),
                ];

                let spec = LoginModalSpec {
                    title: " Google Workspace Login — Step 2/2: Authorize ",
                    subtitle: Some(
                        "Scopes: drive, documents, spreadsheets (merged with existing dash-suite tokens)",
                    ),
                    guide_lines: &guide,
                    fields: &fields,
                    focused_field: Some(0),
                    extra_lines: &extra_lines,
                    status: status_line.as_deref(),
                    busy,
                    spinner_idx: self.spinner_tick,
                    error: self.error.as_deref(),
                    hints: &hints,
                };
                render_login_modal(area, buf, &spec, hyperlinks)
            }
        }
    }
}

#[allow(dead_code)]
fn _unused_color_check() -> Color {
    Color::Reset
}
