//! What the player pays at runtime: resolving a path in RAM, a RAM cache hit, opening a branch,
//! and what the server pays to pack a commit. Sized for a large game: 100,000 assets in 1,000
//! directories, or 100,000 in one directory split under an index. Run with
//! `cargo bench -p homebase_content`.

extern crate alloc;

use alloc::sync::Arc;
use std::collections::HashMap;

use bytes::Bytes;
use bytesize::ByteSize;
use divan::Bencher;
use futures_executor::block_on;
use homebase_content::{BlobCache, BlobFuture, Key, LiveManifest, ManifestBuilder, Tier};

const DIRECTORIES: usize = 1_000;
const FILES_PER_DIRECTORY: usize = 100;

fn main() {
    divan::main();
}

struct Origin(HashMap<Key, Bytes>);

impl Tier for Origin {
    fn get(&self, hash: Key) -> BlobFuture {
        let found = self.0.get(&hash).cloned();
        Box::pin(async move { found })
    }
}

fn paths() -> Vec<String> {
    (0..DIRECTORIES)
        .flat_map(|directory| {
            (0..FILES_PER_DIRECTORY).map(move |file| {
                format!("levels/level_{directory:04}/props/prop_{file:03}_albedo.ktx2")
            })
        })
        .collect()
}

fn builder(paths: &[String]) -> ManifestBuilder {
    let mut builder = ManifestBuilder::default();
    for path in paths {
        builder.insert(path, Key::of_bytes(path.as_bytes()));
    }
    builder
}

fn origin(paths: &[String]) -> (Key, Origin) {
    let packed = builder(paths).finish();
    let blobs = packed
        .blobs
        .into_iter()
        .map(|blob| (Key::of_bytes(&blob), blob))
        .collect();
    (packed.root, Origin(blobs))
}

#[divan::bench(sample_count = 20)]
fn pack_a_commit(bencher: Bencher<'_, '_>) {
    let paths = paths();
    let builder = builder(&paths);
    bencher.bench(|| divan::black_box(builder.finish()));
}

#[divan::bench(sample_count = 50)]
fn open_a_branch(bencher: Bencher<'_, '_>) {
    let paths = paths();
    let (root, origin) = origin(&paths);
    let cache = Arc::new(BlobCache::new(origin, ByteSize::gib(1)));
    block_on(cache.get(root));
    bencher.bench(|| block_on(LiveManifest::open(Arc::clone(&cache), root)).map(|_| ()));
}

#[divan::bench]
fn resolve_a_path_in_ram(bencher: Bencher<'_, '_>) {
    let paths = paths();
    let (root, origin) = origin(&paths);
    let cache = Arc::new(BlobCache::new(origin, ByteSize::gib(1)));
    let manifest = block_on(LiveManifest::open(cache, root)).expect("the root is in the origin");
    for path in &paths {
        block_on(manifest.resolve(path)).expect("every chunk is in the origin");
    }
    let mut next = 0_usize;
    bencher.bench_local(|| {
        next = (next + 7_919) % paths.len();
        divan::black_box(paths.get(next).map(|path| manifest.resolve_cached(path)))
    });
}

#[divan::bench]
fn get_a_blob_from_ram(bencher: Bencher<'_, '_>) {
    let blob = Bytes::from(vec![7_u8; 64 * 1024]);
    let hash = Key::of_bytes(&blob);
    let cache = BlobCache::new(Origin(HashMap::from([(hash, blob)])), ByteSize::mib(1));
    block_on(cache.get(hash));
    bencher.bench(|| divan::black_box(cache.get_cached(&hash)));
}

#[divan::bench(sample_count = 50)]
fn verify_a_fetched_megabyte(bencher: Bencher<'_, '_>) {
    let blob = vec![7_u8; 1024 * 1024];
    bencher.bench(|| divan::black_box(Key::of_bytes(&blob)));
}

/// One directory of 100,000 files, as an open world's flat folder of entities: an index of 256
/// chunks of about 390 files, so a resolve hashes the name and probes two maps.
fn flat_paths() -> Vec<String> {
    (0..DIRECTORIES * FILES_PER_DIRECTORY)
        .map(|entity| format!("scenes/world/{entity:06}.entity.json"))
        .collect()
}

#[divan::bench]
fn resolve_a_path_in_ram_through_an_index(bencher: Bencher<'_, '_>) {
    let paths = flat_paths();
    let (root, origin) = origin(&paths);
    let cache = Arc::new(BlobCache::new(origin, ByteSize::gib(1)));
    let manifest = block_on(LiveManifest::open_with_budget(
        cache,
        root,
        ByteSize::gib(1),
    ))
    .expect("the root is in the origin");
    for path in &paths {
        block_on(manifest.resolve(path)).expect("every chunk is in the origin");
    }
    let mut next = 0_usize;
    bencher.bench_local(|| {
        next = (next + 7_919) % paths.len();
        divan::black_box(paths.get(next).map(|path| manifest.resolve_cached(path)))
    });
}
