use alloc::sync::Arc;
use core::future::{Future, ready};
use core::sync::atomic::{AtomicU64, Ordering};
use std::path::Path;

use bevy::asset::io::{AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, VecReader};
use homebase_content::{BlobCache, Cached, LiveManifest, Tier};

use crate::gpu_textures::{FULL_SIZE_BUDGET, GpuTextures, decode_blocks};

/// An asset source over the branch the player follows.
///
/// Resolving a path is a lookup in the manifest held in RAM, and a blob already in the RAM cache
/// is returned without waiting; only a directory chunk or a blob not yet in RAM goes to the next
/// tier.
pub struct ContentStoreReader<T> {
    manifest: Arc<LiveManifest<T>>,
    cache: Arc<BlobCache<T>>,
    textures: GpuTextures,
    /// Bytes of pixels made of blocks so far.
    decoded: AtomicU64,
}

impl<T> ContentStoreReader<T> {
    /// A texture's file in what this GPU samples; any other file as it is.
    fn for_this_gpu(&self, file: &[u8]) -> Vec<u8> {
        if self.textures == GpuTextures::Pixels {
            let full_size = self.decoded.load(Ordering::Relaxed) < FULL_SIZE_BUDGET.as_u64();
            if let Some(pixels) = decode_blocks(file, full_size) {
                self.decoded
                    .fetch_add(pixels.len() as u64, Ordering::Relaxed);
                return pixels;
            }
        }
        file.to_vec()
    }
}

/// Builds the asset source to register before `AssetPlugin`.
///
/// Registered as `"converted"`, the game loads `converted://shaders/water.wgsl`. The game keeps
/// `manifest` to follow the branch with [`LiveManifest::switch_to`], then reloads the paths it
/// reports.
///
/// `textures` is what the GPU samples: its files are turned into that as they are read.
pub fn content_store_source<T: Tier>(
    manifest: Arc<LiveManifest<T>>,
    cache: Arc<BlobCache<T>>,
    textures: GpuTextures,
) -> AssetSourceBuilder {
    AssetSourceBuilder::new(move || {
        Box::new(ContentStoreReader {
            manifest: Arc::clone(&manifest),
            cache: Arc::clone(&cache),
            textures,
            decoded: AtomicU64::new(0),
        })
    })
}

impl<T: Tier> AssetReader for ContentStoreReader<T> {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        let not_found = || AssetReaderError::NotFound(path.to_owned());
        let text = path.to_str().ok_or_else(not_found)?;
        let key = match self.manifest.resolve_cached(text) {
            Cached::Found(key) => key,
            Cached::Absent => return Err(not_found()),
            Cached::NotLoaded => self
                .manifest
                .resolve(text)
                .await
                .map_err(|error| AssetReaderError::Io(Arc::new(std::io::Error::other(error))))?
                .ok_or_else(not_found)?,
        };
        let bytes = match self.cache.get_cached(&key) {
            Some(bytes) => bytes,
            None => self.cache.get(key).await.ok_or_else(not_found)?,
        };
        Ok(VecReader::new(self.for_this_gpu(&bytes)))
    }

    // Converted assets carry no `.meta` files: their settings were applied when they were
    // converted.
    fn read_meta<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl Future<Output = Result<VecReader, AssetReaderError>> {
        ready(Err(AssetReaderError::NotFound(path.to_owned())))
    }

    fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> impl Future<Output = Result<Box<PathStream>, AssetReaderError>> {
        ready(Err(AssetReaderError::NotFound(path.to_owned())))
    }

    fn is_directory<'a>(
        &'a self,
        _path: &'a Path,
    ) -> impl Future<Output = Result<bool, AssetReaderError>> {
        ready(Ok(false))
    }
}
