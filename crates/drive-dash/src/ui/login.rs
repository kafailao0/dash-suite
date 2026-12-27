//! Guided 2-step Google Drive OAuth 2.0 Login Wizard built on `dash_ui::login`.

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

pub const URL_ENABLE_DRIVE_API: &str =
    "https://console.cloud.google.com/apis/library/drive.googleapis.com";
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
            self.client_secret.input_mut().set_mode(ViMode::Insert);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error = None;
        self.status_note = None;
    }

    pub fn enter_step_authorize(&mut self) {
        self.step = LoginStep::Authorize;
        self.session = AuthSessionStatus::Starting;
        self.error = None;
        self.status_note = None;
        self.redirect_input.input_mut().clear();
        self.redirect_input.input_mut().set_mode(ViMode::Insert);
    }

    pub fn set_waiting(&mut self, auth_url: String, ssh_tunnel_cmd: String, port: u16) {
        self.session = AuthSessionStatus::Waiting {
            auth_url,
            ssh_tunnel_cmd,
            port,
        };
        self.error = None;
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

    pub fn handle_paste(&mut self, text: &str) -> LoginModalAction {
        if !self.open {
            return LoginModalAction::None;
        }
        self.error = None;
        let trimmed = text.trim();
        match self.step {
            LoginStep::Credentials => {
                if !self.use_file_path && trimmed.starts_with('{') {
                    if let Ok(creds) = parse_client_credentials_json(trimmed) {
                        self.client_id.set_value(&creds.client_id);
                        self.client_secret.set_value(&creds.client_secret);
                        self.status_note =
                            Some("Parsed client_secret.json — saving and continuing…".to_string());
                        return LoginModalAction::SaveJsonAndStart(trimmed.to_string());
                    }
                }
                match self.cred_field {
                    CredentialField::ClientId => self.client_id.insert_str(trimmed),
                    CredentialField::ClientSecret => self.client_secret.insert_str(trimmed),
                    CredentialField::FilePath => self.path_input.insert_str(trimmed),
                }
                LoginModalAction::None
            }
            LoginStep::Authorize => {
                self.redirect_input.set_value(trimmed);
                if trimmed.contains("code=") {
                    self.session = AuthSessionStatus::Exchanging;
                    return LoginModalAction::SubmitRedirect(trimmed.to_string());
                }
                LoginModalAction::None
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LoginModalAction {
        if !self.open {
            return LoginModalAction::None;
        }
        match self.step {
            LoginStep::Credentials => self.handle_credentials_key(key),
            LoginStep::Authorize => self.handle_authorize_key(key),
        }
    }

    fn handle_credentials_key(&mut self, key: KeyEvent) -> LoginModalAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('f') {
            self.use_file_path = !self.use_file_path;
            self.cred_field = if self.use_file_path {
                CredentialField::FilePath
            } else {
                CredentialField::ClientId
            };
            self.error = None;
            return LoginModalAction::None;
        }
        if ctrl && key.code == KeyCode::Char('r') && !self.use_file_path {
            self.client_secret.toggle_reveal();
            return LoginModalAction::None;
        }
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            if !self.use_file_path {
                self.cred_field = match self.cred_field {
                    CredentialField::ClientId => CredentialField::ClientSecret,
                    CredentialField::ClientSecret | CredentialField::FilePath => {
                        CredentialField::ClientId
                    }
                };
            }
            return LoginModalAction::None;
        }

        let active_field = match self.cred_field {
            CredentialField::ClientId => &mut self.client_id,
            CredentialField::ClientSecret => &mut self.client_secret,
            CredentialField::FilePath => &mut self.path_input,
        };
        let was_normal = active_field.input().mode() == ViMode::Normal;

        if key.code == KeyCode::Esc && was_normal {
            self.close();
            return LoginModalAction::Close;
        }
        if key.code == KeyCode::Char('q') && was_normal {
            self.close();
            return LoginModalAction::Close;
        }

        let action = active_field.input_mut().handle_key(key);
        match action {
            ViAction::Submit => self.submit_credentials(),
            ViAction::Escape => {
                self.close();
                LoginModalAction::Close
            }
            _ => LoginModalAction::None,
        }
    }

    fn submit_credentials(&mut self) -> LoginModalAction {
        if self.use_file_path {
            let p = self.path_input.value().trim();
            if p.is_empty() {
                self.error = Some("Enter a path to client_secret.json".to_string());
                return LoginModalAction::None;
            }
            return LoginModalAction::SavePathAndStart(PathBuf::from(p));
        }

        let id = self.client_id.value().trim().to_string();
        if id.starts_with('{') {
            return LoginModalAction::SaveJsonAndStart(id);
        }
        let secret = self.client_secret.value().trim().to_string();
        if id.is_empty() {
            self.error = Some("Client ID is required".to_string());
            return LoginModalAction::None;
        }
        if secret.is_empty() {
            self.cred_field = CredentialField::ClientSecret;
            self.error = Some("Enter Client Secret and press Enter".to_string());
            return LoginModalAction::None;
        }
        LoginModalAction::SavePairAndStart {
            client_id: id,
            client_secret: secret,
        }
    }

    fn handle_authorize_key(&mut self, key: KeyEvent) -> LoginModalAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let in_normal = self.redirect_input.input().mode() == ViMode::Normal;

        if (ctrl && key.code == KeyCode::Char('o')) || (in_normal && key.code == KeyCode::Char('o'))
        {
            if let AuthSessionStatus::Waiting { auth_url, .. } = &self.session {
                return LoginModalAction::OpenAuthUrl(auth_url.clone());
            }
        }
        if (ctrl && key.code == KeyCode::Char('y')) || (in_normal && key.code == KeyCode::Char('y'))
        {
            if let AuthSessionStatus::Waiting { auth_url, .. } = &self.session {
                let _ = copy_to_clipboard(auth_url);
                self.status_note = Some("Copied Google Sign-In URL to clipboard".to_string());
                return LoginModalAction::CopyAuthUrl(auth_url.clone());
            }
        }
        if ctrl && key.code == KeyCode::Char('b') {
            self.step = LoginStep::Credentials;
            self.error = None;
            return LoginModalAction::BackToCredentials;
        }
        if ctrl && key.code == KeyCode::Char('r') {
            self.session = AuthSessionStatus::Starting;
            self.error = None;
            return LoginModalAction::RestartSession;
        }

        if key.code == KeyCode::Esc && in_normal {
            self.close();
            return LoginModalAction::Close;
        }
        if key.code == KeyCode::Char('q') && in_normal {
            self.close();
            return LoginModalAction::Close;
        }

        match self.redirect_input.input_mut().handle_key(key) {
            ViAction::Submit => {
                let raw = self.redirect_input.value().trim().to_string();
                if raw.is_empty() {
                    self.error =
                        Some("Paste the redirect URL or authorization code first".to_string());
                    return LoginModalAction::None;
                }
                self.session = AuthSessionStatus::Exchanging;
                LoginModalAction::SubmitRedirect(raw)
            }
            ViAction::Escape => {
                self.close();
                LoginModalAction::Close
            }
            _ => LoginModalAction::None,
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
                let guides = vec![
                    LoginGuideLine::with_link(
                        "1. Enable ",
                        "Google Drive API",
                        URL_ENABLE_DRIVE_API,
                        " in your Google Cloud project.",
                    ),
                    LoginGuideLine::with_link(
                        "2. Open ",
                        "Google Cloud Credentials",
                        URL_CREATE_CREDENTIALS,
                        " → Create OAuth Desktop App.",
                    ),
                    LoginGuideLine::text(
                        "3. Credentials are shared with gmail-dash in ~/.config/dash-suite/google/.",
                    ),
                ];

                let (fields, focused): (Vec<LoginField>, Option<usize>) = if self.use_file_path {
                    (vec![self.path_input.clone()], Some(0))
                } else {
                    let f = match self.cred_field {
                        CredentialField::ClientId => 0,
                        CredentialField::ClientSecret | CredentialField::FilePath => 1,
                    };
                    (
                        vec![self.client_id.clone(), self.client_secret.clone()],
                        Some(f),
                    )
                };

                let hints = vec![
                    ("Enter", "Continue"),
                    ("Tab", "Next"),
                    (
                        "Ctrl-f",
                        if self.use_file_path {
                            "ID/Secret"
                        } else {
                            "JSON Path"
                        },
                    ),
                    ("Ctrl-r", "Reveal"),
                    ("Esc", "Close"),
                ];
                let spec = LoginModalSpec {
                    title: " Google Drive Sign-In — Step 1 of 2: Credentials ",
                    subtitle: Some(
                        "Paste Client ID & Secret below, OR paste the entire client_secret.json blob.",
                    ),
                    guide_lines: &guides,
                    fields: &fields,
                    focused_field: focused,
                    extra_lines: &[],
                    status: self.status_note.as_deref(),
                    busy: false,
                    spinner_idx: self.spinner_tick,
                    error: self.error.as_deref(),
                    hints: &hints,
                };
                render_login_modal(area, buf, &spec, hyperlinks)
            }
            LoginStep::Authorize => {
                let mut guides = Vec::new();
                let mut extra = Vec::new();
                let (status_text, busy) = match &self.session {
                    AuthSessionStatus::Starting => (Some("Starting local OAuth listener…"), true),
                    AuthSessionStatus::Waiting {
                        auth_url,
                        ssh_tunnel_cmd,
                        port,
                    } => {
                        guides.push(LoginGuideLine::with_link(
                            "1. Click ",
                            "Sign in with Google ↗",
                            auth_url.clone(),
                            " (or press Ctrl-o / Ctrl-y to open/copy).",
                        ));
                        guides.push(LoginGuideLine::text(format!(
                            "2. Listening on 127.0.0.1:{port} — or paste the redirect URL below."
                        )));
                        extra.push(Line::from(vec![
                            Span::styled("SSH tunnel: ", theme::subtext_style().bg(Color::Reset)),
                            Span::styled(
                                ssh_tunnel_cmd.clone(),
                                theme::info_style()
                                    .bg(Color::Reset)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                        (
                            self.status_note
                                .as_deref()
                                .or(Some("Waiting for Google OAuth callback…")),
                            true,
                        )
                    }
                    AuthSessionStatus::Exchanging => {
                        (Some("Exchanging authorization code for token…"), true)
                    }
                };

                let fields = vec![self.redirect_input.clone()];
                let hints = vec![
                    ("Ctrl-o", "Open URL"),
                    ("Ctrl-y", "Copy URL"),
                    ("Enter", "Submit Code"),
                    ("Ctrl-b", "Credentials"),
                    ("Esc", "Close"),
                ];
                let spec = LoginModalSpec {
                    title: " Google Drive Sign-In — Step 2 of 2: Authorize ",
                    subtitle: Some(
                        "Grants Drive scope while preserving any existing gmail-dash scopes.",
                    ),
                    guide_lines: &guides,
                    fields: &fields,
                    focused_field: Some(0),
                    extra_lines: &extra,
                    status: status_text,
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
