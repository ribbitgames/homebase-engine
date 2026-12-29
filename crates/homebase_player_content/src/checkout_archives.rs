//! Archives made from a checkout: the ones a published project plays from, made on demand from
//! the checkout's JSON. The native player's `converted://` source serves them beside the
//! converted meshes ([`homebase_player_converting::converting_source`]); this source alone serves them beside the
//! converted folder.
//!
//! The native player then plays a checkout as the browser plays a branch: from scenes' world
//! indices and cells and the archives of materials and characters, never from JSON. Making the
//! Bistro exterior's world from its 1,342 entity files takes a fraction of a second, nearly all
//! of it opening files, so an edited file shows on the next run with no publish.

use alloc::sync::Arc;
use core::future::{Future, ready};
use std::path::{Path, PathBuf};

use std::collections::HashMap;
use std::sync::OnceLock;

use bevy::asset::io::file::FileAssetReader;
use bevy::asset::io::{
    AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader as _, VecReader,
};
use homebase_content::AssetPaths;
use homebase_project::world::parse_cell;
use homebase_project::{
    ARCHIVED_SUFFIXES, CheckoutWorld, archive_raw, list_folder, world_from_folder,
};
use parking_lot::Mutex;

/// Reads archives made from a checkout, and other converted files from a folder.
pub struct CheckoutArchives {
    project: PathBuf,
    converted: FileAssetReader,
    worlds: Mutex<HashMap<String, Arc<CheckoutWorld>>>,
    /// The checkout's assets by GUID, listed once, when a world is first made.
    assets: OnceLock<AssetPaths>,
}

/// The converted source of a checkout at `project`, whose other converted files, such as ACL
/// clips and baked probes, are in `converted`.
pub fn checkout_archives_source(project: &Path, converted: &Path) -> AssetSourceBuilder {
    let project = project.to_path_buf();
    let converted = converted.to_path_buf();
    AssetSourceBuilder::new(move || Box::new(CheckoutArchives::new(&project, &converted)))
}

impl CheckoutArchives {
    /// Archives made from the checkout at `project`, beside the other converted files in
    /// `converted`.
    pub fn new(project: &Path, converted: &Path) -> Self {
        Self {
            project: project.to_path_buf(),
            converted: FileAssetReader::new(converted),
            worlds: Mutex::default(),
            assets: OnceLock::new(),
        }
    }

    /// A scene's world and cells, made once per run.
    fn world(&self, scene: &str) -> Result<Arc<CheckoutWorld>, AssetReaderError> {
        if let Some(world) = self.worlds.lock().get(scene) {
            return Ok(Arc::clone(world));
        }
        let world = Arc::new(
            world_from_folder(
                &self.project,
                scene,
                self.assets.get_or_init(|| list_folder(&self.project)),
            )
            .map_err(|error| AssetReaderError::Io(Arc::new(error)))?,
        );
        self.worlds
            .lock()
            .insert(scene.to_owned(), Arc::clone(&world));
        Ok(world)
    }

    /// The archive at `path`, made from the checkout, if `path` names one: a scene's world
    /// index or one of its cells, or the archive of one entity, material, scene or character
    /// file.
    pub fn archive(&self, path: &str) -> Option<Result<Vec<u8>, AssetReaderError>> {
        let io = |error: std::io::Error| AssetReaderError::Io(Arc::new(error));
        if let Some(scene) = path
            .strip_prefix("scenes/")
            .and_then(|scene| scene.strip_suffix(".world.rkyv"))
        {
            return Some(self.world(scene).map(|world| world.world.clone()));
        }
        if let Some((scene, cell)) = path
            .strip_prefix("scenes/")
            .and_then(|rest| rest.strip_suffix(".cell.rkyv"))
            .and_then(|rest| rest.rsplit_once(".cells/"))
        {
            return Some(self.world(scene).and_then(|world| {
                parse_cell(cell)
                    .and_then(|cell| world.cells.get(&cell).cloned())
                    .ok_or_else(|| AssetReaderError::NotFound(path.into()))
            }));
        }
        let raw = ARCHIVED_SUFFIXES
            .iter()
            .find_map(|(raw, archived)| Some(format!("{}{raw}", path.strip_suffix(archived)?)))?;
        Some(
            std::fs::read(self.project.join(&raw))
                .map_err(io)
                .and_then(|json| {
                    archive_raw(&raw, &json)
                        .ok_or_else(|| {
                            io(std::io::Error::other(format!("no archive plays {raw}")))
                        })?
                        .map_err(|error| io(std::io::Error::other(error)))
                }),
        )
    }
}

impl AssetReader for CheckoutArchives {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        let text = path.to_string_lossy().replace('\\', "/");
        if let Some(archive) = self.archive(&text) {
            return archive.map(VecReader::new);
        }
        let mut reader = self.converted.read(path).await?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| AssetReaderError::Io(Arc::new(error)))?;
        Ok(VecReader::new(bytes))
    }

    // Converted files carry no `.meta` files: their settings were applied when they were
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
