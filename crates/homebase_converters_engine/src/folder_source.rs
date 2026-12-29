use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use std::sync::OnceLock;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use homebase_content::Key;
use homebase_content::{AssetGuid, AssetPaths};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::Source;

/// A working copy on disk as a build's [`Source`], for a worker converting the files in front of
/// it.
///
/// Lore's CLI lists addresses without reading content, but costs about a second a call, and a
/// build reads each input once: on 829 meshes that is minutes. So this hashes the files itself
/// and keeps each hash with the file's size and modification time, as git's index does. A file
/// whose size and time did not change is not read again, so a build that changes nothing reads
/// no file.
pub struct FolderSource {
    root: PathBuf,
    index: Option<PathBuf>,
    hashes: Mutex<HashMap<String, Hashed>>,
    hashed: AtomicUsize,
    /// Listed the first time an asset is looked for by GUID.
    assets: OnceLock<AssetPaths>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Hashed {
    size: u64,
    modified_nanoseconds: u64,
    hash: String,
}

impl FolderSource {
    /// `index` is where hashes are kept between builds; `None` hashes every file afresh.
    pub fn new(root: impl Into<PathBuf>, index: Option<PathBuf>) -> Self {
        let hashes = index
            .as_deref()
            .and_then(|index| fs::read(index).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            root: root.into(),
            index,
            hashes: Mutex::new(hashes),
            hashed: AtomicUsize::new(0),
            assets: OnceLock::new(),
        }
    }

    /// Files whose bytes were read to hash them, as opposed to found in the index.
    pub fn files_hashed(&self) -> usize {
        self.hashed.load(Ordering::SeqCst)
    }

    /// Writes the index back.
    ///
    /// # Errors
    ///
    /// It could not be written.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(index) = &self.index {
            let bytes = serde_json::to_vec(&*self.hashes.lock())?;
            if let Some(folder) = index.parent() {
                fs::create_dir_all(folder)?;
            }
            fs::write(index, bytes)?;
        }
        Ok(())
    }

    fn hash(&self, path: &str) -> Option<Key> {
        let file = self.root.join(path);
        let metadata = fs::metadata(&file).ok().filter(fs::Metadata::is_file)?;
        let modified_nanoseconds = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|since| u64::try_from(since.as_nanos()).ok())
            .unwrap_or_default();
        if let Some(known) = self.hashes.lock().get(path)
            && known.size == metadata.len()
            && known.modified_nanoseconds == modified_nanoseconds
        {
            return Key::from_hex(&known.hash);
        }
        let hash = Key::of_bytes(&fs::read(&file).ok()?);
        self.hashed.fetch_add(1, Ordering::SeqCst);
        self.hashes.lock().insert(
            path.to_owned(),
            Hashed {
                size: metadata.len(),
                modified_nanoseconds,
                hash: hash.to_string(),
            },
        );
        Some(hash)
    }

    /// Every file under `folder` of the working copy whose name ends with `suffix`, as paths
    /// relative to the root with forward slashes, sorted.
    pub fn files(&self, folder: &str, suffix: &str) -> Vec<String> {
        let mut found = Vec::new();
        collect(&self.root, &self.root.join(folder), suffix, &mut found);
        found.sort();
        found
    }
}

fn collect(root: &Path, folder: &Path, suffix: &str, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, suffix, found);
        } else if let Ok(relative) = path.strip_prefix(root) {
            let relative = relative.to_string_lossy().replace('\\', "/");
            if relative.ends_with(suffix) {
                found.push(relative);
            }
        }
    }
}

impl Source for FolderSource {
    fn content_hash(&self, path: &str) -> Option<Key> {
        self.hash(path)
    }

    fn asset_path(&self, guid: AssetGuid) -> Option<String> {
        self.assets
            .get_or_init(|| {
                let files = self.files("", "");
                AssetPaths::from_paths(files.iter().map(String::as_str))
            })
            .get(guid)
            .map(str::to_owned)
    }

    fn read(&self, path: &str) -> BoxFuture<'static, anyhow::Result<Bytes>> {
        let file = self.root.join(path);
        let path: Arc<str> = Arc::from(path);
        Box::pin(async move {
            let bytes = tokio::fs::read(&file)
                .await
                .map_err(|error| anyhow::anyhow!("reading {path}: {error}"))?;
            Ok(Bytes::from(bytes))
        })
    }

    fn list(&self, folder: &str) -> Vec<String> {
        self.files(folder, "")
    }
}
