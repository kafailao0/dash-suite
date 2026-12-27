//! Stale-while-revalidate metadata cache and LRU-capped disk blob cache for previews/thumbnails.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{DriveAbout, DriveItem};

/// Cached listing of a single Google Drive folder or virtual root.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedFolder {
    pub items: Vec<DriveItem>,
    pub fetched_at: DateTime<Utc>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// On-disk metadata cache persisted to `$XDG_CACHE_HOME/drive-dash/metadata.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MetadataCacheData {
    #[serde(default)]
    pub folders: HashMap<String, CachedFolder>,
    #[serde(default)]
    pub items: HashMap<String, DriveItem>,
    #[serde(default)]
    pub about: Option<DriveAbout>,
}

/// Manages in-memory + disk metadata cache and LRU-capped preview/thumbnail blobs.
#[derive(Debug, Clone)]
pub struct DriveCache {
    metadata_path: PathBuf,
    blob_dir: PathBuf,
    max_bytes: u64,
    pub data: MetadataCacheData,
}

impl DriveCache {
    pub fn load(metadata_path: PathBuf, blob_dir: PathBuf, max_mb: u64) -> Self {
        let data = fs::read_to_string(&metadata_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            metadata_path,
            blob_dir,
            max_bytes: max_mb.max(10) * 1024 * 1024,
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

    pub fn get_folder(&self, folder_id: &str) -> Option<&CachedFolder> {
        self.data.folders.get(folder_id)
    }

    pub fn set_folder(
        &mut self,
        folder_id: String,
        items: Vec<DriveItem>,
        next_page_token: Option<String>,
    ) {
        for item in &items {
            self.data.items.insert(item.id.clone(), item.clone());
        }
        self.data.folders.insert(
            folder_id,
            CachedFolder {
                items,
                fetched_at: Utc::now(),
                next_page_token,
            },
        );
    }

    pub fn append_folder(
        &mut self,
        folder_id: &str,
        more: Vec<DriveItem>,
        next_page_token: Option<String>,
    ) {
        for item in &more {
            self.data.items.insert(item.id.clone(), item.clone());
        }
        let entry = self.data.folders.entry(folder_id.to_string()).or_default();
        let existing_ids: std::collections::HashSet<String> =
            entry.items.iter().map(|i| i.id.clone()).collect();
        for item in more {
            if !existing_ids.contains(&item.id) {
                entry.items.push(item);
            }
        }
        entry.next_page_token = next_page_token;
        entry.fetched_at = Utc::now();
    }

    pub fn upsert_item(&mut self, item: DriveItem) {
        self.data.items.insert(item.id.clone(), item);
    }

    pub fn get_item(&self, id: &str) -> Option<&DriveItem> {
        self.data.items.get(id)
    }

    pub fn invalidate_folder(&mut self, folder_id: &str) {
        self.data.folders.remove(folder_id);
    }

    /// Compute a stable cache filename for a preview or thumbnail blob.
    pub fn blob_path(&self, file_id: &str, version_tag: &str, kind: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(file_id.as_bytes());
        hasher.update(b":");
        hasher.update(version_tag.as_bytes());
        hasher.update(b":");
        hasher.update(kind.as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        self.blob_dir.join(format!("{}_{}.bin", &hex[..24], kind))
    }

    /// Read a cached preview/thumbnail blob from disk if present.
    pub fn read_blob(&self, file_id: &str, version_tag: &str, kind: &str) -> Option<Vec<u8>> {
        let path = self.blob_path(file_id, version_tag, kind);
        fs::read(path).ok()
    }

    /// Write a preview/thumbnail blob to disk and enforce the LRU size cap.
    pub fn write_blob(
        &self,
        file_id: &str,
        version_tag: &str,
        kind: &str,
        bytes: &[u8],
    ) -> Result<PathBuf> {
        fs::create_dir_all(&self.blob_dir)?;
        let path = self.blob_path(file_id, version_tag, kind);
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;
        let _ = enforce_lru_cap(&self.blob_dir, self.max_bytes);
        Ok(path)
    }
}

/// Evict oldest files in `dir` when total size exceeds `max_bytes`.
pub fn enforce_lru_cap(dir: &Path, max_bytes: u64) -> Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let meta = entry.metadata()?;
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total = total.saturating_add(len);
        entries.push((path, len, mtime));
    }

    if total <= max_bytes {
        return Ok(0);
    }

    // Oldest first
    entries.sort_by_key(|(_, _, mtime)| *mtime);
    let mut evicted = 0usize;
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            evicted += 1;
        }
    }
    Ok(evicted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_and_blob_cache_round_trip_and_lru_eviction() {
        let base = std::env::temp_dir().join(format!(
            "drive-dash-cache-test-{}",
            dash_auth::generate_state()
        ));
        let meta_path = base.join("metadata.json");
        let blob_dir = base.join("blobs");

        let mut cache = DriveCache::load(meta_path.clone(), blob_dir.clone(), 10);
        let item = DriveItem {
            id: "f1".into(),
            name: "hello.txt".into(),
            mime_type: "text/plain".into(),
            ..Default::default()
        };
        cache.set_folder("root".into(), vec![item.clone()], None);
        cache.save_metadata().unwrap();

        let reloaded = DriveCache::load(meta_path, blob_dir.clone(), 10);
        assert_eq!(reloaded.get_folder("root").unwrap().items.len(), 1);
        assert_eq!(reloaded.get_item("f1").unwrap().name, "hello.txt");

        // Write blobs and test explicit LRU eviction cap
        reloaded.write_blob("f1", "v1", "text", b"hello").unwrap();
        assert_eq!(
            reloaded.read_blob("f1", "v1", "text").as_deref(),
            Some(b"hello".as_slice())
        );

        let f_a = blob_dir.join("a.bin");
        let f_b = blob_dir.join("b.bin");
        fs::write(&f_a, vec![0u8; 64]).unwrap();
        fs::write(&f_b, vec![1u8; 64]).unwrap();
        let evicted = enforce_lru_cap(&blob_dir, 70).unwrap();
        assert!(evicted >= 1);

        let _ = fs::remove_dir_all(&base);
    }
}
