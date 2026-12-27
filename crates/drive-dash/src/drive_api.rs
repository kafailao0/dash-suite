//! Google Drive API v3 async client built on `dash_auth::TokenManager`.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use dash_auth::{TokenManager, SCOPE_DRIVE};
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, LOCATION, RANGE,
};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use crate::model::{
    DriveAbout, DriveCapabilities, DriveItem, DriveOwner, DrivePermission, ShortcutDetails,
    MIME_DOC, MIME_FOLDER, MIME_SHEET, MIME_SLIDE, ROOT_MY_DRIVE_ID, ROOT_RECENT_ID,
    ROOT_SHARED_DRIVES_ID, ROOT_SHARED_WITH_ME_ID, ROOT_STARRED_ID, ROOT_TRASH_ID,
};

const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";

const FILE_FIELDS: &str = "id,name,mimeType,size,modifiedTime,createdTime,starred,trashed,shared,owners(displayName,emailAddress,me),parents,webViewLink,thumbnailLink,hasThumbnail,md5Checksum,description,driveId,shortcutDetails(targetId,targetMimeType),capabilities(canEdit,canDelete,canTrash,canRename,canShare,canDownload,canAddChildren)";
const LIST_FIELDS: &str = "nextPageToken,files(id,name,mimeType,size,modifiedTime,createdTime,starred,trashed,shared,owners(displayName,emailAddress,me),parents,webViewLink,thumbnailLink,hasThumbnail,md5Checksum,description,driveId,shortcutDetails(targetId,targetMimeType),capabilities(canEdit,canDelete,canTrash,canRename,canShare,canDownload,canAddChildren))";
const PERM_FIELDS: &str =
    "permissions(id,type,role,emailAddress,displayName,domain,allowFileDiscovery)";

/// Resumable upload chunk size (4 MiB, multiple of 256 KiB as required by Google Drive API).
const UPLOAD_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const MULTIPART_LIMIT_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DriveApi {
    http: reqwest::Client,
    tokens: TokenManager,
}

#[derive(Debug, Clone)]
pub struct FileListPage {
    pub items: Vec<DriveItem>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiFileList {
    #[serde(default)]
    files: Vec<ApiFile>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiDrivesList {
    #[serde(default)]
    drives: Vec<ApiDrive>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiDrive {
    id: String,
    name: String,
    #[serde(default)]
    created_time: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiOwner {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    email_address: String,
    #[serde(default)]
    me: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiShortcutDetails {
    #[serde(default)]
    target_id: String,
    #[serde(default)]
    target_mime_type: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApiCapabilities {
    #[serde(default)]
    can_edit: bool,
    #[serde(default)]
    can_delete: bool,
    #[serde(default)]
    can_trash: bool,
    #[serde(default)]
    can_rename: bool,
    #[serde(default)]
    can_share: bool,
    #[serde(default)]
    can_download: bool,
    #[serde(default)]
    can_add_children: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiFile {
    id: String,
    name: String,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    starred: bool,
    #[serde(default)]
    trashed: bool,
    #[serde(default)]
    shared: bool,
    #[serde(default)]
    owners: Vec<ApiOwner>,
    #[serde(default)]
    parents: Vec<String>,
    #[serde(default)]
    web_view_link: Option<String>,
    #[serde(default)]
    thumbnail_link: Option<String>,
    #[serde(default)]
    has_thumbnail: bool,
    #[serde(default)]
    md5_checksum: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    drive_id: Option<String>,
    #[serde(default)]
    shortcut_details: Option<ApiShortcutDetails>,
    #[serde(default)]
    capabilities: Option<ApiCapabilities>,
}

impl From<ApiFile> for DriveItem {
    fn from(f: ApiFile) -> Self {
        let caps = f.capabilities.unwrap_or_default();
        Self {
            id: f.id,
            name: f.name,
            mime_type: f.mime_type,
            size: f.size.and_then(|s| s.parse::<u64>().ok()),
            modified_time: f.modified_time,
            created_time: f.created_time,
            starred: f.starred,
            trashed: f.trashed,
            shared: f.shared,
            owners: f
                .owners
                .into_iter()
                .map(|o| DriveOwner {
                    display_name: o.display_name,
                    email_address: o.email_address,
                    me: o.me,
                })
                .collect(),
            parents: f.parents,
            web_view_link: f.web_view_link,
            thumbnail_link: f.thumbnail_link,
            has_thumbnail: f.has_thumbnail,
            md5_checksum: f.md5_checksum,
            description: f.description,
            drive_id: f.drive_id,
            is_shared_drive: false,
            shortcut_details: f.shortcut_details.map(|s| ShortcutDetails {
                target_id: s.target_id,
                target_mime_type: s.target_mime_type,
            }),
            capabilities: DriveCapabilities {
                can_edit: caps.can_edit,
                can_delete: caps.can_delete,
                can_trash: caps.can_trash,
                can_rename: caps.can_rename,
                can_share: caps.can_share,
                can_download: caps.can_download,
                can_add_children: caps.can_add_children,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiPermissionList {
    #[serde(default)]
    permissions: Vec<ApiPermission>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiPermission {
    id: String,
    #[serde(rename = "type", default)]
    perm_type: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    email_address: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    allow_file_discovery: Option<bool>,
}

impl From<ApiPermission> for DrivePermission {
    fn from(p: ApiPermission) -> Self {
        Self {
            id: p.id,
            perm_type: p.perm_type,
            role: p.role,
            email_address: p.email_address,
            display_name: p.display_name,
            domain: p.domain,
            allow_file_discovery: p.allow_file_discovery,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiAbout {
    #[serde(default)]
    user: Option<ApiAboutUser>,
    #[serde(default)]
    storage_quota: Option<ApiStorageQuota>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiAboutUser {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    email_address: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiStorageQuota {
    #[serde(default)]
    usage: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// Escape single quotes and backslashes for Google Drive API query literals.
pub fn escape_drive_query_literal(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// Build a Google Drive v3 `q=` query string from user search input.
///
/// Supports friendly shorthands (`type:pdf`, `type:doc`, `type:sheet`, `type:slide`,
/// `type:folder`, `type:image`, `starred`, `owner:me`) combined with free-text search.
pub fn build_search_query(input: &str) -> String {
    let mut clauses = vec!["trashed = false".to_string()];
    let mut text_terms: Vec<String> = Vec::new();

    for token in input.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower == "starred" || lower == "is:starred" {
            clauses.push("starred = true".to_string());
        } else if lower == "owner:me" {
            clauses.push("'me' in owners".to_string());
        } else if let Some(kind) = lower.strip_prefix("type:") {
            match kind {
                "folder" | "dir" => clauses.push(format!("mimeType = '{MIME_FOLDER}'")),
                "doc" | "docs" | "document" => clauses.push(format!("mimeType = '{MIME_DOC}'")),
                "sheet" | "sheets" | "spreadsheet" => {
                    clauses.push(format!("mimeType = '{MIME_SHEET}'"))
                }
                "slide" | "slides" | "presentation" => {
                    clauses.push(format!("mimeType = '{MIME_SLIDE}'"))
                }
                "pdf" => clauses.push("mimeType = 'application/pdf'".to_string()),
                "image" | "img" => clauses.push("mimeType contains 'image/'".to_string()),
                "video" => clauses.push("mimeType contains 'video/'".to_string()),
                "audio" => clauses.push("mimeType contains 'audio/'".to_string()),
                "text" => clauses.push("mimeType contains 'text/'".to_string()),
                _ => text_terms.push(token.to_string()),
            }
        } else {
            text_terms.push(token.to_string());
        }
    }

    if !text_terms.is_empty() {
        let joined = escape_drive_query_literal(&text_terms.join(" "));
        clauses.push(format!(
            "(name contains '{joined}' or fullText contains '{joined}')"
        ));
    }

    clauses.join(" and ")
}

impl DriveApi {
    pub fn new(tokens: TokenManager) -> Self {
        Self {
            http: reqwest::Client::new(),
            tokens,
        }
    }

    pub async fn has_drive_scope(&self) -> bool {
        self.tokens.has_scope(SCOPE_DRIVE).await
    }

    async fn bearer_token(&self) -> Result<String> {
        self.tokens.access_token().await
    }

    /// Execute an HTTP request with automatic single-retry on `401 Unauthorized` via token refresh.
    async fn send_authed<F>(&self, build: F) -> Result<reqwest::Response>
    where
        F: Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    {
        let token = self.bearer_token().await?;
        let resp = build(&self.http, &token)
            .send()
            .await
            .context("Google Drive API request failed")?;

        if resp.status() == StatusCode::UNAUTHORIZED {
            let refreshed = self.tokens.force_refresh().await?;
            let retry = build(&self.http, &refreshed)
                .send()
                .await
                .context("Google Drive API retry after refresh failed")?;
            return Ok(retry);
        }

        Ok(resp)
    }

    async fn check_status(resp: reqwest::Response, op: &str) -> Result<reqwest::Response> {
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(msg) = v
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
            {
                let clean = msg.split_whitespace().collect::<Vec<_>>().join(" ");
                bail!("{op} failed ({status}): {clean}");
            }
        }
        let brief = body
            .split_whitespace()
            .take(30)
            .collect::<Vec<_>>()
            .join(" ");
        bail!("{op} failed ({status}): {brief}");
    }

    /// Fetch account identity and storage quota.
    pub async fn get_about(&self) -> Result<DriveAbout> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/about"))?;
        url.query_pairs_mut().append_pair(
            "fields",
            "user(displayName,emailAddress),storageQuota(usage,limit)",
        );

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive about").await?;
        let parsed: ApiAbout = resp.json().await.context("failed to decode Drive about")?;
        let user = parsed.user.unwrap_or(ApiAboutUser {
            display_name: String::new(),
            email_address: String::new(),
        });
        let quota = parsed.storage_quota.unwrap_or(ApiStorageQuota {
            usage: None,
            limit: None,
        });
        Ok(DriveAbout {
            user_email: user.email_address,
            display_name: user.display_name,
            storage_usage: quota.usage.and_then(|s| s.parse().ok()),
            storage_limit: quota.limit.and_then(|s| s.parse().ok()),
        })
    }

    /// List children of a folder ID or one of the 6 virtual roots.
    pub async fn list_folder(
        &self,
        folder_id: &str,
        page_token: Option<&str>,
    ) -> Result<FileListPage> {
        if folder_id == ROOT_SHARED_DRIVES_ID {
            return self.list_shared_drives(page_token).await;
        }

        let (q, order_by) = match folder_id {
            ROOT_MY_DRIVE_ID => (
                "'root' in parents and trashed = false".to_string(),
                "folder,name_natural",
            ),
            ROOT_SHARED_WITH_ME_ID => (
                "sharedWithMe = true and trashed = false".to_string(),
                "folder,modifiedTime desc",
            ),
            ROOT_STARRED_ID => (
                "starred = true and trashed = false".to_string(),
                "folder,modifiedTime desc",
            ),
            ROOT_RECENT_ID => (
                "trashed = false and mimeType != 'application/vnd.google-apps.folder'".to_string(),
                "viewedByMeTime desc,modifiedTime desc",
            ),
            ROOT_TRASH_ID => ("trashed = true".to_string(), "modifiedTime desc"),
            id => {
                let esc = escape_drive_query_literal(id);
                (
                    format!("'{esc}' in parents and trashed = false"),
                    "folder,name_natural",
                )
            }
        };

        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("q", &q)
                .append_pair("fields", LIST_FIELDS)
                .append_pair("pageSize", "150")
                .append_pair("orderBy", order_by)
                .append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true");
            if let Some(pt) = page_token {
                pairs.append_pair("pageToken", pt);
            }
        }

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive list").await?;
        let list: ApiFileList = resp.json().await.context("failed to decode Drive list")?;
        Ok(FileListPage {
            items: list.files.into_iter().map(DriveItem::from).collect(),
            next_page_token: list.next_page_token,
        })
    }

    async fn list_shared_drives(&self, page_token: Option<&str>) -> Result<FileListPage> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/drives"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("pageSize", "100")
                .append_pair("fields", "nextPageToken,drives(id,name,createdTime)");
            if let Some(pt) = page_token {
                pairs.append_pair("pageToken", pt);
            }
        }

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive list shared drives").await?;
        let list: ApiDrivesList = resp
            .json()
            .await
            .context("failed to decode shared drives list")?;

        let items = list
            .drives
            .into_iter()
            .map(|d| DriveItem {
                id: d.id.clone(),
                name: d.name,
                mime_type: MIME_FOLDER.to_string(),
                created_time: d.created_time,
                modified_time: d.created_time,
                shared: true,
                drive_id: Some(d.id.clone()),
                is_shared_drive: true,
                web_view_link: Some(format!("https://drive.google.com/drive/folders/{}", d.id)),
                capabilities: DriveCapabilities {
                    can_add_children: true,
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();

        Ok(FileListPage {
            items,
            next_page_token: list.next_page_token,
        })
    }

    /// Global Google Drive search.
    pub async fn search_files(
        &self,
        raw_query: &str,
        page_token: Option<&str>,
    ) -> Result<FileListPage> {
        let q = build_search_query(raw_query);
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("q", &q)
                .append_pair("fields", LIST_FIELDS)
                .append_pair("pageSize", "100")
                .append_pair("orderBy", "modifiedTime desc")
                .append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true");
            if let Some(pt) = page_token {
                pairs.append_pair("pageToken", pt);
            }
        }

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive search").await?;
        let list: ApiFileList = resp.json().await.context("failed to decode Drive search")?;
        Ok(FileListPage {
            items: list.files.into_iter().map(DriveItem::from).collect(),
            next_page_token: list.next_page_token,
        })
    }

    /// Fetch full metadata for a single file or folder ID.
    pub async fn get_file(&self, file_id: &str) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive get file").await?;
        let file: ApiFile = resp.json().await.context("failed to decode Drive file")?;
        Ok(DriveItem::from(file))
    }

    /// Download raw file bytes (optionally capped via HTTP `Range` for fast previews).
    pub async fn download_bytes(&self, file_id: &str, max_bytes: Option<usize>) -> Result<Vec<u8>> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("alt", "media")
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| {
                let mut req = http.get(url.clone()).bearer_auth(tok);
                if let Some(limit) = max_bytes {
                    if limit > 0 {
                        req = req.header(RANGE, format!("bytes=0-{}", limit - 1));
                    }
                }
                req
            })
            .await?;
        let resp = Self::check_status(resp, "Drive download").await?;
        let bytes = resp.bytes().await.context("failed to read file bytes")?;
        Ok(bytes.to_vec())
    }

    /// Export a Google Workspace file (Docs/Sheets/Slides/Drawing) to `export_mime`.
    pub async fn export_bytes(&self, file_id: &str, export_mime: &str) -> Result<Vec<u8>> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}/export"))?;
        url.query_pairs_mut().append_pair("mimeType", export_mime);

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive export").await?;
        let bytes = resp
            .bytes()
            .await
            .context("failed to read exported bytes")?;
        Ok(bytes.to_vec())
    }

    /// Fetch a Drive thumbnail image URL for Kitty preview.
    pub async fn fetch_thumbnail(&self, thumbnail_url: &str) -> Result<Vec<u8>> {
        // Request a sharper thumbnail when Google serves `=s220` default thumbnails.
        let upgraded = if let Some(idx) = thumbnail_url.rfind("=s") {
            let suffix = &thumbnail_url[idx + 2..];
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
                format!("{}=s800", &thumbnail_url[..idx])
            } else {
                thumbnail_url.to_string()
            }
        } else {
            thumbnail_url.to_string()
        };

        let resp = self
            .send_authed(|http, tok| http.get(&upgraded).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive thumbnail").await?;
        let bytes = resp.bytes().await.context("failed to read thumbnail")?;
        Ok(bytes.to_vec())
    }

    /// Stream-download or export a file to `dest_path`, invoking `on_progress(pct)` as chunks arrive.
    pub async fn download_to_path<F>(
        &self,
        file_id: &str,
        export_mime: Option<&str>,
        expected_size: Option<u64>,
        dest_path: &Path,
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(Option<u8>),
    {
        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let mut url = match export_mime {
            Some(mime) => {
                let mut u = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}/export"))?;
                u.query_pairs_mut().append_pair("mimeType", mime);
                u
            }
            None => {
                let mut u = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
                u.query_pairs_mut()
                    .append_pair("alt", "media")
                    .append_pair("supportsAllDrives", "true");
                u
            }
        };
        let _ = &mut url;

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let mut resp = Self::check_status(resp, "Drive file download").await?;

        let total = resp.content_length().or(expected_size);
        let mut out = File::create(dest_path)
            .await
            .with_context(|| format!("failed to create {}", dest_path.display()))?;
        let mut written: u64 = 0;

        while let Some(chunk) = resp.chunk().await? {
            out.write_all(&chunk).await?;
            written = written.saturating_add(chunk.len() as u64);
            let pct = total
                .filter(|&t| t > 0)
                .map(|t| ((written.saturating_mul(100)) / t).min(100) as u8);
            on_progress(pct);
        }
        out.flush().await?;
        on_progress(Some(100));
        Ok(written)
    }

    /// Create an empty file, folder, or blank Google Workspace document.
    pub async fn create_item(
        &self,
        parent_id: &str,
        name: &str,
        mime_type: &str,
    ) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let mut meta = json!({
            "name": name,
            "mimeType": mime_type,
        });
        if !parent_id.is_empty() && !parent_id.starts_with("__") {
            meta["parents"] = json!([parent_id]);
        }

        let resp = self
            .send_authed(|http, tok| http.post(url.clone()).bearer_auth(tok).json(&meta))
            .await?;
        let resp = Self::check_status(resp, "Drive create").await?;
        let created: ApiFile = resp
            .json()
            .await
            .context("failed to decode created Drive item")?;
        Ok(DriveItem::from(created))
    }

    /// Upload a local file into `parent_id`, choosing multipart (`<= 5 MiB`) or resumable upload.
    pub async fn upload_file<F>(
        &self,
        parent_id: &str,
        local_path: &Path,
        name_override: Option<&str>,
        mut on_progress: F,
    ) -> Result<DriveItem>
    where
        F: FnMut(Option<u8>),
    {
        let meta_fs = tokio::fs::metadata(local_path)
            .await
            .with_context(|| format!("failed to stat {}", local_path.display()))?;
        let total_size = meta_fs.len();
        let file_name = name_override
            .map(ToString::to_string)
            .or_else(|| {
                local_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            })
            .ok_or_else(|| anyhow!("invalid local filename {}", local_path.display()))?;
        let mime = guess_mime_from_path(local_path);

        if total_size <= MULTIPART_LIMIT_BYTES {
            let content = tokio::fs::read(local_path)
                .await
                .with_context(|| format!("failed to read {}", local_path.display()))?;
            on_progress(Some(25));
            let item = self
                .upload_multipart(parent_id, &file_name, mime, &content)
                .await?;
            on_progress(Some(100));
            return Ok(item);
        }

        self.upload_resumable(
            parent_id,
            &file_name,
            mime,
            local_path,
            total_size,
            on_progress,
        )
        .await
    }

    async fn upload_multipart(
        &self,
        parent_id: &str,
        file_name: &str,
        mime: &str,
        content: &[u8],
    ) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_UPLOAD_BASE}/files"))?;
        url.query_pairs_mut()
            .append_pair("uploadType", "multipart")
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let mut meta = json!({ "name": file_name });
        if !parent_id.is_empty() && !parent_id.starts_with("__") {
            meta["parents"] = json!([parent_id]);
        }
        let meta_json = serde_json::to_string(&meta)?;

        let boundary = "dash_suite_drive_boundary_7f9a3b";
        let mut body = Vec::with_capacity(meta_json.len() + content.len() + 256);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta_json}\r\n--{boundary}\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let content_type = format!("multipart/related; boundary={boundary}");
        let resp = self
            .send_authed(|http, tok| {
                http.post(url.clone())
                    .bearer_auth(tok)
                    .header(CONTENT_TYPE, &content_type)
                    .body(body.clone())
            })
            .await?;
        let resp = Self::check_status(resp, "Drive multipart upload").await?;
        let item: ApiFile = resp
            .json()
            .await
            .context("failed to decode uploaded Drive file")?;
        Ok(DriveItem::from(item))
    }

    async fn upload_resumable<F>(
        &self,
        parent_id: &str,
        file_name: &str,
        mime: &str,
        local_path: &Path,
        total_size: u64,
        mut on_progress: F,
    ) -> Result<DriveItem>
    where
        F: FnMut(Option<u8>),
    {
        let mut init_url = Url::parse(&format!("{DRIVE_UPLOAD_BASE}/files"))?;
        init_url
            .query_pairs_mut()
            .append_pair("uploadType", "resumable")
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let mut meta = json!({ "name": file_name });
        if !parent_id.is_empty() && !parent_id.starts_with("__") {
            meta["parents"] = json!([parent_id]);
        }

        let init_resp = self
            .send_authed(|http, tok| {
                http.post(init_url.clone())
                    .bearer_auth(tok)
                    .header("X-Upload-Content-Type", mime)
                    .header("X-Upload-Content-Length", total_size.to_string())
                    .json(&meta)
            })
            .await?;
        let init_resp = Self::check_status(init_resp, "Drive resumable init").await?;
        let session_uri = init_resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| anyhow!("Drive resumable upload missing Location header"))?
            .to_string();

        let mut file = File::open(local_path).await?;
        let mut offset: u64 = 0;
        let mut buf = vec![0u8; UPLOAD_CHUNK_BYTES];

        loop {
            let mut filled = 0usize;
            while filled < buf.len() {
                let n = file.read(&mut buf[filled..]).await?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            let chunk = buf[..filled].to_vec();
            let end = offset + (filled as u64) - 1;
            let range = format!("bytes {offset}-{end}/{total_size}");
            let token = self.bearer_token().await?;

            let resp = self
                .http
                .put(&session_uri)
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header(CONTENT_TYPE, mime)
                .header(CONTENT_LENGTH, filled.to_string())
                .header(CONTENT_RANGE, range)
                .body(chunk)
                .send()
                .await
                .context("Drive resumable chunk upload failed")?;

            offset += filled as u64;
            let pct = ((offset.saturating_mul(100)) / total_size.max(1)).min(100) as u8;
            on_progress(Some(pct));

            if resp.status() == StatusCode::PERMANENT_REDIRECT || resp.status().as_u16() == 308 {
                continue;
            }
            if resp.status().is_success() {
                let uploaded: ApiFile = resp
                    .json()
                    .await
                    .context("failed to decode resumable upload response")?;
                return Ok(DriveItem::from(uploaded));
            }
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("Drive resumable chunk failed ({status}): {text}");
        }

        bail!("Drive resumable upload ended unexpectedly before completion");
    }

    /// Update an existing Drive file's binary/text media content (used for `$EDITOR` sync-back).
    pub async fn update_file_content(
        &self,
        file_id: &str,
        content: Vec<u8>,
        mime_type: &str,
    ) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_UPLOAD_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("uploadType", "media")
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| {
                http.patch(url.clone())
                    .bearer_auth(tok)
                    .header(CONTENT_TYPE, mime_type)
                    .body(content.clone())
            })
            .await?;
        let resp = Self::check_status(resp, "Drive update content").await?;
        let updated: ApiFile = resp
            .json()
            .await
            .context("failed to decode updated Drive item")?;
        Ok(DriveItem::from(updated))
    }

    /// Rename a file or folder.
    pub async fn rename_file(&self, file_id: &str, new_name: &str) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let body = json!({ "name": new_name });
        let resp = self
            .send_authed(|http, tok| http.patch(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive rename").await?;
        Ok(DriveItem::from(resp.json::<ApiFile>().await?))
    }

    /// Star or unstar a file or folder.
    pub async fn set_starred(&self, file_id: &str, starred: bool) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let body = json!({ "starred": starred });
        let resp = self
            .send_authed(|http, tok| http.patch(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive star").await?;
        Ok(DriveItem::from(resp.json::<ApiFile>().await?))
    }

    /// Move a file to Trash (`trashed = true`) or restore it (`trashed = false`).
    pub async fn set_trashed(&self, file_id: &str, trashed: bool) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let body = json!({ "trashed": trashed });
        let resp = self
            .send_authed(|http, tok| http.patch(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive trash/restore").await?;
        Ok(DriveItem::from(resp.json::<ApiFile>().await?))
    }

    /// Permanently delete a file or folder.
    pub async fn delete_permanently(&self, file_id: &str) -> Result<()> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        url.query_pairs_mut()
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| http.delete(url.clone()).bearer_auth(tok))
            .await?;
        let _ = Self::check_status(resp, "Drive permanent delete").await?;
        Ok(())
    }

    /// Move a file or folder to `new_parent_id`.
    pub async fn move_file(
        &self,
        file_id: &str,
        old_parents: &[String],
        new_parent_id: &str,
    ) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("addParents", new_parent_id)
                .append_pair("fields", FILE_FIELDS)
                .append_pair("supportsAllDrives", "true");
            if !old_parents.is_empty() {
                pairs.append_pair("removeParents", &old_parents.join(","));
            }
        }

        let body = json!({});
        let resp = self
            .send_authed(|http, tok| http.patch(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive move").await?;
        Ok(DriveItem::from(resp.json::<ApiFile>().await?))
    }

    /// Copy a file into `new_parent_id`.
    pub async fn copy_file(
        &self,
        file_id: &str,
        new_parent_id: &str,
        name_override: Option<&str>,
    ) -> Result<DriveItem> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}/copy"))?;
        url.query_pairs_mut()
            .append_pair("fields", FILE_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let mut body = json!({ "parents": [new_parent_id] });
        if let Some(name) = name_override {
            body["name"] = json!(name);
        }

        let resp = self
            .send_authed(|http, tok| http.post(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive copy").await?;
        Ok(DriveItem::from(resp.json::<ApiFile>().await?))
    }

    /// List sharing permissions on a file or folder.
    pub async fn list_permissions(&self, file_id: &str) -> Result<Vec<DrivePermission>> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}/permissions"))?;
        url.query_pairs_mut()
            .append_pair("fields", PERM_FIELDS)
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| http.get(url.clone()).bearer_auth(tok))
            .await?;
        let resp = Self::check_status(resp, "Drive list permissions").await?;
        let list: ApiPermissionList = resp
            .json()
            .await
            .context("failed to decode Drive permissions")?;
        Ok(list
            .permissions
            .into_iter()
            .map(DrivePermission::from)
            .collect())
    }

    /// Create a new permission (`user`, `group`, `domain`, or `anyone`).
    pub async fn create_permission(
        &self,
        file_id: &str,
        perm_type: &str,
        role: &str,
        email: Option<&str>,
        send_notification_email: bool,
    ) -> Result<DrivePermission> {
        let mut url = Url::parse(&format!("{DRIVE_API_BASE}/files/{file_id}/permissions"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair(
                    "fields",
                    "id,type,role,emailAddress,displayName,domain,allowFileDiscovery",
                )
                .append_pair("supportsAllDrives", "true");
            if perm_type == "user" || perm_type == "group" {
                pairs.append_pair(
                    "sendNotificationEmail",
                    if send_notification_email {
                        "true"
                    } else {
                        "false"
                    },
                );
            }
        }

        let mut body = json!({
            "type": perm_type,
            "role": role,
        });
        if let Some(addr) = email {
            body["emailAddress"] = json!(addr.trim());
        }

        let resp = self
            .send_authed(|http, tok| http.post(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive create permission").await?;
        Ok(DrivePermission::from(resp.json::<ApiPermission>().await?))
    }

    /// Update an existing permission's role (`reader`, `commenter`, `writer`).
    pub async fn update_permission(
        &self,
        file_id: &str,
        permission_id: &str,
        role: &str,
    ) -> Result<DrivePermission> {
        let mut url = Url::parse(&format!(
            "{DRIVE_API_BASE}/files/{file_id}/permissions/{permission_id}"
        ))?;
        url.query_pairs_mut()
            .append_pair(
                "fields",
                "id,type,role,emailAddress,displayName,domain,allowFileDiscovery",
            )
            .append_pair("supportsAllDrives", "true");

        let body = json!({ "role": role });
        let resp = self
            .send_authed(|http, tok| http.patch(url.clone()).bearer_auth(tok).json(&body))
            .await?;
        let resp = Self::check_status(resp, "Drive update permission").await?;
        Ok(DrivePermission::from(resp.json::<ApiPermission>().await?))
    }

    /// Remove an existing permission from a file or folder.
    pub async fn delete_permission(&self, file_id: &str, permission_id: &str) -> Result<()> {
        let mut url = Url::parse(&format!(
            "{DRIVE_API_BASE}/files/{file_id}/permissions/{permission_id}"
        ))?;
        url.query_pairs_mut()
            .append_pair("supportsAllDrives", "true");

        let resp = self
            .send_authed(|http, tok| http.delete(url.clone()).bearer_auth(tok))
            .await?;
        let _ = Self::check_status(resp, "Drive delete permission").await?;
        Ok(())
    }
}

/// Guess a reasonable MIME type from a local file extension for uploads.
pub fn guess_mime_from_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "log") => "text/plain",
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js") => "application/javascript",
        Some(
            "ts" | "tsx" | "jsx" | "rs" | "py" | "go" | "c" | "h" | "cpp" | "sh" | "toml" | "yaml"
            | "yml",
        ) => "text/plain",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("mp4") => "video/mp4",
        Some("mp3") => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_search_query_handles_shorthands_and_escaping() {
        assert_eq!(
            build_search_query("quarterly report"),
            "trashed = false and (name contains 'quarterly report' or fullText contains 'quarterly report')"
        );
        assert_eq!(
            build_search_query("type:pdf owner:me starred Q4'26"),
            "trashed = false and mimeType = 'application/pdf' and 'me' in owners and starred = true and (name contains 'Q4\\'26' or fullText contains 'Q4\\'26')"
        );
        assert_eq!(
            build_search_query("type:folder"),
            "trashed = false and mimeType = 'application/vnd.google-apps.folder'"
        );
    }

    #[test]
    fn guess_mime_from_path_covers_common_types() {
        assert_eq!(guess_mime_from_path(Path::new("notes.md")), "text/markdown");
        assert_eq!(guess_mime_from_path(Path::new("chart.png")), "image/png");
        assert_eq!(
            guess_mime_from_path(Path::new("doc.pdf")),
            "application/pdf"
        );
        assert_eq!(
            guess_mime_from_path(Path::new("blob.unknown")),
            "application/octet-stream"
        );
    }
}
