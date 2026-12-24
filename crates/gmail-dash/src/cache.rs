use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::AppPaths;
use crate::gmail::{Label, Thread};
use crate::people::Contact;

/// Lightweight JSON cache stored under `$XDG_CACHE_HOME/gmail-dash/cache.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedData {
    #[serde(default)]
    pub profile_email: Option<String>,
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub threads: HashMap<String, Thread>,
    #[serde(default)]
    pub tab_thread_ids: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub contacts: Vec<Contact>,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct CacheStore {
    cache_dir: PathBuf,
    cache_file: PathBuf,
    attachments_dir: PathBuf,
    pub data: CachedData,
}

impl CacheStore {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let data = if paths.cache_file.exists() {
            let raw = fs::read_to_string(&paths.cache_file).with_context(|| {
                format!("failed to read cache file {}", paths.cache_file.display())
            })?;
            serde_json::from_str(&raw).unwrap_or_default()
        } else {
            CachedData::default()
        };

        Ok(Self {
            cache_dir: paths.cache_dir.clone(),
            cache_file: paths.cache_file.clone(),
            attachments_dir: paths.attachments_dir.clone(),
            data,
        })
    }

    pub fn save(&mut self) -> Result<()> {
        if let Some(parent) = self.cache_file.parent() {
            fs::create_dir_all(parent)?;
        }
        self.data.updated_at = Some(Utc::now());
        let json = serde_json::to_string(&self.data).context("failed to serialize cache")?;
        let tmp = self.cache_file.with_extension("json.tmp");
        fs::write(&tmp, json)
            .with_context(|| format!("failed to write temp cache file {}", tmp.display()))?;
        fs::rename(&tmp, &self.cache_file).with_context(|| {
            format!("failed to commit cache file {}", self.cache_file.display())
        })?;
        Ok(())
    }

    pub fn attachments_dir(&self) -> &Path {
        &self.attachments_dir
    }

    /// Directory for cached decoded inline images (`$XDG_CACHE_HOME/gmail-dash/images`).
    pub fn images_dir(&self) -> PathBuf {
        self.cache_dir.join("images")
    }

    /// Compute the deterministic PNG cache path for an image URL or `cid:` key (SHA-256 hex).
    pub fn image_cache_path(&self, key: &str) -> PathBuf {
        let digest = Sha256::digest(key.as_bytes());
        let mut hex = String::with_capacity(64);
        for b in digest {
            hex.push_str(&format!("{b:02x}"));
        }
        self.images_dir().join(format!("{hex}.png"))
    }

    /// Compute a sanitized local cache path for an attachment.
    pub fn attachment_path(&self, message_id: &str, filename: &str) -> PathBuf {
        let safe_msg = sanitize_filename(message_id);
        let safe_name = sanitize_filename(filename);
        self.attachments_dir.join(safe_msg).join(safe_name)
    }

    /// Write an attachment payload to the local cache directory and return its path.
    pub fn save_attachment(
        &self,
        message_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf> {
        let path = self.attachment_path(message_id, filename);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, bytes)
            .with_context(|| format!("failed to cache attachment at {}", path.display()))?;
        Ok(path)
    }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_string()
    } else {
        cleaned
    }
}
