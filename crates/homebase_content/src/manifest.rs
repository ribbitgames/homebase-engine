use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use foldhash::{HashMap, HashSet};

use bytes::Bytes;
use bytesize::ByteSize;
use lru::LruCache;
use parking_lot::{Mutex, RwLock};

use crate::codec::{Reader, decode, decode_table, encode, encode_table};
use crate::formats::guid_entry;
use crate::{AssetGuid, BlobCache, DecodeError, Key, Tier};

/// The root: the directories' chunks, then the asset shards' chunks.
pub const ROOT_MAGIC: [u8; 8] = *b"HBROOT2\0";
pub const DIRECTORY_MAGIC: [u8; 8] = *b"HBDIR1\0\0";
/// A directory too large for one chunk: hex prefixes of its names' BLAKE3 to the chunks below.
pub const INDEX_MAGIC: [u8; 8] = *b"HBDIRX1\0";
pub const ASSETS_MAGIC: [u8; 8] = *b"HBGUIDS1";

/// The most assets a shard of the GUID table holds before the table splits by one more hex digit
/// of the GUID, sixteen times as many shards: about 70 KiB of chunk.
const ASSETS_PER_SHARD: usize = 1024;

/// The most files a directory chunk holds before the directory splits into an index of chunks.
/// A directory this size or smaller packs exactly as it did before indexes existed.
const ENTRIES_PER_CHUNK: usize = 1024;

/// The most hex digits one index level adds: 256 children, an index chunk of about 10 KB.
const MAX_DIGITS_PER_LEVEL: usize = 2;

/// Hex digits of a BLAKE3 hash: past them names cannot be split further.
const HASH_DIGITS: usize = 64;

/// What the chunks a manifest keeps in RAM may weigh by default. The Bistro's whole manifest is
/// under a megabyte; an open world's is not, and a branch switch must not add up.
pub const DEFAULT_CHUNK_BUDGET: ByteSize = ByteSize::mib(8);

/// RAM an entry costs beyond its name: its key, the hash map's slot and the name's box.
const ENTRY_OVERHEAD: usize = 80;
const NODE_OVERHEAD: usize = 64;

type Table = HashMap<Box<str>, Key>;

/// Collects a commit's converted assets by path and by [`AssetGuid`], then packs them into a
/// manifest tree.
#[derive(Default)]
pub struct ManifestBuilder {
    directories: BTreeMap<String, BTreeMap<String, Key>>,
    /// By entry name: `<guid>` for an asset's played form, `<guid>.<side>` for a texture's high
    /// mip, which sorts into the same shard as its texture.
    assets: BTreeMap<String, Key>,
}

/// A packed manifest tree: the root's key, which names the whole commit, and every blob to store.
/// Chunks of directories that did not change are byte for byte the ones already stored.
pub struct PackedManifest {
    pub root: Key,
    pub blobs: Vec<Bytes>,
}

impl ManifestBuilder {
    pub fn insert(&mut self, path: &str, key: Key) {
        let (directory, name) = split(path);
        self.directories
            .entry(directory.to_owned())
            .or_default()
            .insert(name.to_owned(), key);
    }

    /// Files the asset's played form under its GUID, which is how every reference finds it.
    pub fn insert_asset(&mut self, guid: AssetGuid, key: Key) {
        self.assets.insert(guid.to_string(), key);
    }

    /// Files a high mip of the texture `guid` under the GUID table too, in its texture's shard,
    /// so streaming it costs no other chunk.
    pub fn insert_high_mip(&mut self, guid: AssetGuid, side: u32, key: Key) {
        self.assets.insert(format!("{guid}.{side}"), key);
    }

    pub fn finish(&self) -> PackedManifest {
        let mut blobs = Vec::with_capacity(self.directories.len() + 1);
        let mut directories = Vec::with_capacity(self.directories.len());
        for (directory, files) in &self.directories {
            let entries: Vec<(&str, Key)> = files
                .iter()
                .map(|(name, key)| (name.as_str(), *key))
                .collect();
            directories.push((directory.as_str(), pack_directory(&entries, 0, &mut blobs)));
        }
        let digits = shard_digits(self.assets.len());
        let mut shards: BTreeMap<String, Vec<(String, Key)>> = BTreeMap::new();
        for (name, key) in &self.assets {
            shards
                .entry(shard_of(name, digits).to_owned())
                .or_default()
                .push((name.clone(), *key));
        }
        let mut shard_chunks = Vec::with_capacity(shards.len());
        for (shard, assets) in &shards {
            let entries: Vec<(&str, Key)> = assets
                .iter()
                .map(|(name, key)| (name.as_str(), *key))
                .collect();
            let chunk = Bytes::from(encode(ASSETS_MAGIC, &entries));
            shard_chunks.push((shard.as_str(), Key::of_bytes(&chunk)));
            blobs.push(chunk);
        }
        let mut root = Vec::with_capacity(16 + (directories.len() + shard_chunks.len()) * 48);
        root.extend_from_slice(&ROOT_MAGIC);
        encode_table(&mut root, &directories);
        encode_table(&mut root, &shard_chunks);
        let root = Bytes::from(root);
        let key = Key::of_bytes(&root);
        blobs.insert(0, root);
        PackedManifest { root: key, blobs }
    }
}

/// Packs a directory's sorted entries, whose names' hashes all start with the same `prefix`
/// digits: one chunk if they fit, else an index over chunks split by further digits. Names are
/// split by hash, not by their own letters, so a folder of `<guid>.json` files and a folder of
/// `rock_01.png` to `rock_99.png` split as evenly.
fn pack_directory(entries: &[(&str, Key)], prefix: usize, blobs: &mut Vec<Bytes>) -> Key {
    if entries.len() <= ENTRIES_PER_CHUNK || prefix >= HASH_DIGITS {
        let chunk = Bytes::from(encode(DIRECTORY_MAGIC, entries));
        let key = Key::of_bytes(&chunk);
        blobs.push(chunk);
        return key;
    }
    let hashes: Vec<String> = entries.iter().map(|(name, _)| name_hash(name)).collect();
    let mut digits = 1;
    let buckets = loop {
        let mut buckets: BTreeMap<&str, Vec<(&str, Key)>> = BTreeMap::new();
        for ((name, key), hash) in entries.iter().zip(&hashes) {
            let bucket = hash.get(..prefix + digits).unwrap_or(hash);
            buckets.entry(bucket).or_default().push((name, *key));
        }
        let fits = buckets
            .values()
            .all(|bucket| bucket.len() <= ENTRIES_PER_CHUNK);
        if fits || digits >= MAX_DIGITS_PER_LEVEL {
            break buckets;
        }
        digits += 1;
    };
    let children: Vec<(&str, Key)> = buckets
        .iter()
        .map(|(bucket, entries)| (*bucket, pack_directory(entries, prefix + digits, blobs)))
        .collect();
    let chunk = Bytes::from(encode(INDEX_MAGIC, &children));
    let key = Key::of_bytes(&chunk);
    blobs.push(chunk);
    key
}

/// The hex BLAKE3 of a file name, which places it in a split directory.
fn name_hash(name: &str) -> String {
    Key::of_bytes(name.as_bytes()).to_string()
}

/// Hex digits of the GUID that name its shard: none while one shard holds every asset, one more
/// each time the table outgrows sixteen times as many shards.
const fn shard_digits(assets: usize) -> usize {
    let mut digits = 0;
    let mut shards: usize = 1;
    while assets > shards.saturating_mul(ASSETS_PER_SHARD) && digits < 8 {
        digits += 1;
        shards = shards.saturating_mul(16);
    }
    digits
}

/// A GUID's shard: its first hex digits. The first eight characters of a hyphenated UUID are hex.
fn shard_of(guid: &str, digits: usize) -> &str {
    guid.get(..digits).unwrap_or(guid)
}

/// What RAM knows about a path or an asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cached {
    Found(Key),
    /// The commit has no asset at this path, or by this GUID.
    Absent,
    /// The path's directory, or the GUID's shard, has not been fetched yet, or was evicted.
    NotLoaded,
}

/// Why a manifest could not be opened or followed.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("no tier has the manifest blob {0}")]
    Missing(Key),
    #[error("the manifest blob {key} is corrupt: {error}")]
    Corrupt { key: Key, error: DecodeError },
}

/// A chunk as RAM holds it.
enum Node {
    /// A directory's files, or a shard of the GUID table.
    Leaf(Table),
    /// Part of a split directory: each child holds the names whose hash starts with its prefix,
    /// `digits` long.
    Index { digits: usize, children: Table },
}

impl Node {
    const fn table(&self) -> &Table {
        match self {
            Self::Leaf(table)
            | Self::Index {
                children: table, ..
            } => table,
        }
    }

    fn weight(&self) -> usize {
        NODE_OVERHEAD + table_weight(self.table())
    }
}

fn table_weight(table: &Table) -> usize {
    table.keys().map(|name| name.len() + ENTRY_OVERHEAD).sum()
}

/// What a chunk is expected to be, by the place that named it.
#[derive(Clone, Copy)]
enum Kind {
    /// A directory's chunk, or a chunk below its index.
    Directory,
    Shard,
}

/// Chunks in RAM within a budget, least recently used out first.
struct Chunks {
    entries: LruCache<Key, Arc<Node>>,
    bytes: usize,
    budget: usize,
}

impl Chunks {
    fn get(&mut self, key: &Key) -> Option<Arc<Node>> {
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: Key, node: Arc<Node>) {
        let weight = node.weight();
        // Too large to keep: the caller still gets it, and the next resolve fetches it again.
        if weight > self.budget || self.entries.contains(&key) {
            return;
        }
        self.entries.put(key, node);
        self.bytes += weight;
        while self.bytes > self.budget {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(evicted.weight());
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Some(removed) = self.entries.pop(key) {
            self.bytes = self.bytes.saturating_sub(removed.weight());
        }
    }
}

/// The manifest a running game resolves paths and asset GUIDs with.
///
/// The root stays in RAM; a directory's chunk, or a shard of the GUID table, is fetched the first
/// time a path or GUID in it is resolved, and kept within a budget, least recently used out
/// first. Following a branch to a new commit swaps the root, drops the chunks the new commit does
/// not name, and reports which paths and assets the game had opened that changed.
pub struct LiveManifest<T> {
    cache: Arc<BlobCache<T>>,
    root: RwLock<Root>,
    /// By chunk key, so a directory unchanged between commits is never fetched again while kept.
    chunks: Mutex<Chunks>,
    /// Directories the game has resolved paths in: the only ones whose changes matter to it.
    opened: Mutex<BTreeSet<Box<str>>>,
    /// Shards of the GUID table the game has resolved assets in.
    opened_shards: Mutex<BTreeSet<Box<str>>>,
}

struct Root {
    key: Key,
    directories: Arc<Table>,
    shards: Arc<Table>,
    /// Hex digits naming a shard, the same for every shard of a commit.
    shard_digits: usize,
}

impl Root {
    fn shard(&self, guid: AssetGuid) -> (Box<str>, Option<Key>) {
        let name = guid.to_string();
        let shard = Box::from(shard_of(&name, self.shard_digits));
        let chunk = self.shards.get(&shard).copied();
        (shard, chunk)
    }
}

/// What following a branch to a new commit changed, among what the game had opened.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changed {
    /// Paths whose asset changed, appeared or went away.
    pub paths: Vec<String>,
    /// Assets whose played form changed, appeared or went away.
    pub assets: Vec<AssetGuid>,
}

impl<T: Tier> LiveManifest<T> {
    /// Opens a manifest keeping up to [`DEFAULT_CHUNK_BUDGET`] of chunks in RAM.
    ///
    /// # Errors
    ///
    /// The root blob is missing or corrupt.
    pub async fn open(cache: Arc<BlobCache<T>>, root: Key) -> Result<Self, ManifestError> {
        Self::open_with_budget(cache, root, DEFAULT_CHUNK_BUDGET).await
    }

    /// Opens a manifest keeping up to `chunk_budget` of chunks in RAM.
    ///
    /// # Errors
    ///
    /// The root blob is missing or corrupt.
    pub async fn open_with_budget(
        cache: Arc<BlobCache<T>>,
        root: Key,
        chunk_budget: ByteSize,
    ) -> Result<Self, ManifestError> {
        let root = fetch_root(&cache, root).await?;
        Ok(Self {
            cache,
            root: RwLock::new(root),
            chunks: Mutex::new(Chunks {
                entries: LruCache::unbounded(),
                bytes: 0,
                budget: usize::try_from(chunk_budget.as_u64()).unwrap_or(usize::MAX),
            }),
            opened: Mutex::default(),
            opened_shards: Mutex::default(),
        })
    }

    pub fn root(&self) -> Key {
        self.root.read().key
    }

    /// About what the manifest holds in RAM: the root's tables, the chunks kept and the names of
    /// what the game opened. Never more than the chunk budget plus the root and those names.
    pub fn memory(&self) -> ByteSize {
        let root = {
            let root = self.root.read();
            table_weight(&root.directories) + table_weight(&root.shards)
        };
        let chunks = self.chunks.lock().bytes;
        let opened: usize = self
            .opened
            .lock()
            .iter()
            .chain(self.opened_shards.lock().iter())
            .map(|name| name.len() + ENTRY_OVERHEAD)
            .sum();
        ByteSize::b((root + chunks + opened) as u64)
    }

    /// The asset at `path` as far as RAM knows: the runtime's path, a hash map probe or a few.
    /// A path under `guid/` ([`crate::formats::guid_path`]) is looked up in the GUID table.
    pub fn resolve_cached(&self, path: &str) -> Cached {
        if let Some((guid, entry)) = guid_entry(path) {
            return self.resolve_entry_cached(guid, &entry);
        }
        let (directory, name) = split(path);
        let Some(chunk) = self.root.read().directories.get(directory).copied() else {
            return Cached::Absent;
        };
        let mut hash = None;
        let mut at = chunk;
        loop {
            let Some(node) = self.chunks.lock().get(&at) else {
                return Cached::NotLoaded;
            };
            match &*node {
                Node::Leaf(files) => {
                    return files
                        .get(name)
                        .copied()
                        .map_or(Cached::Absent, Cached::Found);
                }
                Node::Index { digits, children } => {
                    let hash: &String = hash.get_or_insert_with(|| name_hash(name));
                    match hash.get(..*digits).and_then(|prefix| children.get(prefix)) {
                        Some(child) => at = *child,
                        None => return Cached::Absent,
                    }
                }
            }
        }
    }

    /// The asset at `path`, fetching its directory's chunks on first use.
    ///
    /// # Errors
    ///
    /// A chunk of the directory is missing or corrupt.
    pub async fn resolve(&self, path: &str) -> Result<Option<Key>, ManifestError> {
        if let Some((guid, entry)) = guid_entry(path) {
            return self.resolve_entry(guid, &entry).await;
        }
        let (directory, name) = split(path);
        let Some(chunk) = self.root.read().directories.get(directory).copied() else {
            return Ok(None);
        };
        if !self.opened.lock().contains(directory) {
            self.opened.lock().insert(Box::from(directory));
        }
        let mut hash = None;
        let mut at = chunk;
        loop {
            let node = self.node(at, Kind::Directory).await?;
            match &*node {
                Node::Leaf(files) => return Ok(files.get(name).copied()),
                Node::Index { digits, children } => {
                    let hash: &String = hash.get_or_insert_with(|| name_hash(name));
                    match hash.get(..*digits).and_then(|prefix| children.get(prefix)) {
                        Some(child) => at = *child,
                        None => return Ok(None),
                    }
                }
            }
        }
    }

    /// The played form of the asset `guid` as far as RAM knows: a hash map probe or two.
    pub fn resolve_asset_cached(&self, guid: AssetGuid) -> Cached {
        self.resolve_entry_cached(guid, &guid.to_string())
    }

    /// The played form of the asset `guid`, fetching its shard of the GUID table on first use.
    ///
    /// # Errors
    ///
    /// The shard's chunk is missing or corrupt.
    pub async fn resolve_asset(&self, guid: AssetGuid) -> Result<Option<Key>, ManifestError> {
        self.resolve_entry(guid, &guid.to_string()).await
    }

    /// An entry of the GUID table in `guid`'s shard as far as RAM knows.
    fn resolve_entry_cached(&self, guid: AssetGuid, entry: &str) -> Cached {
        let (_, chunk) = self.root.read().shard(guid);
        let Some(chunk) = chunk else {
            return Cached::Absent;
        };
        let Some(node) = self.chunks.lock().get(&chunk) else {
            return Cached::NotLoaded;
        };
        node.table()
            .get(entry)
            .copied()
            .map_or(Cached::Absent, Cached::Found)
    }

    /// An entry of the GUID table in `guid`'s shard, fetching the shard on first use.
    async fn resolve_entry(
        &self,
        guid: AssetGuid,
        entry: &str,
    ) -> Result<Option<Key>, ManifestError> {
        let (shard, chunk) = self.root.read().shard(guid);
        let Some(chunk) = chunk else {
            return Ok(None);
        };
        if !self.opened_shards.lock().contains(&shard) {
            self.opened_shards.lock().insert(shard);
        }
        let assets = self.node(chunk, Kind::Shard).await?;
        Ok(assets.table().get(entry).copied())
    }

    /// Follows the branch to the commit whose root is `root`. Only chunks of directories and GUID
    /// shards the game opened and that changed are fetched, and in a split directory only the
    /// chunks below an index entry that changed. Returns the paths and assets in those whose
    /// played form changed, appeared or went away, so the game reloads exactly those.
    ///
    /// # Errors
    ///
    /// The new root, or a changed chunk the game needs, is missing or corrupt. The manifest then
    /// stays on its current commit.
    pub async fn switch_to(&self, root: Key) -> Result<Changed, ManifestError> {
        let next = fetch_root(&self.cache, root).await?;
        let (before, before_shards, before_digits) = {
            let current = self.root.read();
            (
                Arc::clone(&current.directories),
                Arc::clone(&current.shards),
                current.shard_digits,
            )
        };
        let mut changed = Changed::default();
        let opened: Vec<Box<str>> = self.opened.lock().iter().cloned().collect();
        for directory in opened {
            let old = before.get(&directory).copied();
            let new = next.directories.get(&directory).copied();
            for name in self.differences(old, new).await? {
                changed.paths.push(join(&directory, &name));
            }
        }
        // A table that split into more shards names every opened GUID anew, so compare by GUID.
        let opened_shards: Vec<Box<str>> = self.opened_shards.lock().iter().cloned().collect();
        let mut reopened = BTreeSet::new();
        for shard in opened_shards {
            let old = before_shards.get(&shard).copied();
            let new_shards: Vec<Key> = if before_digits == next.shard_digits {
                next.shards.get(&shard).copied().into_iter().collect()
            } else {
                next.shards
                    .iter()
                    .filter(|(name, _)| name.starts_with(&*shard) || shard.starts_with(&***name))
                    .map(|(name, key)| {
                        reopened.insert(name.clone());
                        *key
                    })
                    .collect()
            };
            if new_shards == old.into_iter().collect::<Vec<_>>() {
                continue;
            }
            let old_assets = match old {
                Some(chunk) => self.node(chunk, Kind::Shard).await?,
                None => Arc::new(Node::Leaf(Table::default())),
            };
            let mut new_assets = Table::default();
            for chunk in new_shards {
                new_assets.extend(
                    self.node(chunk, Kind::Shard)
                        .await?
                        .table()
                        .iter()
                        .filter(|(name, _)| name.starts_with(&*shard))
                        .map(|(name, key)| (name.clone(), *key)),
                );
            }
            // A high mip's entry, `<guid>.<side>`, changes its texture.
            let mut assets: Vec<AssetGuid> = names_differing(old_assets.table(), &new_assets)
                .filter_map(|name| name.split('.').next()?.parse().ok())
                .collect();
            assets.sort_unstable();
            assets.dedup();
            changed.assets.extend(assets);
        }
        if before_digits != next.shard_digits {
            *self.opened_shards.lock() = reopened;
        }
        // What the new commit does not name can never be resolved again, so it is forgotten:
        // following many branches holds no more than following one.
        self.opened
            .lock()
            .retain(|directory| next.directories.contains_key(directory));
        self.opened_shards
            .lock()
            .retain(|shard| next.shards.contains_key(shard));
        self.keep_reachable(next.directories.values().chain(next.shards.values()));
        *self.root.write() = next;
        Ok(changed)
    }

    /// Drops every chunk in RAM that the given chunks, and the indexes among them, do not reach.
    /// The blob cache may still hold their bytes.
    fn keep_reachable<'a>(&self, roots: impl Iterator<Item = &'a Key>) {
        let mut chunks = self.chunks.lock();
        let mut reachable = HashSet::default();
        let mut stack: Vec<Key> = roots.copied().collect();
        while let Some(key) = stack.pop() {
            if !reachable.insert(key) {
                continue;
            }
            if let Some(node) = chunks.entries.peek(&key)
                && let Node::Index { children, .. } = &**node
            {
                stack.extend(children.values().copied());
            }
        }
        let unreachable: Vec<Key> = chunks
            .entries
            .iter()
            .map(|(key, _)| *key)
            .filter(|key| !reachable.contains(key))
            .collect();
        for key in unreachable {
            chunks.remove(&key);
        }
    }

    /// Names whose key differs between two versions of a directory, descending only into the
    /// parts of a split directory whose chunks differ.
    async fn differences(
        &self,
        old: Option<Key>,
        new: Option<Key>,
    ) -> Result<Vec<Box<str>>, ManifestError> {
        let mut names = Vec::new();
        let mut pairs = vec![(old, new)];
        while let Some((old, new)) = pairs.pop() {
            if old == new {
                continue;
            }
            let old_node = match old {
                Some(chunk) => Some(self.node(chunk, Kind::Directory).await?),
                None => None,
            };
            let new_node = match new {
                Some(chunk) => Some(self.node(chunk, Kind::Directory).await?),
                None => None,
            };
            if let (
                Some(Node::Index {
                    digits: old_digits,
                    children: old_children,
                }),
                Some(Node::Index {
                    digits: new_digits,
                    children: new_children,
                }),
            ) = (old_node.as_deref(), new_node.as_deref())
                && old_digits == new_digits
            {
                let prefixes: BTreeSet<&Box<str>> =
                    old_children.keys().chain(new_children.keys()).collect();
                pairs.extend(prefixes.into_iter().map(|prefix| {
                    (
                        old_children.get(prefix).copied(),
                        new_children.get(prefix).copied(),
                    )
                }));
                continue;
            }
            let old_files = self.files(old_node).await?;
            let new_files = self.files(new_node).await?;
            names.extend(names_differing(&old_files, &new_files));
        }
        Ok(names)
    }

    /// Every file below a directory's chunk.
    async fn files(&self, node: Option<Arc<Node>>) -> Result<Table, ManifestError> {
        let mut files = Table::default();
        let mut stack: Vec<Arc<Node>> = node.into_iter().collect();
        while let Some(node) = stack.pop() {
            match &*node {
                Node::Leaf(entries) => {
                    files.extend(entries.iter().map(|(name, key)| (name.clone(), *key)));
                }
                Node::Index { children, .. } => {
                    for child in children.values() {
                        stack.push(self.node(*child, Kind::Directory).await?);
                    }
                }
            }
        }
        Ok(files)
    }

    async fn node(&self, chunk: Key, kind: Kind) -> Result<Arc<Node>, ManifestError> {
        let kept = self.chunks.lock().get(&chunk);
        if let Some(node) = kept {
            return Ok(node);
        }
        let bytes = self
            .cache
            .get(chunk)
            .await
            .ok_or(ManifestError::Missing(chunk))?;
        let node = Arc::new(
            decode_node(&bytes, kind)
                .map_err(|error| ManifestError::Corrupt { key: chunk, error })?,
        );
        self.chunks.lock().insert(chunk, Arc::clone(&node));
        Ok(node)
    }
}

fn decode_node(bytes: &[u8], kind: Kind) -> Result<Node, DecodeError> {
    match kind {
        Kind::Shard => Ok(Node::Leaf(decode(ASSETS_MAGIC, bytes)?)),
        Kind::Directory if bytes.get(..8) == Some(INDEX_MAGIC.as_slice()) => {
            let children = decode(INDEX_MAGIC, bytes)?;
            let digits = children.keys().next().map_or(0, |prefix| prefix.len());
            if children.keys().any(|prefix| prefix.len() != digits) {
                return Err(DecodeError::UnevenIndex);
            }
            Ok(Node::Index { digits, children })
        }
        Kind::Directory => Ok(Node::Leaf(decode(DIRECTORY_MAGIC, bytes)?)),
    }
}

fn names_differing<'a>(old: &'a Table, new: &'a Table) -> impl Iterator<Item = Box<str>> + 'a {
    let names: BTreeSet<&Box<str>> = old.keys().chain(new.keys()).collect();
    names
        .into_iter()
        .filter(|name| old.get(*name) != new.get(*name))
        .cloned()
}

async fn fetch_root<T: Tier>(cache: &BlobCache<T>, key: Key) -> Result<Root, ManifestError> {
    let bytes = cache.get(key).await.ok_or(ManifestError::Missing(key))?;
    let corrupt = |error| ManifestError::Corrupt { key, error };
    let mut reader = Reader::new(&bytes);
    if reader.take(8).map_err(corrupt)? != ROOT_MAGIC.as_slice() {
        return Err(corrupt(DecodeError::WrongMagic));
    }
    let directories = decode_table(&mut reader).map_err(corrupt)?;
    let shards = decode_table(&mut reader).map_err(corrupt)?;
    let shard_digits = shards.keys().next().map_or(0, |name| name.len());
    Ok(Root {
        key,
        directories: Arc::new(directories),
        shards: Arc::new(shards),
        shard_digits,
    })
}

/// A path's directory and name. Files at the top of the repository are in the directory `""`.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::collections::HashMap;

    use bytes::Bytes;
    use bytesize::ByteSize;
    use futures_executor::block_on;
    use parking_lot::Mutex;

    use super::{
        ASSETS_PER_SHARD, Cached, DIRECTORY_MAGIC, ENTRIES_PER_CHUNK, INDEX_MAGIC, LiveManifest,
        ManifestBuilder, shard_digits,
    };
    use crate::{AssetGuid, BlobCache, BlobFuture, Key, Tier};

    /// An origin shared with the test, so it can add a new commit's blobs.
    #[derive(Clone, Default)]
    struct Origin {
        blobs: Arc<Mutex<HashMap<Key, Bytes>>>,
        asked: Arc<AtomicUsize>,
    }

    impl Tier for Origin {
        fn get(&self, hash: Key) -> BlobFuture {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let found = self.blobs.lock().get(&hash).cloned();
            Box::pin(async move { found })
        }
    }

    impl Origin {
        fn publish(&self, builder: &ManifestBuilder) -> Key {
            let packed = builder.finish();
            let mut blobs = self.blobs.lock();
            for blob in packed.blobs {
                blobs.insert(Key::of_bytes(&blob), blob);
            }
            drop(blobs);
            packed.root
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    fn commit(rock: &[u8]) -> ManifestBuilder {
        let mut builder = ManifestBuilder::default();
        builder.insert("textures/rock.ktx2", Key::of_bytes(rock));
        builder.insert("textures/sand.ktx2", Key::of_bytes(b"sand"));
        builder.insert("shaders/water.wgsl", Key::of_bytes(b"water"));
        builder.insert("readme.txt", Key::of_bytes(b"readme"));
        builder
    }

    #[test]
    fn a_directory_is_fetched_once_then_resolved_in_ram() {
        let origin = Origin::default();
        let root = origin.publish(&commit(b"rock"));
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::mib(1)));
        let manifest = block_on(LiveManifest::open(cache, root)).unwrap();
        assert_eq!(origin.asked(), 1, "only the root");
        assert_eq!(
            manifest.resolve_cached("textures/rock.ktx2"),
            Cached::NotLoaded
        );

        let rock = block_on(manifest.resolve("textures/rock.ktx2")).unwrap();
        assert_eq!(rock, Some(Key::of_bytes(b"rock")));
        assert_eq!(origin.asked(), 2, "the root and the textures chunk");
        assert_eq!(
            manifest.resolve_cached("textures/sand.ktx2"),
            Cached::Found(Key::of_bytes(b"sand"))
        );
        assert_eq!(
            manifest.resolve_cached("textures/gone.ktx2"),
            Cached::Absent
        );
        assert_eq!(manifest.resolve_cached("nowhere/gone.ktx2"), Cached::Absent);
        assert_eq!(
            block_on(manifest.resolve("readme.txt")).unwrap(),
            Some(Key::of_bytes(b"readme"))
        );
        assert_eq!(origin.asked(), 3, "the shaders chunk was never needed");
    }

    #[test]
    fn following_a_branch_fetches_only_changed_opened_directories() {
        let origin = Origin::default();
        let before = origin.publish(&commit(b"rock"));
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::mib(1)));
        let manifest = block_on(LiveManifest::open(cache, before)).unwrap();
        block_on(manifest.resolve("textures/rock.ktx2")).unwrap();
        let asked = origin.asked();

        let mut next = commit(b"rock, mossy");
        next.insert("shaders/sky.wgsl", Key::of_bytes(b"sky"));
        let after = origin.publish(&next);
        let changed = block_on(manifest.switch_to(after)).unwrap();

        assert_eq!(changed.paths, vec!["textures/rock.ktx2".to_owned()]);
        assert!(changed.assets.is_empty(), "no asset was opened by GUID");
        assert_eq!(
            origin.asked() - asked,
            2,
            "the new root and the new textures chunk; shaders changed but were never opened"
        );
        assert_eq!(manifest.root(), after);
        assert_eq!(
            manifest.resolve_cached("textures/rock.ktx2"),
            Cached::Found(Key::of_bytes(b"rock, mossy"))
        );
    }

    /// A commit of `count` assets, GUIDs spread as a UUID v5 spreads them, the first one `first`.
    fn assets(count: u128, first: &[u8]) -> ManifestBuilder {
        let mut builder = ManifestBuilder::default();
        for n in 0..count {
            let guid =
                AssetGuid::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835));
            let content = if n == 0 {
                first.to_vec()
            } else {
                n.to_le_bytes().to_vec()
            };
            builder.insert_asset(guid, Key::of_bytes(&content));
        }
        builder
    }

    #[test]
    fn an_asset_is_found_by_guid_in_its_shard_alone() {
        let origin = Origin::default();
        let count = 3 * ASSETS_PER_SHARD as u128;
        let root = origin.publish(&assets(count, b"bollard"));
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::mib(4)));
        let manifest = block_on(LiveManifest::open(cache, root)).unwrap();
        let bollard = AssetGuid::from_u128(0);
        assert_eq!(manifest.resolve_asset_cached(bollard), Cached::NotLoaded);
        assert_eq!(
            block_on(manifest.resolve_asset(bollard)).unwrap(),
            Some(Key::of_bytes(b"bollard"))
        );
        assert_eq!(origin.asked(), 2, "the root and one shard of sixteen");
        assert_eq!(
            block_on(manifest.resolve_asset(AssetGuid::from_u128(u128::MAX))).unwrap(),
            None
        );
    }

    #[test]
    fn a_texture_s_high_mips_are_found_by_its_guid_path_in_its_shard() {
        use crate::formats::{PlayedAs, guid_path};
        use crate::split_mips::high_mip_path;

        let origin = Origin::default();
        let mut builder = assets(3 * ASSETS_PER_SHARD as u128, b"other");
        let wall = AssetGuid::from_u128(1);
        builder.insert_asset(wall, Key::of_bytes(b"tail"));
        builder.insert_high_mip(wall, 2048, Key::of_bytes(b"mip 2048"));
        let root = origin.publish(&builder);
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::mib(4)));
        let manifest = block_on(LiveManifest::open(cache, root)).unwrap();
        let tail = guid_path(wall, PlayedAs::Texture);
        assert_eq!(
            block_on(manifest.resolve(&tail)).unwrap(),
            Some(Key::of_bytes(b"tail"))
        );
        let mip = high_mip_path(&tail, 2048);
        assert_eq!(
            manifest.resolve_cached(&mip),
            Cached::Found(Key::of_bytes(b"mip 2048")),
            "the mip is in the shard the tail opened"
        );
        assert_eq!(origin.asked(), 2, "the root and one shard");
        assert_eq!(
            block_on(manifest.resolve(&high_mip_path(&tail, 4096))).unwrap(),
            None
        );
    }

    #[test]
    fn the_guid_table_splits_as_it_grows() {
        assert_eq!(shard_digits(0), 0);
        assert_eq!(shard_digits(ASSETS_PER_SHARD), 0);
        assert_eq!(shard_digits(ASSETS_PER_SHARD + 1), 1);
        assert_eq!(
            shard_digits(100_000),
            2,
            "an open world's 100k assets: 256 shards"
        );
        assert_eq!(shard_digits(1_000_000), 3);
    }

    #[test]
    fn following_a_branch_names_the_opened_assets_that_changed() {
        let origin = Origin::default();
        let before = origin.publish(&assets(10, b"bollard"));
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::mib(4)));
        let manifest = block_on(LiveManifest::open(cache, before)).unwrap();
        let bollard = AssetGuid::from_u128(0);
        block_on(manifest.resolve_asset(bollard)).unwrap();

        let after = origin.publish(&assets(10, b"bollard, dented"));
        let changed = block_on(manifest.switch_to(after)).unwrap();
        assert_eq!(changed.assets, vec![bollard]);
        assert!(changed.paths.is_empty(), "no path was opened");
        assert_eq!(
            manifest.resolve_asset_cached(bollard),
            Cached::Found(Key::of_bytes(b"bollard, dented"))
        );

        // Growing past one shard renames every shard; the change is still found by GUID.
        let grown = origin.publish(&assets(4 * ASSETS_PER_SHARD as u128, b"bollard, fixed"));
        let changed = block_on(manifest.switch_to(grown)).unwrap();
        assert_eq!(changed.assets.first(), Some(&bollard));
        assert_eq!(
            block_on(manifest.resolve_asset(bollard)).unwrap(),
            Some(Key::of_bytes(b"bollard, fixed"))
        );
    }

    #[test]
    fn an_unchanged_commit_packs_to_the_same_root() {
        assert_eq!(commit(b"rock").finish().root, commit(b"rock").finish().root);
        assert_ne!(commit(b"rock").finish().root, commit(b"moss").finish().root);
    }

    fn varint(output: &mut Vec<u8>, value: usize) {
        crate::codec::write_varint(output, value);
    }

    #[test]
    fn a_directory_of_up_to_1024_files_packs_as_before_indexes() {
        let mut builder = ManifestBuilder::default();
        builder.insert("textures/rock.ktx2", Key::of_bytes(b"rock"));
        builder.insert("textures/sand.ktx2", Key::of_bytes(b"sand"));
        // HBDIR1, two entries, the second sharing nothing with the first.
        let mut expected = DIRECTORY_MAGIC.to_vec();
        varint(&mut expected, 2);
        for (name, content) in [("rock.ktx2", b"rock"), ("sand.ktx2", b"sand")] {
            varint(&mut expected, 0);
            varint(&mut expected, name.len());
            expected.extend_from_slice(name.as_bytes());
            expected.extend_from_slice(Key::of_bytes(content).as_bytes());
        }
        let packed = builder.finish();
        assert_eq!(packed.blobs.len(), 2, "the root and one chunk");
        assert_eq!(
            packed.blobs.get(1).map(|blob| blob.to_vec()),
            Some(expected)
        );

        let mut full = ManifestBuilder::default();
        for n in 0..ENTRIES_PER_CHUNK {
            full.insert(&format!("props/prop_{n:04}.mesh"), Key::of_bytes(b"prop"));
        }
        assert_eq!(
            full.finish().blobs.len(),
            2,
            "1,024 files are still one chunk"
        );
    }

    fn big_directory(count: usize, changed: Option<usize>) -> ManifestBuilder {
        let mut builder = ManifestBuilder::default();
        for n in 0..count {
            let content = if Some(n) == changed {
                format!("{n} edited")
            } else {
                n.to_string()
            };
            builder.insert(
                &format!("scenes/world/{n:05}.entity.json"),
                Key::of_bytes(content.as_bytes()),
            );
        }
        builder
    }

    #[test]
    fn a_directory_of_5000_files_splits_and_an_edit_refetches_one_leaf() {
        let packed = big_directory(5_000, None).finish();
        assert!(
            packed
                .blobs
                .iter()
                .any(|blob| blob.starts_with(&INDEX_MAGIC)),
            "an index"
        );
        let leaves = packed
            .blobs
            .iter()
            .filter(|blob| blob.starts_with(&DIRECTORY_MAGIC))
            .count();
        assert_eq!(leaves, 16, "one hex digit: 16 leaves of about 312 files");

        let origin = Origin::default();
        let before = origin.publish(&big_directory(5_000, None));
        // No RAM in the blob cache, so every fetch the manifest makes reaches the origin.
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::b(0)));
        let manifest = block_on(LiveManifest::open(cache, before)).unwrap();
        for n in 0..5_000 {
            let path = format!("scenes/world/{n:05}.entity.json");
            assert_eq!(
                block_on(manifest.resolve(&path)).unwrap(),
                Some(Key::of_bytes(n.to_string().as_bytes()))
            );
        }
        assert_eq!(
            origin.asked(),
            1 + 1 + 16,
            "the root, the index, every leaf"
        );
        assert_eq!(
            block_on(manifest.resolve("scenes/world/gone.entity.json")).unwrap(),
            None
        );

        let after = origin.publish(&big_directory(5_000, Some(1_234)));
        let asked = origin.asked();
        let changed = block_on(manifest.switch_to(after)).unwrap();
        assert_eq!(
            changed.paths,
            vec!["scenes/world/01234.entity.json".to_owned()]
        );
        assert_eq!(
            origin.asked() - asked,
            3,
            "the new root, the new index and the one leaf that changed"
        );
        assert_eq!(
            manifest.resolve_cached("scenes/world/01234.entity.json"),
            Cached::Found(Key::of_bytes(b"1234 edited"))
        );
    }

    #[test]
    fn an_evicted_chunk_is_fetched_again() {
        let origin = Origin::default();
        let root = origin.publish(&commit(b"rock"));
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::b(0)));
        // Room for one small chunk at a time.
        let manifest = block_on(LiveManifest::open_with_budget(
            cache,
            root,
            ByteSize::b(300),
        ))
        .unwrap();
        block_on(manifest.resolve("textures/rock.ktx2")).unwrap();
        block_on(manifest.resolve("shaders/water.wgsl")).unwrap();
        assert_eq!(
            manifest.resolve_cached("textures/rock.ktx2"),
            Cached::NotLoaded,
            "textures was the least recently used"
        );
        let asked = origin.asked();
        assert_eq!(
            block_on(manifest.resolve("textures/rock.ktx2")).unwrap(),
            Some(Key::of_bytes(b"rock"))
        );
        assert_eq!(origin.asked() - asked, 1);
        assert!(manifest.memory() <= ByteSize::b(300 + 4 * 200));
    }

    /// A branch with its own content everywhere: small directories, one split directory, a
    /// folder only it has, and a GUID table of three shards.
    fn branch(number: usize) -> (ManifestBuilder, Vec<String>, Vec<AssetGuid>) {
        let mut builder = ManifestBuilder::default();
        let mut paths = Vec::new();
        let content = |name: &str| Key::of_bytes(format!("{number} {name}").as_bytes());
        for level in 0..3 {
            for file in 0..200 {
                paths.push(format!("levels/level_{level}/prop_{file:03}.mesh"));
            }
        }
        for entity in 0..3_000 {
            paths.push(format!("scenes/world/{entity:05}.entity.json"));
        }
        for note in 0..10 {
            paths.push(format!("branches/branch_{number:03}/note_{note}.txt"));
        }
        for path in &paths {
            builder.insert(path, content(path));
        }
        let mut guids = Vec::new();
        for n in 0..1_500_u128 {
            let guid =
                AssetGuid::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835));
            builder.insert_asset(guid, content(&guid.to_string()));
            guids.push(guid);
        }
        (builder, paths, guids)
    }

    #[test]
    fn memory_stays_flat_across_100_branch_switches() {
        let budget = ByteSize::mib(2);
        let origin = Origin::default();
        let (first, paths, guids) = branch(0);
        let root = origin.publish(&first);
        let cache = Arc::new(BlobCache::new(origin.clone(), ByteSize::b(0)));
        let manifest = block_on(LiveManifest::open_with_budget(cache, root, budget)).unwrap();
        let open_everything = |paths: &[String], guids: &[AssetGuid]| {
            for path in paths {
                assert!(block_on(manifest.resolve(path)).unwrap().is_some());
            }
            for guid in guids {
                assert!(block_on(manifest.resolve_asset(*guid)).unwrap().is_some());
            }
        };
        open_everything(&paths, &guids);
        let after_first = manifest.memory();
        let mut most = after_first;
        for number in 1..=100 {
            let (next, paths, guids) = branch(number);
            let root = origin.publish(&next);
            let changed = block_on(manifest.switch_to(root)).unwrap();
            assert_eq!(changed.assets.len(), guids.len(), "every asset changed");
            open_everything(&paths, &guids);
            most = most.max(manifest.memory());
        }
        let after_last = manifest.memory();
        println!(
            "manifest memory: {after_first} after one branch, {after_last} after 101, {most} at most"
        );
        assert!(most <= budget, "{most} is over the budget");
        assert!(
            after_last.as_u64() <= after_first.as_u64() + after_first.as_u64() / 20,
            "{after_last} after 101 branches against {after_first} after one"
        );
    }
}
