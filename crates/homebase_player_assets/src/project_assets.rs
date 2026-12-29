//! A project's files as Bevy assets, so the same scene loads from a folder on disk or, in the
//! browser, from Homebase over HTTP: scenes' world indices and cells, the archives of materials
//! and characters, converted meshes, and the sky.
//!
//! Scenes, entities, materials and characters play from the rkyv archives the converters make of
//! their JSON (`homebase_project::archive`). Each is checked and read out once, as it loads, off
//! the main thread; no JSON is parsed while playing.

use alloc::vec::Vec;

use bevy::asset::io::Reader;
use bevy::asset::{Asset, AssetApp as _, AssetLoader, Handle, LoadContext};
use bevy::image::Image;
use bevy::prelude::{App, Plugin};
use bevy::reflect::TypePath;
use homebase_project::{
    Cell, CharacterFile, MaterialFile, ReadArchiveError, WorldIndex, read_archive, read_cell,
    read_world,
};

use crate::converted_mesh::{ConvertedMesh, ConvertedMeshLoader};
use crate::sky::cubemap_from_equirect;

/// Pixels on a side of the sky's cubemap.
const SKY_FACE: u32 = 1024;

/// `scenes/<scene>.world.rkyv`: a scene's settings and its cells.
#[derive(Asset, TypePath, Debug, Clone)]
pub struct WorldAsset(pub WorldIndex);

/// `scenes/<scene>.cells/<x>_<z>.cell.rkyv`: a cell's asset table and entities.
#[derive(Asset, TypePath, Debug, Clone)]
pub struct CellAsset(pub Cell);

/// `materials/<name>.material.rkyv`: one material.
#[derive(Asset, TypePath, Debug)]
pub struct MaterialAsset(pub MaterialFile);

/// `characters/<name>.character.rkyv`: a character's mesh and clips.
#[derive(Asset, TypePath, Debug)]
pub struct CharacterAsset(pub CharacterFile);

/// A scene's sky, resampled into a cubemap. Its own asset type, so it never competes with an
/// image loader that also reads `.hdr`.
#[derive(Asset, TypePath, Debug)]
pub struct Sky(pub Handle<Image>);

/// Registers the loaders of a project's files.
pub struct ProjectAssetsPlugin;

impl Plugin for ProjectAssetsPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<WorldAsset>()
            .init_asset::<CellAsset>()
            .init_asset::<MaterialAsset>()
            .init_asset::<CharacterAsset>()
            .init_asset::<Sky>()
            .init_asset::<ConvertedMesh>()
            .register_asset_loader(ArchiveLoader::<WorldAsset>::default())
            .register_asset_loader(ArchiveLoader::<CellAsset>::default())
            .register_asset_loader(ArchiveLoader::<MaterialAsset>::default())
            .register_asset_loader(ArchiveLoader::<CharacterAsset>::default())
            .register_asset_loader(SkyLoader)
            .register_asset_loader(ConvertedMeshLoader);
    }
}

/// An asset read from one of the project's archives.
pub trait ArchiveAsset: Asset + Sized {
    /// What the archive's name ends with.
    const EXTENSIONS: &'static [&'static str];

    /// Checks the archive and reads it out.
    ///
    /// # Errors
    ///
    /// It is not this kind of archive, another version wrote it, or it is damaged.
    fn read(bytes: &[u8]) -> Result<Self, ReadArchiveError>;
}

impl ArchiveAsset for WorldAsset {
    const EXTENSIONS: &'static [&'static str] = &["world.rkyv"];

    fn read(bytes: &[u8]) -> Result<Self, ReadArchiveError> {
        read_world(bytes).map(Self)
    }
}

impl ArchiveAsset for CellAsset {
    const EXTENSIONS: &'static [&'static str] = &["cell.rkyv"];

    fn read(bytes: &[u8]) -> Result<Self, ReadArchiveError> {
        read_cell(bytes).map(Self)
    }
}

impl ArchiveAsset for MaterialAsset {
    const EXTENSIONS: &'static [&'static str] = &["material.rkyv"];

    fn read(bytes: &[u8]) -> Result<Self, ReadArchiveError> {
        read_archive(bytes).map(Self)
    }
}

impl ArchiveAsset for CharacterAsset {
    const EXTENSIONS: &'static [&'static str] = &["character.rkyv"];

    fn read(bytes: &[u8]) -> Result<Self, ReadArchiveError> {
        read_archive(bytes).map(Self)
    }
}

/// Reads one of the project's archives.
#[derive(TypePath)]
pub struct ArchiveLoader<T>(core::marker::PhantomData<fn() -> T>);

impl<T> Default for ArchiveLoader<T> {
    fn default() -> Self {
        Self(core::marker::PhantomData)
    }
}

/// Why a project file could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ProjectFileError {
    #[error("could not read the file")]
    Read(#[from] std::io::Error),
    #[error("{0}")]
    Archive(#[from] ReadArchiveError),
    #[error("not a Radiance HDR: {0}")]
    Sky(#[from] image::ImageError),
}

impl<T: ArchiveAsset> AssetLoader for ArchiveLoader<T> {
    type Asset = T;
    type Settings = ();
    type Error = ProjectFileError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        _load_context: &mut LoadContext<'_>,
    ) -> Result<T, ProjectFileError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        Ok(T::read(&bytes)?)
    }

    fn extensions(&self) -> &[&str] {
        T::EXTENSIONS
    }
}

/// The scene's sky: an equirectangular HDR, resampled into the cubemap the skybox and the
/// environment light take.
#[derive(TypePath)]
struct SkyLoader;

impl AssetLoader for SkyLoader {
    type Asset = Sky;
    type Settings = ();
    type Error = ProjectFileError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<Sky, ProjectFileError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let cubemap = cubemap_from_equirect(&bytes, SKY_FACE)?;
        Ok(Sky(load_context.add_labeled_asset("cubemap", cubemap)))
    }

    fn extensions(&self) -> &[&str] {
        &["hdr"]
    }
}
