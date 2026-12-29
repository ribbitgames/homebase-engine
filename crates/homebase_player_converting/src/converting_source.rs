//! The `converted://` source beside a checkout, for the native player: what the converters made
//! for the project, converted on demand.
//!
//! A mesh, `meshes/a.mesh`, is the `mesh.compress` rule applied to the checkout's `meshes/a.glb`,
//! found by its deep key in `<project>.converted/store`, as `convert` keeps its meshlets there: the
//! first play converts each mesh once, in a few milliseconds, and later plays read it back. An
//! edited GLB has a new key and converts again. Scenes' world indices and cells and the archives
//! of materials and characters are made from the checkout's JSON ([`CheckoutArchives`]).
//! Everything else is read from `<project>.converted/` as it is: the baked probes, the compressed
//! clips.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::path::{Path, PathBuf};

use bevy::asset::io::file::FileAssetReader;
use bevy::asset::io::{
    AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader, VecReader,
};
use bevy::log::{info, warn};
use homebase_content::AssetGuid;
use homebase_converters_engine::{
    Build, CachedStore, FolderSource, FolderStore, Rules, worker_blob_budget,
};
use homebase_converters_meshes::CompressMesh;
use homebase_player_content::CheckoutArchives;
use homebase_player_content::converted_folder;

/// The `converted://` source of the project at `project`.
///
/// # Errors
///
/// The store in `<project>.converted/store` could not be read, or the converters' runtime
/// could not start.
pub fn converting_source(project: &Path) -> anyhow::Result<AssetSourceBuilder> {
    let folder = converted_folder(project);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_name("converter")
        .enable_all()
        .build()?;
    let source = Arc::new(FolderSource::new(
        project,
        Some(folder.join("store").join("hashes.json")),
    ));
    let rules = Rules::default().with(CompressMesh);
    let store = Arc::new(CachedStore::new(
        Arc::new(FolderStore::new(folder.join("store"))),
        &rules,
        worker_blob_budget(),
    ));
    let slots = std::thread::available_parallelism().map_or(4, usize::from);
    let converter = Arc::new(Converter {
        build: Build::new(source.clone(), store.clone(), rules, slots),
        source,
        store,
        runtime,
        in_flight: AtomicUsize::new(0),
        archives: CheckoutArchives::new(project, &folder),
        files: folder,
        project: project.to_path_buf(),
    });
    Ok(AssetSourceBuilder::new(move || {
        Box::new(ConvertingReader {
            converter: Arc::clone(&converter),
            files: FileAssetReader::new(&converter.files),
        })
    }))
}

struct Converter {
    build: Build,
    source: Arc<FolderSource>,
    store: Arc<CachedStore<FolderStore>>,
    runtime: tokio::runtime::Runtime,
    /// Meshes being converted or looked up; the store is written back when none is left.
    in_flight: AtomicUsize,
    /// Worlds, cells and the other archives, made from the checkout's JSON.
    archives: CheckoutArchives,
    files: PathBuf,
    project: PathBuf,
}

struct ConvertingReader {
    converter: Arc<Converter>,
    files: FileAssetReader,
}

impl Converter {
    /// The converted mesh for the checkout's GLB `raw`, converted if the store lacks it.
    async fn mesh(self: Arc<Self>, raw: String) -> anyhow::Result<Vec<u8>> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let converter = Arc::clone(&self);
        let converted = self
            .runtime
            .spawn(async move {
                // The mesh is asked for by GUID, so moving its file converts nothing.
                let input = AssetGuid::of_path(&raw).map_or(raw, |guid| guid.to_string());
                let task = CompressMesh::task(&input);
                let result = async {
                    let resolved = converter.build.resolve(task.clone()).await?;
                    anyhow::Ok(converter.build.fetch(&task, resolved).await?)
                }
                .await;
                if converter.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
                    converter.write_back().await;
                }
                result
            })
            .await??;
        Ok(converted.to_vec())
    }

    async fn write_back(&self) {
        match self.store.flush().await {
            Ok(flushed) if flushed.blobs > 0 => info!(
                "converted {} meshes into {}",
                flushed.blobs,
                self.files.join("store").display()
            ),
            Ok(_) => {}
            Err(error) => warn!("could not keep the converted meshes: {error:#}"),
        }
        if let Err(error) = self.source.save() {
            warn!("could not keep the checkout's hashes: {error:#}");
        }
    }
}

impl AssetReader for ConvertingReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<Box<dyn Reader + 'a>, AssetReaderError> {
        let text = path.to_string_lossy().replace('\\', "/");
        if let Some(archive) = self.converter.archives.archive(&text) {
            return Ok(Box::new(VecReader::new(archive?)));
        }
        if let Some(stem) = text.strip_suffix(".mesh") {
            let raw = format!("{stem}.glb");
            if self.converter.project.join(&raw).is_file() {
                let bytes = Arc::clone(&self.converter)
                    .mesh(raw)
                    .await
                    .map_err(|error| {
                        AssetReaderError::Io(Arc::new(std::io::Error::other(format!("{error:#}"))))
                    })?;
                return Ok(Box::new(VecReader::new(bytes)));
            }
        }
        let reader: Box<dyn Reader + 'a> = Box::new(self.files.read(path).await?);
        Ok(reader)
    }

    async fn read_meta<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<dyn Reader + 'a>, AssetReaderError> {
        let reader: Box<dyn Reader + 'a> = Box::new(self.files.read_meta(path).await?);
        Ok(reader)
    }

    async fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<PathStream>, AssetReaderError> {
        self.files.read_directory(path).await
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        self.files.is_directory(path).await
    }
}
