use alloc::collections::BTreeMap;

use bytes::Bytes;
use futures_util::future::{self, BoxFuture};
use homebase_content::Key;
use homebase_content::{AssetGuid, AssetPaths};

/// The raw files of one commit.
///
/// Hashes and bytes are separate on purpose: Lore lists a commit's
/// hashes without downloading anything (`lore file info --json`, `lore revision diff`), and the
/// build reads bytes only for the steps it really runs.
pub trait Source: Send + Sync {
    /// `None` if the commit has no such file. Never fetches anything.
    fn content_hash(&self, path: &str) -> Option<Key>;

    /// Where the asset `guid` lies in the commit, from the listing alone: its file name carries
    /// the GUID. Never fetches anything.
    fn asset_path(&self, guid: AssetGuid) -> Option<String>;

    /// The bytes of a file [`Source::content_hash`] listed. A failure is a fetch that may work
    /// next time, never a missing file, so the build treats it as transient.
    fn read(&self, path: &str) -> BoxFuture<'static, anyhow::Result<Bytes>>;

    /// Every file under `folder`, at any depth, by its path from the root, sorted. Never fetches
    /// anything.
    fn list(&self, folder: &str) -> Vec<String>;
}

/// The paths of `paths` under `folder`, sorted.
pub fn under<'a>(folder: &str, paths: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let prefix = format!("{}/", folder.trim_end_matches('/'));
    let mut found: Vec<String> = paths
        .into_iter()
        .filter(|path| path.starts_with(&prefix))
        .cloned()
        .collect();
    found.sort_unstable();
    found
}

/// An in-memory commit, standing in for Lore in tests.
#[derive(Clone, Default)]
pub struct Snapshot(BTreeMap<String, Stored>);

#[derive(Clone)]
struct Stored {
    hash: Key,
    bytes: Bytes,
}

impl Snapshot {
    #[must_use]
    pub fn with(mut self, path: &str, content: impl Into<Bytes>) -> Self {
        self.set(path, content);
        self
    }

    pub fn set(&mut self, path: &str, content: impl Into<Bytes>) {
        let bytes = content.into();
        let hash = Key::of_bytes(&bytes);
        self.0.insert(path.to_owned(), Stored { hash, bytes });
    }

    pub fn remove(&mut self, path: &str) {
        self.0.remove(path);
    }
}

impl Source for Snapshot {
    fn content_hash(&self, path: &str) -> Option<Key> {
        self.0.get(path).map(|stored| stored.hash)
    }

    fn asset_path(&self, guid: AssetGuid) -> Option<String> {
        AssetPaths::from_paths(self.0.keys().map(String::as_str))
            .get(guid)
            .map(str::to_owned)
    }

    fn read(&self, path: &str) -> BoxFuture<'static, anyhow::Result<Bytes>> {
        let found = self
            .0
            .get(path)
            .map(|stored| stored.bytes.clone())
            .ok_or_else(|| anyhow::anyhow!("{path} was listed but is gone"));
        Box::pin(future::ready(found))
    }

    fn list(&self, folder: &str) -> Vec<String> {
        under(folder, self.0.keys())
    }
}
