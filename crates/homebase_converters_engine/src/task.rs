use alloc::sync::Arc;
use core::fmt;

use homebase_content::AssetGuid;

/// The rule that stands for a raw file in the snapshot. Its deep key and its output are both
/// the file's content hash.
pub const FILE_RULE: &str = "file";

/// The rule that stands for an asset's raw file, found by its GUID wherever it lies.
///
/// Like a file, its deep key and its output are the file's content hash; unlike a file, no path
/// is in the key, so moving the file changes no step that read it.
pub const ASSET_RULE: &str = "asset";

/// The rule that stands for the list of files under a folder of the snapshot. Its deep key and
/// its output are both the hash of the sorted paths, so a step that listed a folder runs again
/// when a file is added to it or removed, and only then.
pub const LISTING_RULE: &str = "listing";

/// One step of the build: a rule applied to an argument, usually a path.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskId {
    pub rule: &'static str,
    pub argument: Arc<str>,
}

impl TaskId {
    pub fn new(rule: &'static str, argument: &str) -> Self {
        Self {
            rule,
            argument: Arc::from(argument),
        }
    }

    pub fn file(path: &str) -> Self {
        Self::new(FILE_RULE, path)
    }

    pub fn asset(guid: AssetGuid) -> Self {
        Self::new(ASSET_RULE, &guid.to_string())
    }

    /// A raw file, by path or by GUID: read from the commit, never converted.
    pub fn is_raw(&self) -> bool {
        self.rule == FILE_RULE || self.rule == ASSET_RULE
    }

    pub fn listing(folder: &str) -> Self {
        Self::new(LISTING_RULE, folder)
    }

    pub fn is_listing(&self) -> bool {
        self.rule == LISTING_RULE
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}({})", self.rule, self.argument)
    }
}

impl fmt::Debug for TaskId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}
