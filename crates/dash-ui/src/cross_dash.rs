//! Shared cross-dash URL classification and sibling-binary launching helpers.
//!
//! Enables all `dash-suite` applications (`gmail-dash`, `drive-dash`, `gdocs-dash`, `keep-dash`,
//! `cal-dash`) to route Google Docs, Sheets, Drive, and Calendar URLs consistently to sibling
//! terminal dashboards (in-place or in a new `kmux` tab) with graceful browser fallback.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use url::Url;

use crate::terminal::is_kmux_managed;

/// Resolved target application for a Google Workspace or web URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossDashTarget {
    GdocsDash { url: String },
    DriveDash { url: String },
    CalDash { url: String },
    Browser { url: String },
}

impl CrossDashTarget {
    /// Return the underlying URL string.
    pub fn url(&self) -> &str {
        match self {
            CrossDashTarget::GdocsDash { url }
            | CrossDashTarget::DriveDash { url }
            | CrossDashTarget::CalDash { url }
            | CrossDashTarget::Browser { url } => url.as_str(),
        }
    }
}

/// Classify a URL into the appropriate sibling `dash-suite` app or external browser.
///
/// - `docs.google.com/document/d/...` or `docs.google.com/spreadsheets/d/...`
///   (including optional `/u/<N>/` account segments) → [`CrossDashTarget::GdocsDash`]
/// - `drive.google.com/...` → [`CrossDashTarget::DriveDash`]
/// - `calendar.google.com/...` or `(www.)google.com/calendar/...` → [`CrossDashTarget::CalDash`]
/// - Everything else → [`CrossDashTarget::Browser`]
pub fn classify_cross_dash_url(raw: &str) -> CrossDashTarget {
    let trimmed = raw.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return CrossDashTarget::Browser {
            url: trimmed.to_string(),
        };
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return CrossDashTarget::Browser {
            url: trimmed.to_string(),
        };
    }
    let Some(host) = parsed.host_str() else {
        return CrossDashTarget::Browser {
            url: trimmed.to_string(),
        };
    };
    let host_lc = host.to_ascii_lowercase();
    let path = parsed.path();

    if host_lc == "docs.google.com" && is_gdocs_or_gsheets_path(path) {
        return CrossDashTarget::GdocsDash {
            url: trimmed.to_string(),
        };
    }
    if host_lc == "drive.google.com" {
        return CrossDashTarget::DriveDash {
            url: trimmed.to_string(),
        };
    }
    if host_lc == "calendar.google.com"
        || ((host_lc == "www.google.com" || host_lc == "google.com")
            && (path == "/calendar" || path.starts_with("/calendar/")))
    {
        return CrossDashTarget::CalDash {
            url: trimmed.to_string(),
        };
    }

    CrossDashTarget::Browser {
        url: trimmed.to_string(),
    }
}

fn is_gdocs_or_gsheets_path(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 3 {
        return false;
    }
    if !matches!(segs[0], "document" | "spreadsheets") {
        return false;
    }
    // `/document/d/<id>...` or `/document/u/<n>/d/<id>...`
    if segs[1] == "d" && !segs[2].is_empty() {
        return true;
    }
    if segs.len() >= 5 && segs[1] == "u" && segs[3] == "d" && !segs[4].is_empty() {
        return true;
    }
    false
}

/// Locate a sibling `dash-suite` binary by checking:
/// 1. Same directory as the currently running executable
/// 2. `~/.local/bin/<bin_name>`
/// 3. Directories listed on `$PATH`
pub fn resolve_sibling_binary(bin_name: &str) -> Option<PathBuf> {
    if bin_name.trim().is_empty() {
        return None;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin").join(bin_name);
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Build `(bin_name, tab_title, cli_args)` for launching a sibling dash binary,
/// or `None` when `target` should open in an external browser.
pub fn build_target_args(
    target: &CrossDashTarget,
    account: Option<&str>,
) -> Option<(&'static str, &'static str, Vec<String>)> {
    let mut args = Vec::new();
    if let Some(acct) = account.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--account".to_string());
        args.push(acct.to_string());
    }
    match target {
        CrossDashTarget::GdocsDash { url } => {
            args.push("--open".to_string());
            args.push(url.clone());
            Some(("gdocs-dash", "gdocs-dash", args))
        }
        CrossDashTarget::DriveDash { url } => {
            args.push("--open".to_string());
            args.push(url.clone());
            Some(("drive-dash", "drive-dash", args))
        }
        CrossDashTarget::CalDash { url } => {
            args.push("--event".to_string());
            args.push(url.clone());
            Some(("cal-dash", "cal-dash", args))
        }
        CrossDashTarget::Browser { .. } => None,
    }
}

fn resolve_kmux_binary() -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin").join("kmux");
        if local_bin.is_file() {
            return local_bin;
        }
    }
    PathBuf::from("kmux")
}

/// Spawn `bin` with `args` in a new `kmux` tab (`--location after`) when running inside a
/// `kitty-mux` managed session. Returns `true` if `kmux new-tab` exited successfully.
pub fn spawn_in_kmux_tab(title: &str, bin: &Path, args: &[String]) -> bool {
    if !is_kmux_managed() {
        return false;
    }
    let kmux_bin = resolve_kmux_binary();
    Command::new(kmux_bin)
        .args(["new-tab", "--location", "after", "--title", title, "--"])
        .arg(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_cross_dash_url_routes_docs_sheets_drive_calendar_and_browser() {
        assert_eq!(
            classify_cross_dash_url("https://docs.google.com/document/d/1abcDef/edit"),
            CrossDashTarget::GdocsDash {
                url: "https://docs.google.com/document/d/1abcDef/edit".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("https://docs.google.com/spreadsheets/u/1/d/9xyz/edit#gid=0"),
            CrossDashTarget::GdocsDash {
                url: "https://docs.google.com/spreadsheets/u/1/d/9xyz/edit#gid=0".to_string()
            }
        );
        // Slides falls back to Browser (not gdocs-dash)
        assert_eq!(
            classify_cross_dash_url("https://docs.google.com/presentation/d/1slide/edit"),
            CrossDashTarget::Browser {
                url: "https://docs.google.com/presentation/d/1slide/edit".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("https://drive.google.com/file/d/file123/view"),
            CrossDashTarget::DriveDash {
                url: "https://drive.google.com/file/d/file123/view".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("https://calendar.google.com/calendar/event?eid=YWJj"),
            CrossDashTarget::CalDash {
                url: "https://calendar.google.com/calendar/event?eid=YWJj".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("https://www.google.com/calendar/event?eid=YWJj"),
            CrossDashTarget::CalDash {
                url: "https://www.google.com/calendar/event?eid=YWJj".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("https://meet.google.com/abc-defg-hij"),
            CrossDashTarget::Browser {
                url: "https://meet.google.com/abc-defg-hij".to_string()
            }
        );
        assert_eq!(
            classify_cross_dash_url("not a valid url"),
            CrossDashTarget::Browser {
                url: "not a valid url".to_string()
            }
        );
    }

    #[test]
    fn build_target_args_formats_account_and_flags() {
        let gdocs = CrossDashTarget::GdocsDash {
            url: "https://docs.google.com/document/d/abc/edit".to_string(),
        };
        assert_eq!(
            build_target_args(&gdocs, Some("work")),
            Some((
                "gdocs-dash",
                "gdocs-dash",
                vec![
                    "--account".to_string(),
                    "work".to_string(),
                    "--open".to_string(),
                    "https://docs.google.com/document/d/abc/edit".to_string(),
                ]
            ))
        );

        let drive = CrossDashTarget::DriveDash {
            url: "https://drive.google.com/drive/folders/xyz".to_string(),
        };
        assert_eq!(
            build_target_args(&drive, None),
            Some((
                "drive-dash",
                "drive-dash",
                vec![
                    "--open".to_string(),
                    "https://drive.google.com/drive/folders/xyz".to_string(),
                ]
            ))
        );

        let cal = CrossDashTarget::CalDash {
            url: "https://calendar.google.com/calendar/event?eid=123".to_string(),
        };
        assert_eq!(
            build_target_args(&cal, Some("personal")),
            Some((
                "cal-dash",
                "cal-dash",
                vec![
                    "--account".to_string(),
                    "personal".to_string(),
                    "--event".to_string(),
                    "https://calendar.google.com/calendar/event?eid=123".to_string(),
                ]
            ))
        );

        let web = CrossDashTarget::Browser {
            url: "https://example.com".to_string(),
        };
        assert_eq!(build_target_args(&web, Some("work")), None);
    }

    #[test]
    fn resolve_sibling_binary_rejects_empty_and_missing_names() {
        assert!(resolve_sibling_binary("").is_none());
        assert!(resolve_sibling_binary("definitely-missing-dash-binary-xyz").is_none());
    }
}
