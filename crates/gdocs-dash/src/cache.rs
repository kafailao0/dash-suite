//! Local XDG disk cache for Drive metadata, comment threads, Docs JSON, Sheets JSON, and images.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{CommentSummary, DriveAbout, DriveComment, DriveFile};

/// Cached listing of a single Dashboard tab or query.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedFileList {
    pub files: Vec<DriveFile>,
    pub fetched_at: DateTime<Utc>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// Cached Drive v3 comments for a single file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedComments {
    pub comments: Vec<DriveComment>,
    pub fetched_at: DateTime<Utc>,
}

/// On-disk metadata cache persisted to `$XDG_CACHE_HOME/gdocs-dash/metadata.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MetadataCacheData {
    #[serde(default)]
    pub lists: HashMap<String, CachedFileList>,
    #[serde(default)]
    pub files: HashMap<String, DriveFile>,
    #[serde(default)]
    pub comments: HashMap<String, CachedComments>,
    #[serde(default)]
    pub about: Option<DriveAbout>,
    #[serde(default)]
    pub changes_page_token: Option<String>,
}

/// Manages metadata, document/spreadsheet JSON snapshots, and LRU-capped image blobs.
#[derive(Debug, Clone)]
pub struct GdocsCache {
    metadata_path: PathBuf,
    docs_dir: PathBuf,
    sheets_dir: PathBuf,
    image_dir: PathBuf,
    max_image_bytes: u64,
    pub data: MetadataCacheData,
}

impl GdocsCache {
    pub fn load(
        metadata_path: PathBuf,
        docs_dir: PathBuf,
        sheets_dir: PathBuf,
        image_dir: PathBuf,
        max_image_mb: u64,
    ) -> Self {
        let data = fs::read_to_string(&metadata_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            metadata_path,
            docs_dir,
            sheets_dir,
            image_dir,
            max_image_bytes: max_image_mb.max(16) * 1024 * 1024,
            data,
        }
    }

    pub fn save_metadata(&self) -> Result<()> {
        if let Some(parent) = self.metadata_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.metadata_path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(&self.data).context("failed to serialize metadata cache")?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.metadata_path)?;
        Ok(())
    }

    pub fn get_list(&self, key: &str) -> Option<&CachedFileList> {
        self.data.lists.get(key)
    }

    pub fn set_list(
        &mut self,
        key: impl Into<String>,
        files: Vec<DriveFile>,
        next_page_token: Option<String>,
    ) {
        for f in &files {
            self.data.files.insert(f.id.clone(), f.clone());
        }
        self.data.lists.insert(
            key.into(),
            CachedFileList {
                files,
                fetched_at: Utc::now(),
                next_page_token,
            },
        );
    }

    pub fn upsert_file(&mut self, file: DriveFile) {
        for list in self.data.lists.values_mut() {
            if let Some(existing) = list.files.iter_mut().find(|f| f.id == file.id) {
                *existing = file.clone();
            }
        }
        self.data.files.insert(file.id.clone(), file);
    }

    pub fn get_file(&self, file_id: &str) -> Option<&DriveFile> {
        self.data.files.get(file_id)
    }

    pub fn set_comments(&mut self, file_id: impl Into<String>, comments: Vec<DriveComment>) {
        self.data.comments.insert(
            file_id.into(),
            CachedComments {
                comments,
                fetched_at: Utc::now(),
            },
        );
    }

    pub fn get_comments(&self, file_id: &str) -> Option<&[DriveComment]> {
        self.data
            .comments
            .get(file_id)
            .map(|c| c.comments.as_slice())
    }

    pub fn comment_summary(&self, file_id: &str) -> CommentSummary {
        let Some(cached) = self.data.comments.get(file_id) else {
            return CommentSummary::default();
        };
        let me = self.data.about.as_ref().map(|a| &a.user);
        let mut summary = CommentSummary::default();
        for c in &cached.comments {
            if c.deleted {
                continue;
            }
            if c.resolved {
                summary.resolved_count += 1;
            } else {
                summary.open_count += 1;
                if c.is_for_user(me) {
                    summary.for_you_count += 1;
                }
            }
        }
        summary
    }

    /// Save raw JSON payload for a Google Doc (for fast open & `--offline`).
    pub fn write_doc_json(&self, file_id: &str, raw_json: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.docs_dir)?;
        let path = self.doc_json_path(file_id);
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, raw_json)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn read_doc_json(&self, file_id: &str) -> Option<Vec<u8>> {
        fs::read(self.doc_json_path(file_id)).ok()
    }

    pub fn doc_json_path(&self, file_id: &str) -> PathBuf {
        self.docs_dir.join(format!("{}.json", sanitize_id(file_id)))
    }

    /// Save raw JSON payload for a Google Sheet (for fast open & `--offline`).
    pub fn write_sheet_json(&self, file_id: &str, raw_json: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.sheets_dir)?;
        let path = self.sheet_json_path(file_id);
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, raw_json)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn read_sheet_json(&self, file_id: &str) -> Option<Vec<u8>> {
        fs::read(self.sheet_json_path(file_id)).ok()
    }

    pub fn sheet_json_path(&self, file_id: &str) -> PathBuf {
        self.sheets_dir
            .join(format!("{}.json", sanitize_id(file_id)))
    }

    /// Compute a stable cache filename for an embedded Doc image/drawing.
    pub fn image_path(&self, image_key: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(image_key.as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        self.image_dir.join(format!("{}.img", &hex[..24]))
    }

    pub fn read_image(&self, image_key: &str) -> Option<Vec<u8>> {
        fs::read(self.image_path(image_key)).ok()
    }

    pub fn write_image(&self, image_key: &str, bytes: &[u8]) -> Result<PathBuf> {
        fs::create_dir_all(&self.image_dir)?;
        let path = self.image_path(image_key);
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;
        let _ = enforce_lru_cap(&self.image_dir, self.max_image_bytes);
        Ok(path)
    }
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn enforce_lru_cap(dir: &Path, max_bytes: u64) -> Result<()> {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        entries.push((entry.path(), len, mtime));
    }

    if total <= max_bytes {
        return Ok(());
    }

    entries.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommentAuthor, DriveCapabilities, FileKind, MIME_GOOGLE_DOC};

    #[test]
    fn cache_metadata_and_comment_summary_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "gdocs-dash-cache-test-{}",
            dash_auth::generate_state()
        ));
        let meta = base.join("metadata.json");
        let mut cache = GdocsCache::load(
            meta.clone(),
            base.join("docs"),
            base.join("sheets"),
            base.join("images"),
            32,
        );
        let file = DriveFile {
            id: "doc-1".into(),
            name: "Q4 Roadmap".into(),
            mime_type: MIME_GOOGLE_DOC.into(),
            kind: FileKind::Doc,
            modified_time: Some(Utc::now()),
            viewed_by_me_time: None,
            shared_with_me_time: None,
            created_time: None,
            starred: true,
            shared: false,
            owned_by_me: true,
            owners: vec![],
            last_modifying_user: None,
            web_view_link: None,
            parents: vec![],
            capabilities: DriveCapabilities::default(),
        };
        cache.set_list("action_recent", vec![file], None);
        cache.set_comments(
            "doc-1",
            vec![DriveComment {
                id: "c1".into(),
                author: CommentAuthor {
                    display_name: "Me".into(),
                    email_address: "me@example.com".into(),
                    me: true,
                },
                content: "Check timeline".into(),
                created_time: None,
                modified_time: None,
                resolved: false,
                deleted: false,
                anchor: None,
                quoted_file_content: None,
                replies: vec![],
            }],
        );
        cache.save_metadata().unwrap();

        let reloaded = GdocsCache::load(
            meta,
            base.join("docs"),
            base.join("sheets"),
            base.join("images"),
            32,
        );
        assert_eq!(reloaded.get_list("action_recent").unwrap().files.len(), 1);
        let summary = reloaded.comment_summary("doc-1");
        assert_eq!(summary.open_count, 1);
        assert_eq!(summary.for_you_count, 1);
        let _ = fs::remove_dir_all(&base);
    }
}
