//! CLI arguments and Google Docs / Sheets URL & ID parsing for `gdocs-dash`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use url::Url;

/// Vim-first Google Docs & Google Sheets TUI using official public Google Workspace APIs.
#[derive(Debug, Parser)]
#[command(name = "gdocs-dash", version, about)]
pub struct Cli {
    /// Optional subcommand (e.g., `gdocs-dash auth login`).
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Open a Google Doc or Google Sheet directly by URL or file ID.
    #[arg(value_name = "URL-or-ID")]
    pub target: Option<String>,

    /// Open a Google Doc directly by URL or file ID.
    #[arg(long, value_name = "ID|URL", conflicts_with = "sheet")]
    pub doc: Option<String>,

    /// Open a Google Sheet directly by URL or file ID.
    #[arg(long, value_name = "ID|URL", conflicts_with = "doc")]
    pub sheet: Option<String>,

    /// Specific worksheet `gid` to focus when opening a Google Sheet.
    #[arg(long, value_name = "GID")]
    pub gid: Option<i64>,

    /// Run headless OAuth 2.0 PKCE login flow (alias for `gdocs-dash auth login`).
    #[arg(long)]
    pub login: bool,

    /// Override OAuth loopback listener port (default from config: 8765).
    #[arg(long)]
    pub port: Option<u16>,

    /// Override OAuth client secret JSON path.
    #[arg(long = "client-secret")]
    pub client_secret: Option<PathBuf>,

    /// Isolate Google credentials, cache, and UI state for a named account.
    #[arg(long)]
    pub account: Option<String>,

    /// Path to a custom `config.toml` file.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Browse cached dashboard, Docs, and Sheets offline without live API calls.
    #[arg(long)]
    pub offline: bool,

    /// Background refresh / change-polling interval in seconds while focused (0 disables).
    #[arg(long = "poll-interval")]
    pub poll_interval: Option<u64>,
}

#[derive(Debug, Subcommand, Clone, PartialEq, Eq)]
pub enum Commands {
    /// Manage Google Workspace OAuth 2.0 authentication.
    Auth {
        #[command(subcommand)]
        action: AuthCommand,
    },
}

#[derive(Debug, Subcommand, Clone, PartialEq, Eq)]
pub enum AuthCommand {
    /// Run desktop OAuth 2.0 PKCE login flow for Drive, Docs, and Sheets scopes.
    Login,
    /// Show current credential paths and token status.
    Status,
}

/// Hint for what kind of Workspace document a launch target refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetHint {
    Auto,
    Doc,
    Sheet,
}

/// Parsed direct-open launch target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTarget {
    pub file_id: String,
    pub hint: TargetHint,
    pub gid: Option<i64>,
    pub doc_tab_id: Option<String>,
}

impl Cli {
    /// Resolve any direct-open launch target from `--doc`, `--sheet`, or positional `<URL-or-ID>`.
    pub fn resolved_target(&self) -> Option<LaunchTarget> {
        if let Some(raw) = &self.doc {
            let mut parsed = parse_workspace_target(raw)?;
            parsed.hint = TargetHint::Doc;
            return Some(parsed);
        }
        if let Some(raw) = &self.sheet {
            let mut parsed = parse_workspace_target(raw)?;
            parsed.hint = TargetHint::Sheet;
            if let Some(gid) = self.gid {
                parsed.gid = Some(gid);
            }
            return Some(parsed);
        }
        if let Some(raw) = &self.target {
            let mut parsed = parse_workspace_target(raw)?;
            if let Some(gid) = self.gid {
                parsed.gid = Some(gid);
            }
            return Some(parsed);
        }
        None
    }

    pub fn wants_login(&self) -> bool {
        self.login
            || matches!(
                self.command,
                Some(Commands::Auth {
                    action: AuthCommand::Login
                })
            )
    }

    pub fn wants_auth_status(&self) -> bool {
        matches!(
            self.command,
            Some(Commands::Auth {
                action: AuthCommand::Status
            })
        )
    }
}

/// Parse a Google Docs, Google Sheets, Google Drive URL, or raw file ID into a [`LaunchTarget`].
pub fn parse_workspace_target(input: &str) -> Option<LaunchTarget> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(url) = Url::parse(trimmed) {
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let segments: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();

        // Extract gid from fragment (`#gid=123`) or query (`?gid=123`) and `?tab=t.X`
        let gid = extract_gid_from_url(&url);
        let doc_tab_id = extract_doc_tab_from_url(&url);

        if host.contains("docs.google.com") {
            // /document/d/<id>/... or /document/u/0/d/<id>/...
            if let Some(d_pos) = segments.iter().position(|&s| s == "d") {
                if let Some(&id) = segments.get(d_pos + 1) {
                    if is_plausible_file_id(id) {
                        let hint = if segments.contains(&"document") {
                            TargetHint::Doc
                        } else if segments.contains(&"spreadsheets") {
                            TargetHint::Sheet
                        } else {
                            TargetHint::Auto
                        };
                        return Some(LaunchTarget {
                            file_id: id.to_string(),
                            hint,
                            gid,
                            doc_tab_id,
                        });
                    }
                }
            }
        }

        if host.contains("drive.google.com") {
            if let Some(d_pos) = segments.iter().position(|&s| s == "d") {
                if let Some(&id) = segments.get(d_pos + 1) {
                    if is_plausible_file_id(id) {
                        return Some(LaunchTarget {
                            file_id: id.to_string(),
                            hint: TargetHint::Auto,
                            gid,
                            doc_tab_id,
                        });
                    }
                }
            }
            for (k, v) in url.query_pairs() {
                if k == "id" && is_plausible_file_id(&v) {
                    return Some(LaunchTarget {
                        file_id: v.into_owned(),
                        hint: TargetHint::Auto,
                        gid,
                        doc_tab_id,
                    });
                }
            }
        }
        return None;
    }

    if is_plausible_file_id(trimmed) {
        return Some(LaunchTarget {
            file_id: trimmed.to_string(),
            hint: TargetHint::Auto,
            gid: None,
            doc_tab_id: None,
        });
    }

    None
}

fn extract_gid_from_url(url: &Url) -> Option<i64> {
    if let Some(frag) = url.fragment() {
        for part in frag.split('&') {
            if let Some(val) = part.strip_prefix("gid=") {
                if let Ok(gid) = val.parse::<i64>() {
                    return Some(gid);
                }
            }
        }
    }
    for (k, v) in url.query_pairs() {
        if k == "gid" {
            if let Ok(gid) = v.parse::<i64>() {
                return Some(gid);
            }
        }
    }
    None
}

fn extract_doc_tab_from_url(url: &Url) -> Option<String> {
    for (k, v) in url.query_pairs() {
        if k == "tab" {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    if let Some(frag) = url.fragment() {
        for part in frag.split('&') {
            if let Some(val) = part.strip_prefix("tab=") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

fn is_plausible_file_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docs_url() {
        let target = parse_workspace_target(
            "https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz_0123/edit?tab=t.0",
        )
        .unwrap();
        assert_eq!(target.file_id, "1AbCdEfGhIjKlMnOpQrStUvWxYz_0123");
        assert_eq!(target.hint, TargetHint::Doc);
        assert_eq!(target.gid, None);
        assert_eq!(target.doc_tab_id.as_deref(), Some("t.0"));

        let target2 = parse_workspace_target(
            "https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz_0123/edit?tab=t.abc99#heading=h.1",
        )
        .unwrap();
        assert_eq!(target2.doc_tab_id.as_deref(), Some("t.abc99"));
    }

    #[test]
    fn parses_sheets_url_with_gid() {
        let target = parse_workspace_target(
            "https://docs.google.com/spreadsheets/d/1SheetId-98765_abc/edit#gid=456789",
        )
        .unwrap();
        assert_eq!(target.file_id, "1SheetId-98765_abc");
        assert_eq!(target.hint, TargetHint::Sheet);
        assert_eq!(target.gid, Some(456789));
    }

    #[test]
    fn parses_sheets_multi_account_url_with_query_gid() {
        let target = parse_workspace_target(
            "https://docs.google.com/spreadsheets/u/1/d/1SheetId_Multi/edit?gid=42&usp=sharing",
        )
        .unwrap();
        assert_eq!(target.file_id, "1SheetId_Multi");
        assert_eq!(target.hint, TargetHint::Sheet);
        assert_eq!(target.gid, Some(42));
    }

    #[test]
    fn parses_drive_open_url_and_raw_id() {
        let t1 =
            parse_workspace_target("https://drive.google.com/open?id=1DriveOpenId_123").unwrap();
        assert_eq!(t1.file_id, "1DriveOpenId_123");
        assert_eq!(t1.hint, TargetHint::Auto);

        let t2 = parse_workspace_target("1RawFileId_ABC-123").unwrap();
        assert_eq!(t2.file_id, "1RawFileId_ABC-123");
        assert_eq!(t2.hint, TargetHint::Auto);
    }

    #[test]
    fn cli_resolves_flags_and_subcommands() {
        let cli = Cli::parse_from(["gdocs-dash", "auth", "login"]);
        assert!(cli.wants_login());
        assert!(!cli.wants_auth_status());

        let cli = Cli::parse_from(["gdocs-dash", "--sheet", "1SheetXYZ", "--gid", "99"]);
        let target = cli.resolved_target().unwrap();
        assert_eq!(target.file_id, "1SheetXYZ");
        assert_eq!(target.hint, TargetHint::Sheet);
        assert_eq!(target.gid, Some(99));

        let cli = Cli::parse_from(["gdocs-dash", "--doc", "1DocABC"]);
        let target = cli.resolved_target().unwrap();
        assert_eq!(target.file_id, "1DocABC");
        assert_eq!(target.hint, TargetHint::Doc);
    }
}
