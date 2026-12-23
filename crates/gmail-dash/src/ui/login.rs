//! Guided 2-step OAuth 2.0 Login Wizard with transparent background,
//! smart JSON credential paste, clickable OSC 8 Google Cloud Console & Sign-In links,
//! and manual redirect URL paste (no `scp` or `ssh -L` required).

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use dash_ui::footer::SPINNER_FRAMES;
use dash_ui::modals::centered_fixed_rect;
use dash_ui::terminal::{copy_to_clipboard, HyperlinkRegistry};
use dash_ui::theme;
use dash_ui::vi_input::{ViAction, ViInput, ViMode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::auth::parse_client_credentials_json;
use crate::ui::truncate_width;

pub const URL_ENABLE_GMAIL_API: &str =
    "https://console.cloud.google.com/apis/library/gmail.googleapis.com";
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
    ToggleScopes {
        calendar: bool,
        drive: bool,
        contacts: bool,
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
    pub client_id: ViInput,
    pub client_secret: ViInput,
    pub reveal_secret: bool,
    pub path_input: ViInput,
    pub redirect_input: ViInput,

    pub enable_calendar: bool,
    pub enable_drive: bool,
    pub enable_contacts: bool,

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
            client_id: ViInput::single_line()
                .with_placeholder("1234567890-abc.apps.googleusercontent.com (or paste JSON)"),
            client_secret: ViInput::single_line().with_placeholder("GOCSPX-..."),
            reveal_secret: false,
            path_input: ViInput::single_line().with_placeholder("/path/to/client_secret.json"),
            redirect_input: ViInput::single_line()
                .with_placeholder("Paste http://127.0.0.1:8765/?state=...&code=... here"),
            enable_calendar: false,
            enable_drive: false,
            enable_contacts: false,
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
    ) {
        self.open = true;
        self.use_file_path = false;
        self.cred_field = CredentialField::ClientId;
        self.reveal_secret = false;
        self.enable_calendar = calendar;
        self.enable_drive = drive;
        self.enable_contacts = contacts;
        self.path_input.set_text(&secret_path);
        self.path_input.set_mode(ViMode::Insert);
        self.client_id.clear();
        self.client_id.set_mode(ViMode::Insert);
        self.client_secret.clear();
        self.client_secret.set_mode(ViMode::Insert);
        self.redirect_input.clear();
        self.redirect_input.set_mode(ViMode::Insert);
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
        self.redirect_input.clear();
        self.redirect_input.set_mode(ViMode::Insert);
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
                CredentialField::ClientId => Some(self.client_id.mode()),
                CredentialField::ClientSecret => Some(self.client_secret.mode()),
                CredentialField::FilePath => Some(self.path_input.mode()),
            },
            LoginStep::Authorize => Some(self.redirect_input.mode()),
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
                            self.client_id.set_text(&creds.client_id);
                            self.client_secret.set_text(&creds.client_secret);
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
                        self.client_id.set_mode(ViMode::Insert);
                        self.client_id.insert_str(trimmed);
                    }
                    CredentialField::ClientSecret => {
                        self.client_secret.set_mode(ViMode::Insert);
                        self.client_secret.insert_str(trimmed);
                    }
                    CredentialField::FilePath => {
                        self.path_input.set_mode(ViMode::Insert);
                        self.path_input.insert_str(trimmed);
                    }
                }
                LoginModalAction::None
            }
            LoginStep::Authorize => {
                self.redirect_input.set_mode(ViMode::Insert);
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

        // Alt-1/2/3 (or 1/2/3 in Normal mode) toggles optional scopes
        let scope_digit = if key.modifiers.contains(KeyModifiers::ALT) || is_normal {
            match key.code {
                KeyCode::Char('1') => Some(1),
                KeyCode::Char('2') => Some(2),
                KeyCode::Char('3') => Some(3),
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
                _ => {}
            }
            return LoginModalAction::ToggleScopes {
                calendar: self.enable_calendar,
                drive: self.enable_drive,
                contacts: self.enable_contacts,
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
            self.reveal_secret = !self.reveal_secret;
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
            CredentialField::ClientId => self.client_id.handle_key(key),
            CredentialField::ClientSecret => self.client_secret.handle_key(key),
            CredentialField::FilePath => self.path_input.handle_key(key),
        };

        match action {
            ViAction::Submit => {
                if !self.use_file_path
                    && self.cred_field == CredentialField::ClientId
                    && self.client_secret.text().trim().is_empty()
                {
                    let id_text = self.client_id.text();
                    if id_text.trim().starts_with('{') {
                        return self.handle_paste(&id_text);
                    }
                    self.cred_field = CredentialField::ClientSecret;
                    self.client_secret.set_mode(ViMode::Insert);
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
            let p = self.path_input.text().trim().to_string();
            if p.is_empty() {
                self.error = Some("Enter a path to client_secret.json".to_string());
                return LoginModalAction::None;
            }
            return LoginModalAction::SavePathAndStart(PathBuf::from(p));
        }

        let id = self.client_id.text().trim().to_string();
        if id.starts_with('{') {
            return self.handle_paste(&id);
        }
        let secret = self.client_secret.text().trim().to_string();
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
        let is_normal = self.redirect_input.mode() == ViMode::Normal;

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

        match self.redirect_input.handle_key(key) {
            ViAction::Submit => {
                let pasted = self.redirect_input.text().trim().to_string();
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

    /// Render the transparent 2-step LoginModal centered in `area`.
    /// Returns optional cursor `(x, y)` for the focused input.
    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        if !self.open || area.width < 42 || area.height < 16 {
            return None;
        }

        let popup_w = area.width.min(82);
        let popup_h = area.height.min(20);
        let popup = centered_fixed_rect(popup_w, popup_h, area);
        Clear.render(popup, buf);

        let title = match self.step {
            LoginStep::Credentials => " Gmail Sign-In — Step 1 of 2: Google OAuth Credentials ",
            LoginStep::Authorize => " Gmail Sign-In — Step 2 of 2: Authorize & Paste Redirect ",
        };

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::focused_border_style())
            .style(theme::modal_bg_style());
        let inner = block.inner(popup);
        block.render(popup, buf);

        // Transparent inner cells (Color::Reset)
        for y in inner.y..inner.y + inner.height {
            for x in inner.x..inner.x + inner.width {
                buf[(x, y)]
                    .set_symbol(" ")
                    .set_style(Style::default().fg(theme::MOCHA_TEXT).bg(Color::Reset));
            }
        }

        match self.step {
            LoginStep::Credentials => self.render_step_credentials(inner, buf, hyperlinks),
            LoginStep::Authorize => self.render_step_authorize(inner, buf, hyperlinks),
        }
    }

    fn render_step_credentials(
        &mut self,
        inner: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        let mut y = inner.y;
        let max_y = inner.y + inner.height;
        let x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let mut cursor_pos = None;

        // 2-line setup guide with clickable OSC 8 links
        if y < max_y {
            let api_tag = hyperlinks.register(URL_ENABLE_GMAIL_API);
            let cred_tag = hyperlinks.register(URL_CREATE_CREDENTIALS);
            let line = Line::from(vec![
                Span::styled("1. ", theme::key_hint_style()),
                Span::styled(
                    "Enable Gmail API",
                    theme::link_style()
                        .add_modifier(Modifier::BOLD)
                        .underline_color(api_tag),
                ),
                Span::styled("   2. ", theme::key_hint_style()),
                Span::styled(
                    "Create Desktop OAuth Client",
                    theme::link_style()
                        .add_modifier(Modifier::BOLD)
                        .underline_color(cred_tag),
                ),
            ]);
            buf.set_line(x, y, &line, w);
            y += 1;
        }
        if y < max_y {
            buf.set_line(
                x,
                y,
                &Line::from(Span::styled(
                    "Paste Client ID & Secret below, OR paste the entire client_secret.json blob.",
                    theme::subtext_style(),
                )),
                w,
            );
            y += 2;
        }

        if self.use_file_path {
            if y < max_y {
                let label = "Secret JSON Path: ";
                buf.set_line(
                    x,
                    y,
                    &Line::from(Span::styled(label, theme::accent_style())),
                    label.len() as u16,
                );
                let lw = label.len() as u16;
                let input_area = Rect::new(x + lw, y, w.saturating_sub(lw), 1);
                cursor_pos = self.path_input.render(input_area, buf, true);
                y += 2;
            }
        } else {
            // Client ID field
            if y < max_y {
                let focused = self.cred_field == CredentialField::ClientId;
                let label = if focused {
                    "▸ Client ID:     "
                } else {
                    "  Client ID:     "
                };
                let lstyle = if focused {
                    theme::accent_style().add_modifier(Modifier::BOLD)
                } else {
                    theme::muted_style()
                };
                let lw = label.width() as u16;
                buf.set_line(x, y, &Line::from(Span::styled(label, lstyle)), lw);
                let input_area = Rect::new(x + lw, y, w.saturating_sub(lw), 1);
                if let Some(c) = self.client_id.render(input_area, buf, focused) {
                    cursor_pos = Some(c);
                }
                y += 2;
            }

            // Client Secret field (masked unless reveal_secret)
            if y < max_y {
                let focused = self.cred_field == CredentialField::ClientSecret;
                let label = if focused {
                    "▸ Client Secret: "
                } else {
                    "  Client Secret: "
                };
                let lstyle = if focused {
                    theme::accent_style().add_modifier(Modifier::BOLD)
                } else {
                    theme::muted_style()
                };
                let lw = label.width() as u16;
                buf.set_line(x, y, &Line::from(Span::styled(label, lstyle)), lw);
                let input_area = Rect::new(x + lw, y, w.saturating_sub(lw), 1);
                if self.reveal_secret {
                    if let Some(c) = self.client_secret.render(input_area, buf, focused) {
                        cursor_pos = Some(c);
                    }
                } else {
                    let raw = self.client_secret.text();
                    if raw.is_empty() {
                        if let Some(c) = self.client_secret.render(input_area, buf, focused) {
                            cursor_pos = Some(c);
                        }
                    } else {
                        let masked = "•".repeat(raw.chars().count());
                        buf.set_line(
                            input_area.x,
                            input_area.y,
                            &Line::from(Span::styled(
                                truncate_width(&masked, usize::from(input_area.width)),
                                theme::text_style(),
                            )),
                            input_area.width,
                        );
                        if focused {
                            let (_, col) = self.client_secret.cursor();
                            let cx =
                                input_area.x + (col as u16).min(input_area.width.saturating_sub(1));
                            cursor_pos = Some((cx, input_area.y));
                        }
                    }
                }
                y += 2;
            }
        }

        // Optional scopes row
        if y < max_y {
            let toggle = |num: &str, label: &str, on: bool| -> Vec<Span<'static>> {
                let mark = if on { "[x]" } else { "[ ]" };
                let mstyle = if on {
                    theme::success_style().add_modifier(Modifier::BOLD)
                } else {
                    theme::muted_style()
                };
                vec![
                    Span::styled(mark, mstyle),
                    Span::styled(format!(" {label}"), theme::text_style()),
                    Span::styled(format!(" (Alt-{num})  "), theme::muted_style()),
                ]
            };
            let mut spans = vec![Span::styled("Scopes: ", theme::muted_style())];
            spans.extend(toggle("1", "Calendar", self.enable_calendar));
            spans.extend(toggle("2", "Drive", self.enable_drive));
            spans.extend(toggle("3", "Contacts", self.enable_contacts));
            buf.set_line(x, y, &Line::from(spans), w);
            y += 2;
        }

        // Inline status / error message
        if let Some(ref err) = self.error {
            if y < max_y {
                buf.set_line(
                    x,
                    y,
                    &Line::from(Span::styled(
                        format!(
                            "✖ {}",
                            truncate_width(err, usize::from(w).saturating_sub(2))
                        ),
                        theme::error_style(),
                    )),
                    w,
                );
            }
        } else if let Some(ref note) = self.status_note {
            if y < max_y {
                buf.set_line(
                    x,
                    y,
                    &Line::from(Span::styled(
                        format!(
                            "✔ {}",
                            truncate_width(note, usize::from(w).saturating_sub(2))
                        ),
                        theme::success_style(),
                    )),
                    w,
                );
            }
        }

        // Bottom hint bar
        if inner.height >= 2 {
            let hint_y = inner.y + inner.height - 1;
            let hints = Line::from(vec![
                Span::styled("Tab", theme::key_hint_style()),
                Span::styled(" Field  ", theme::key_label_style()),
                Span::styled("Enter", theme::key_hint_style()),
                Span::styled(" Continue  ", theme::key_label_style()),
                Span::styled("Ctrl-p", theme::key_hint_style()),
                Span::styled(
                    if self.use_file_path {
                        " ID/Secret  "
                    } else {
                        " File Path  "
                    },
                    theme::key_label_style(),
                ),
                Span::styled("Ctrl-r", theme::key_hint_style()),
                Span::styled(" Show Secret  ", theme::key_label_style()),
                Span::styled("Esc", theme::key_hint_style()),
                Span::styled(" Close", theme::key_label_style()),
            ]);
            buf.set_line(x, hint_y, &hints, w);
        }

        cursor_pos
    }

    fn render_step_authorize(
        &mut self,
        inner: Rect,
        buf: &mut Buffer,
        hyperlinks: &mut HyperlinkRegistry,
    ) -> Option<(u16, u16)> {
        let mut y = inner.y;
        let max_y = inner.y + inner.height;
        let x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let mut cursor_pos = None;

        match &self.session {
            AuthSessionStatus::Starting => {
                if y < max_y {
                    let frame = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            format!("{frame} Preparing OAuth 2.0 sign-in session..."),
                            theme::info_style(),
                        )),
                        w,
                    );
                }
            }
            AuthSessionStatus::Exchanging => {
                if y < max_y {
                    let frame = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            format!("{frame} Exchanging authorization code for OAuth token..."),
                            theme::info_style().add_modifier(Modifier::BOLD),
                        )),
                        w,
                    );
                }
            }
            AuthSessionStatus::Waiting { auth_url, port, .. } => {
                // Step 2.1: Clickable Google Sign-In link
                if y < max_y {
                    let tag = hyperlinks.register(auth_url.clone());
                    buf.set_line(
                        x,
                        y,
                        &Line::from(vec![
                            Span::styled("1. Open Google Sign-In: ", theme::heading_style()),
                            Span::styled(
                                "[ Click here or press Ctrl-o to open Google Sign-In ]",
                                theme::link_style()
                                    .add_modifier(Modifier::BOLD)
                                    .underline_color(tag),
                            ),
                        ]),
                        w,
                    );
                    y += 1;
                }
                if y < max_y {
                    let tag = hyperlinks.register(auth_url.clone());
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            format!(
                                "   {}",
                                truncate_width(auth_url, usize::from(w).saturating_sub(4))
                            ),
                            theme::link_style().underline_color(tag),
                        )),
                        w,
                    );
                    y += 2;
                }

                // Step 2.2: Friendly paste-redirect instructions (no ssh -L needed)
                if y < max_y {
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            "2. Paste the browser redirect URL below (no ssh -L needed!):",
                            theme::heading_style(),
                        )),
                        w,
                    );
                    y += 1;
                }
                if y < max_y {
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            format!(
                                "   After approving, your browser redirects to http://127.0.0.1:{port}/?code=..."
                            ),
                            theme::subtext_style(),
                        )),
                        w,
                    );
                    y += 1;
                }
                if y < max_y {
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            "   (\"This site can't be reached\" is normal!) Copy that address bar URL & paste:",
                            theme::muted_style(),
                        )),
                        w,
                    );
                    y += 2;
                }

                // Redirect URL input box
                if y < max_y {
                    let prompt = "▸ Redirect URL: ";
                    let pw = prompt.width() as u16;
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            prompt,
                            theme::accent_style().add_modifier(Modifier::BOLD),
                        )),
                        pw,
                    );
                    let input_area = Rect::new(x + pw, y, w.saturating_sub(pw), 1);
                    cursor_pos = self.redirect_input.render(input_area, buf, true);
                    y += 2;
                }

                // Live loopback listener status
                if y < max_y {
                    let frame = SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()];
                    buf.set_line(
                        x,
                        y,
                        &Line::from(Span::styled(
                            format!(
                                "{frame} Also listening on 127.0.0.1:{port} if running locally"
                            ),
                            theme::muted_style(),
                        )),
                        w,
                    );
                    y += 1;
                }
            }
        }

        // Red inline error if validation / token exchange failed
        if let Some(ref err) = self.error {
            if y < max_y {
                buf.set_line(
                    x,
                    y,
                    &Line::from(Span::styled(
                        format!(
                            "✖ {}",
                            truncate_width(err, usize::from(w).saturating_sub(2))
                        ),
                        theme::error_style().add_modifier(Modifier::BOLD),
                    )),
                    w,
                );
            }
        }

        // Bottom hint bar
        if inner.height >= 2 {
            let hint_y = inner.y + inner.height - 1;
            let hints = Line::from(vec![
                Span::styled("Enter", theme::key_hint_style()),
                Span::styled(" Submit URL  ", theme::key_label_style()),
                Span::styled("Ctrl-y", theme::key_hint_style()),
                Span::styled(" Copy Link  ", theme::key_label_style()),
                Span::styled("Ctrl-o", theme::key_hint_style()),
                Span::styled(" Open  ", theme::key_label_style()),
                Span::styled("Ctrl-b", theme::key_hint_style()),
                Span::styled(" Credentials  ", theme::key_label_style()),
                Span::styled("Esc", theme::key_hint_style()),
                Span::styled(" Close", theme::key_label_style()),
            ]);
            buf.set_line(x, hint_y, &hints, w);
        }

        cursor_pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_wizard_renders_transparent_and_registers_osc8_links() {
        let mut modal = LoginModal::default();
        modal.open_wizard("/tmp/missing.json".to_string(), false, false, false, false);
        assert_eq!(modal.step, LoginStep::Credentials);

        let mut buf = Buffer::empty(Rect::new(0, 0, 90, 24));
        let mut reg = HyperlinkRegistry::new();
        modal.render(buf.area, &mut buf, &mut reg);
        // Step 1 registers the two Google Cloud Console links
        assert_eq!(reg.len(), 2);
        assert_eq!(buf[(45, 12)].bg, Color::Reset);

        // Smart JSON paste parses and triggers SaveJsonAndStart
        let json = r#"{"installed":{"client_id":"cid-123","client_secret":"sec-456"}}"#;
        let act = modal.handle_paste(json);
        assert_eq!(act, LoginModalAction::SaveJsonAndStart(json.to_string()));
        assert_eq!(modal.client_id.text(), "cid-123");
        assert_eq!(modal.client_secret.text(), "sec-456");

        // Step 2 renders transparent with clickable auth URL
        modal.enter_step_authorize();
        modal.session = AuthSessionStatus::Waiting {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth?client_id=cid-123".to_string(),
            ssh_tunnel_cmd: "ssh -L 8765:127.0.0.1:8765 host".to_string(),
            port: 8765,
        };
        reg.clear();
        modal.render(buf.area, &mut buf, &mut reg);
        assert_eq!(reg.len(), 1);
        assert_eq!(buf[(45, 12)].bg, Color::Reset);
    }
}
