//! Official Google Drive API v3 async client (`files.*`, `comments.*`, `replies.*`,
//! `permissions.*`, `changes.*`, `about.get`).

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use dash_auth::TokenManager;
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde_json::json;

use crate::api::format_google_api_error;
use crate::model::{
    CommentAuthor, DashboardTab, DriveAbout, DriveCapabilities, DriveComment, DriveFile,
    DrivePermission, DriveReply, DriveUser, FileKind, QuotedFileContent, TypeFilter,
    MIME_GOOGLE_DOC, MIME_GOOGLE_SHEET,
};

const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";

const FILE_FIELDS: &str = "id,name,mimeType,modifiedTime,viewedByMeTime,sharedWithMeTime,createdTime,starred,shared,ownedByMe,owners(displayName,emailAddress,permissionId,me),lastModifyingUser(displayName,emailAddress,permissionId,me),webViewLink,parents,capabilities(canEdit,canComment,canShare,canRename,canTrash)";
const LIST_FIELDS: &str = "nextPageToken,files(id,name,mimeType,modifiedTime,viewedByMeTime,sharedWithMeTime,createdTime,starred,shared,ownedByMe,owners(displayName,emailAddress,permissionId,me),lastModifyingUser(displayName,emailAddress,permissionId,me),webViewLink,parents,capabilities(canEdit,canComment,canShare,canRename,canTrash))";
const COMMENT_FIELDS: &str = "id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,resolved,deleted,anchor,quotedFileContent(mimeType,value),replies(id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,action,deleted)";
const COMMENTS_LIST_FIELDS: &str = "nextPageToken,comments(id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,resolved,deleted,anchor,quotedFileContent(mimeType,value),replies(id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,action,deleted))";
const PERM_FIELDS: &str =
    "permissions(id,type,role,emailAddress,displayName,domain,allowFileDiscovery)";

/// Page of Google Docs/Sheets returned by `files.list`.
#[derive(Debug, Clone)]
pub struct FileListPage {
    pub files: Vec<DriveFile>,
    pub next_page_token: Option<String>,
}

/// Result of polling Drive v3 `changes.list`.
#[derive(Debug, Clone)]
pub struct ChangesPage {
    pub changed_file_ids: Vec<String>,
    pub new_start_page_token: Option<String>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DriveClient {
    http: reqwest::Client,
    tokens: TokenManager,
}

impl DriveClient {
    pub fn new(tokens: TokenManager) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("gdocs-dash/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self { http, tokens })
    }

    pub fn token_manager(&self) -> &TokenManager {
        &self.tokens
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    async fn bearer(&self) -> Result<String> {
        let token = self.tokens.access_token().await?;
        Ok(format!("Bearer {token}"))
    }

    /// `GET /drive/v3/about?fields=user(...)`
    pub async fn about(&self) -> Result<DriveAbout> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/about"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", "user(displayName,emailAddress,permissionId,me)")])
            .send()
            .await
            .context("Drive about.get request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiAbout =
            serde_json::from_str(&body).context("failed to parse Drive about response")?;
        let mut user = parsed.user.into_model();
        user.me = true;
        Ok(DriveAbout { user })
    }

    /// `GET /drive/v3/files` scoped to Google Docs and Google Sheets for the active tab/search.
    pub async fn list_files(
        &self,
        tab: DashboardTab,
        type_filter: TypeFilter,
        search_query: Option<&str>,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<FileListPage> {
        let auth = self.bearer().await?;
        let q = build_drive_list_query(tab, type_filter, search_query);
        let order_by = match tab {
            DashboardTab::Shared => "sharedWithMeTime desc, modifiedTime desc",
            _ => "modifiedTime desc",
        };
        let mut params = vec![
            ("q", q),
            ("fields", LIST_FIELDS.to_string()),
            ("orderBy", order_by.to_string()),
            ("pageSize", page_size.clamp(1, 100).to_string()),
            ("supportsAllDrives", "true".to_string()),
            ("includeItemsFromAllDrives", "true".to_string()),
        ];
        if let Some(tok) = page_token {
            params.push(("pageToken", tok.to_string()));
        }

        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/files"))
            .header(AUTHORIZATION, auth)
            .query(&params)
            .send()
            .await
            .context("Drive files.list request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiFileList =
            serde_json::from_str(&body).context("failed to parse Drive files.list response")?;
        let files = parsed
            .files
            .into_iter()
            .filter_map(ApiFile::into_model)
            .collect();
        Ok(FileListPage {
            files,
            next_page_token: parsed.next_page_token,
        })
    }

    /// `GET /drive/v3/files/{fileId}`
    pub async fn get_file(&self, file_id: &str) -> Result<DriveFile> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/files/{file_id}"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", FILE_FIELDS), ("supportsAllDrives", "true")])
            .send()
            .await
            .context("Drive files.get request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiFile =
            serde_json::from_str(&body).context("failed to parse Drive files.get response")?;
        parsed
            .into_model()
            .ok_or_else(|| anyhow::anyhow!("File `{file_id}` is not a Google Doc or Google Sheet"))
    }

    /// `PATCH /drive/v3/files/{fileId}` toggling `starred`.
    pub async fn set_starred(&self, file_id: &str, starred: bool) -> Result<DriveFile> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .patch(format!("{DRIVE_API_BASE}/files/{file_id}"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", FILE_FIELDS), ("supportsAllDrives", "true")])
            .json(&json!({ "starred": starred }))
            .send()
            .await
            .context("Drive files.update (starred) request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiFile =
            serde_json::from_str(&body).context("failed to parse Drive files.update response")?;
        parsed
            .into_model()
            .ok_or_else(|| anyhow::anyhow!("Updated file `{file_id}` has unsupported MIME type"))
    }

    /// `POST /drive/v3/files` creating a new blank Google Doc or Google Sheet in My Drive root.
    pub async fn create_file(&self, title: &str, kind: FileKind) -> Result<DriveFile> {
        let auth = self.bearer().await?;
        let clean_title = if title.trim().is_empty() {
            match kind {
                FileKind::Doc => "Untitled document",
                FileKind::Sheet => "Untitled spreadsheet",
            }
        } else {
            title.trim()
        };
        let resp = self
            .http
            .post(format!("{DRIVE_API_BASE}/files"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", FILE_FIELDS), ("supportsAllDrives", "true")])
            .json(&json!({
                "name": clean_title,
                "mimeType": kind.mime_type(),
            }))
            .send()
            .await
            .context("Drive files.create request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiFile =
            serde_json::from_str(&body).context("failed to parse Drive files.create response")?;
        parsed
            .into_model()
            .ok_or_else(|| anyhow::anyhow!("Created file returned unexpected MIME type"))
    }

    /// `GET /drive/v3/files/{fileId}/comments`
    pub async fn list_comments(&self, file_id: &str) -> Result<Vec<DriveComment>> {
        let auth = self.bearer().await?;
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..5 {
            let mut params = vec![
                ("fields", COMMENTS_LIST_FIELDS.to_string()),
                ("includeDeleted", "false".to_string()),
                ("pageSize", "100".to_string()),
            ];
            if let Some(tok) = &page_token {
                params.push(("pageToken", tok.clone()));
            }
            let resp = self
                .http
                .get(format!("{DRIVE_API_BASE}/files/{file_id}/comments"))
                .header(AUTHORIZATION, &auth)
                .query(&params)
                .send()
                .await
                .context("Drive comments.list request failed")?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format_google_api_error("Drive", status, &body));
            }
            let parsed: ApiCommentList = serde_json::from_str(&body)
                .context("failed to parse Drive comments.list response")?;
            all.extend(
                parsed
                    .comments
                    .into_iter()
                    .map(ApiComment::into_model)
                    .filter(|c| !c.deleted),
            );
            page_token = parsed.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// `POST /drive/v3/files/{fileId}/comments`
    pub async fn create_comment(
        &self,
        file_id: &str,
        content: &str,
        quoted_text: Option<&str>,
    ) -> Result<DriveComment> {
        let auth = self.bearer().await?;
        let mut payload = json!({ "content": content });
        if let Some(q) = quoted_text.map(str::trim).filter(|s| !s.is_empty()) {
            payload["quotedFileContent"] = json!({
                "mimeType": "text/plain",
                "value": q,
            });
        }
        let resp = self
            .http
            .post(format!("{DRIVE_API_BASE}/files/{file_id}/comments"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", COMMENT_FIELDS)])
            .json(&payload)
            .send()
            .await
            .context("Drive comments.create request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiComment = serde_json::from_str(&body)
            .context("failed to parse Drive comments.create response")?;
        Ok(parsed.into_model())
    }

    /// `PATCH /drive/v3/files/{fileId}/comments/{commentId}`
    pub async fn update_comment(
        &self,
        file_id: &str,
        comment_id: &str,
        content: &str,
    ) -> Result<DriveComment> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .patch(format!(
                "{DRIVE_API_BASE}/files/{file_id}/comments/{comment_id}"
            ))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", COMMENT_FIELDS)])
            .json(&json!({ "content": content }))
            .send()
            .await
            .context("Drive comments.update request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiComment = serde_json::from_str(&body)
            .context("failed to parse Drive comments.update response")?;
        Ok(parsed.into_model())
    }

    /// `DELETE /drive/v3/files/{fileId}/comments/{commentId}`
    pub async fn delete_comment(&self, file_id: &str, comment_id: &str) -> Result<()> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .delete(format!(
                "{DRIVE_API_BASE}/files/{file_id}/comments/{comment_id}"
            ))
            .header(AUTHORIZATION, auth)
            .send()
            .await
            .context("Drive comments.delete request failed")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format_google_api_error("Drive", status, &body));
        }
        Ok(())
    }

    /// `POST /drive/v3/files/{fileId}/comments/{commentId}/replies`
    ///
    /// Pass `action = Some("resolve")` or `Some("reopen")` to resolve/reopen a comment thread.
    pub async fn create_reply(
        &self,
        file_id: &str,
        comment_id: &str,
        content: &str,
        action: Option<&str>,
    ) -> Result<DriveReply> {
        let auth = self.bearer().await?;
        let mut payload = json!({ "content": content });
        if let Some(act) = action {
            payload["action"] = json!(act);
        }
        let resp = self
            .http
            .post(format!(
                "{DRIVE_API_BASE}/files/{file_id}/comments/{comment_id}/replies"
            ))
            .header(AUTHORIZATION, auth)
            .query(&[(
                "fields",
                "id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,action,deleted",
            )])
            .json(&payload)
            .send()
            .await
            .context("Drive replies.create request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiReply =
            serde_json::from_str(&body).context("failed to parse Drive replies.create response")?;
        Ok(parsed.into_model())
    }

    /// `PATCH /drive/v3/files/{fileId}/comments/{commentId}/replies/{replyId}`
    pub async fn update_reply(
        &self,
        file_id: &str,
        comment_id: &str,
        reply_id: &str,
        content: &str,
    ) -> Result<DriveReply> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .patch(format!(
                "{DRIVE_API_BASE}/files/{file_id}/comments/{comment_id}/replies/{reply_id}"
            ))
            .header(AUTHORIZATION, auth)
            .query(&[(
                "fields",
                "id,author(displayName,emailAddress,me),content,createdTime,modifiedTime,action,deleted",
            )])
            .json(&json!({ "content": content }))
            .send()
            .await
            .context("Drive replies.update request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiReply =
            serde_json::from_str(&body).context("failed to parse Drive replies.update response")?;
        Ok(parsed.into_model())
    }

    /// `DELETE /drive/v3/files/{fileId}/comments/{commentId}/replies/{replyId}`
    pub async fn delete_reply(
        &self,
        file_id: &str,
        comment_id: &str,
        reply_id: &str,
    ) -> Result<()> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .delete(format!(
                "{DRIVE_API_BASE}/files/{file_id}/comments/{comment_id}/replies/{reply_id}"
            ))
            .header(AUTHORIZATION, auth)
            .send()
            .await
            .context("Drive replies.delete request failed")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format_google_api_error("Drive", status, &body));
        }
        Ok(())
    }

    /// `GET /drive/v3/files/{fileId}/permissions`
    pub async fn list_permissions(&self, file_id: &str) -> Result<Vec<DrivePermission>> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/files/{file_id}/permissions"))
            .header(AUTHORIZATION, auth)
            .query(&[("fields", PERM_FIELDS), ("supportsAllDrives", "true")])
            .send()
            .await
            .context("Drive permissions.list request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiPermList = serde_json::from_str(&body)
            .context("failed to parse Drive permissions.list response")?;
        Ok(parsed.permissions)
    }

    /// `POST /drive/v3/files/{fileId}/permissions`
    pub async fn create_permission(
        &self,
        file_id: &str,
        perm_type: &str,
        role: &str,
        email: Option<&str>,
        send_notification: bool,
    ) -> Result<DrivePermission> {
        self.create_permission_with_options(
            file_id,
            perm_type,
            role,
            email,
            None,
            None,
            send_notification,
        )
        .await
    }

    /// `POST /drive/v3/files/{fileId}/permissions` with optional `domain` and `allowFileDiscovery`.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_permission_with_options(
        &self,
        file_id: &str,
        perm_type: &str,
        role: &str,
        email: Option<&str>,
        domain: Option<&str>,
        allow_file_discovery: Option<bool>,
        send_notification: bool,
    ) -> Result<DrivePermission> {
        let auth = self.bearer().await?;
        let mut body_json = json!({
            "type": perm_type,
            "role": role,
        });
        if let Some(addr) = email.map(str::trim).filter(|s| !s.is_empty()) {
            body_json["emailAddress"] = json!(addr);
        }
        if let Some(dom) = domain.map(str::trim).filter(|s| !s.is_empty()) {
            body_json["domain"] = json!(dom);
        }
        if let Some(discover) = allow_file_discovery {
            body_json["allowFileDiscovery"] = json!(discover);
        }
        let mut params = vec![
            (
                "fields",
                "id,type,role,emailAddress,displayName,domain,allowFileDiscovery",
            ),
            ("supportsAllDrives", "true"),
        ];
        if perm_type == "user" || perm_type == "group" {
            params.push((
                "sendNotificationEmail",
                if send_notification { "true" } else { "false" },
            ));
        }
        let resp = self
            .http
            .post(format!("{DRIVE_API_BASE}/files/{file_id}/permissions"))
            .header(AUTHORIZATION, auth)
            .query(&params)
            .json(&body_json)
            .send()
            .await
            .context("Drive permissions.create request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        serde_json::from_str(&body).context("failed to parse Drive permissions.create response")
    }

    /// `PATCH /drive/v3/files/{fileId}/permissions/{permissionId}`
    pub async fn update_permission(
        &self,
        file_id: &str,
        permission_id: &str,
        role: &str,
    ) -> Result<DrivePermission> {
        self.update_permission_with_options(file_id, permission_id, role, None)
            .await
    }

    /// `PATCH /drive/v3/files/{fileId}/permissions/{permissionId}` with optional `allowFileDiscovery`.
    pub async fn update_permission_with_options(
        &self,
        file_id: &str,
        permission_id: &str,
        role: &str,
        allow_file_discovery: Option<bool>,
    ) -> Result<DrivePermission> {
        let auth = self.bearer().await?;
        let mut payload = json!({ "role": role });
        if let Some(discover) = allow_file_discovery {
            payload["allowFileDiscovery"] = json!(discover);
        }
        let resp = self
            .http
            .patch(format!(
                "{DRIVE_API_BASE}/files/{file_id}/permissions/{permission_id}"
            ))
            .header(AUTHORIZATION, auth)
            .query(&[
                (
                    "fields",
                    "id,type,role,emailAddress,displayName,domain,allowFileDiscovery",
                ),
                ("supportsAllDrives", "true"),
            ])
            .json(&payload)
            .send()
            .await
            .context("Drive permissions.update request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        serde_json::from_str(&body).context("failed to parse Drive permissions.update response")
    }

    /// `DELETE /drive/v3/files/{fileId}/permissions/{permissionId}`
    pub async fn delete_permission(&self, file_id: &str, permission_id: &str) -> Result<()> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .delete(format!(
                "{DRIVE_API_BASE}/files/{file_id}/permissions/{permission_id}"
            ))
            .header(AUTHORIZATION, auth)
            .query(&[("supportsAllDrives", "true")])
            .send()
            .await
            .context("Drive permissions.delete request failed")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format_google_api_error("Drive", status, &body));
        }
        Ok(())
    }

    /// `GET /drive/v3/changes/startPageToken`
    pub async fn get_changes_start_token(&self) -> Result<String> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/changes/startPageToken"))
            .header(AUTHORIZATION, auth)
            .query(&[("supportsAllDrives", "true")])
            .send()
            .await
            .context("Drive changes.getStartPageToken request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiStartPageToken =
            serde_json::from_str(&body).context("failed to parse startPageToken")?;
        Ok(parsed.start_page_token)
    }

    /// `GET /drive/v3/changes`
    pub async fn list_changes(&self, page_token: &str) -> Result<ChangesPage> {
        let auth = self.bearer().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API_BASE}/changes"))
            .header(AUTHORIZATION, auth)
            .query(&[
                ("pageToken", page_token),
                (
                    "fields",
                    "nextPageToken,newStartPageToken,changes(fileId,removed,file(mimeType))",
                ),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
                ("pageSize", "100"),
            ])
            .send()
            .await
            .context("Drive changes.list request failed")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_google_api_error("Drive", status, &body));
        }
        let parsed: ApiChangesList =
            serde_json::from_str(&body).context("failed to parse changes.list")?;
        let mut changed_file_ids = Vec::new();
        for ch in parsed.changes {
            let Some(file_id) = ch.file_id else {
                continue;
            };
            let is_doc_or_sheet = ch
                .file
                .as_ref()
                .and_then(|f| FileKind::from_mime(&f.mime_type))
                .is_some();
            if ch.removed || is_doc_or_sheet {
                changed_file_ids.push(file_id);
            }
        }
        Ok(ChangesPage {
            changed_file_ids,
            new_start_page_token: parsed.new_start_page_token,
            next_page_token: parsed.next_page_token,
        })
    }
}

/// Build the official Drive API v3 `q` filter expression for a Dashboard tab, type filter,
/// and optional search string.
pub fn build_drive_list_query(
    tab: DashboardTab,
    type_filter: TypeFilter,
    search_query: Option<&str>,
) -> String {
    let mut parts = vec!["trashed = false".to_string()];

    let mime_clause = match type_filter {
        TypeFilter::All => {
            format!("(mimeType = '{MIME_GOOGLE_DOC}' or mimeType = '{MIME_GOOGLE_SHEET}')")
        }
        TypeFilter::Docs => format!("mimeType = '{MIME_GOOGLE_DOC}'"),
        TypeFilter::Sheets => format!("mimeType = '{MIME_GOOGLE_SHEET}'"),
    };
    parts.push(mime_clause);

    match tab {
        DashboardTab::ActionRecent => {}
        DashboardTab::Owned => parts.push("'me' in owners".to_string()),
        DashboardTab::Shared => parts.push("sharedWithMe = true".to_string()),
        DashboardTab::Starred => parts.push("starred = true".to_string()),
    }

    if let Some(raw) = search_query.map(str::trim).filter(|s| !s.is_empty()) {
        let escaped = escape_drive_query_literal(raw);
        parts.push(format!(
            "(name contains '{escaped}' or fullText contains '{escaped}')"
        ));
    }

    parts.join(" and ")
}

fn escape_drive_query_literal(input: &str) -> String {
    input.replace('\\', "\\\\").replace('\'', "\\'")
}

// ---------------------------------------------------------------------------
// Wire deserialization types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiAbout {
    #[serde(default)]
    user: ApiUser,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApiUser {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    email_address: String,
    #[serde(default)]
    permission_id: String,
    #[serde(default)]
    me: bool,
}

impl ApiUser {
    fn into_model(self) -> DriveUser {
        DriveUser {
            display_name: self.display_name,
            email_address: self.email_address,
            permission_id: self.permission_id,
            me: self.me,
        }
    }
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
struct ApiFile {
    id: String,
    name: String,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    viewed_by_me_time: Option<DateTime<Utc>>,
    #[serde(default)]
    shared_with_me_time: Option<DateTime<Utc>>,
    #[serde(default)]
    created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    starred: bool,
    #[serde(default)]
    shared: bool,
    #[serde(default)]
    owned_by_me: bool,
    #[serde(default)]
    owners: Vec<ApiUser>,
    #[serde(default)]
    last_modifying_user: Option<ApiUser>,
    #[serde(default)]
    web_view_link: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    #[serde(default)]
    capabilities: DriveCapabilities,
}

impl ApiFile {
    fn into_model(self) -> Option<DriveFile> {
        let kind = FileKind::from_mime(&self.mime_type)?;
        let owners: Vec<DriveUser> = self.owners.into_iter().map(ApiUser::into_model).collect();
        let owned_by_me = self.owned_by_me || owners.iter().any(|o| o.me);
        Some(DriveFile {
            id: self.id,
            name: self.name,
            mime_type: self.mime_type,
            kind,
            modified_time: self.modified_time,
            viewed_by_me_time: self.viewed_by_me_time,
            shared_with_me_time: self.shared_with_me_time,
            created_time: self.created_time,
            starred: self.starred,
            shared: self.shared,
            owned_by_me,
            owners,
            last_modifying_user: self.last_modifying_user.map(ApiUser::into_model),
            web_view_link: self.web_view_link,
            parents: self.parents,
            capabilities: self.capabilities,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiCommentList {
    #[serde(default)]
    comments: Vec<ApiComment>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiComment {
    id: String,
    #[serde(default)]
    author: CommentAuthor,
    #[serde(default)]
    content: String,
    #[serde(default)]
    created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    anchor: Option<String>,
    #[serde(default)]
    quoted_file_content: Option<QuotedFileContent>,
    #[serde(default)]
    replies: Vec<ApiReply>,
}

impl ApiComment {
    fn into_model(self) -> DriveComment {
        DriveComment {
            id: self.id,
            author: self.author,
            content: self.content,
            created_time: self.created_time,
            modified_time: self.modified_time,
            resolved: self.resolved,
            deleted: self.deleted,
            anchor: self.anchor,
            quoted_file_content: self.quoted_file_content,
            replies: self
                .replies
                .into_iter()
                .map(ApiReply::into_model)
                .filter(|r| !r.deleted)
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiReply {
    id: String,
    #[serde(default)]
    author: CommentAuthor,
    #[serde(default)]
    content: String,
    #[serde(default)]
    created_time: Option<DateTime<Utc>>,
    #[serde(default)]
    modified_time: Option<DateTime<Utc>>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    deleted: bool,
}

impl ApiReply {
    fn into_model(self) -> DriveReply {
        DriveReply {
            id: self.id,
            author: self.author,
            content: self.content,
            created_time: self.created_time,
            modified_time: self.modified_time,
            action: self.action,
            deleted: self.deleted,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ApiPermList {
    #[serde(default)]
    permissions: Vec<DrivePermission>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiStartPageToken {
    start_page_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiChangesList {
    #[serde(default)]
    next_page_token: Option<String>,
    #[serde(default)]
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<ApiChange>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiChange {
    #[serde(default)]
    file_id: Option<String>,
    #[serde(default)]
    removed: bool,
    #[serde(default)]
    file: Option<ApiChangeFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiChangeFile {
    #[serde(default)]
    mime_type: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tab_type_and_search_queries() {
        let q1 = build_drive_list_query(DashboardTab::Owned, TypeFilter::Docs, Some("Q3's plan"));
        assert!(q1.contains("trashed = false"));
        assert!(q1.contains(MIME_GOOGLE_DOC));
        assert!(!q1.contains(MIME_GOOGLE_SHEET));
        assert!(q1.contains("'me' in owners"));
        assert!(q1.contains("name contains 'Q3\\'s plan'"));

        let q2 = build_drive_list_query(DashboardTab::Shared, TypeFilter::All, None);
        assert!(q2.contains("sharedWithMe = true"));
        assert!(q2.contains(MIME_GOOGLE_DOC));
        assert!(q2.contains(MIME_GOOGLE_SHEET));
    }
}
