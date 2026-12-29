//! A Homebase project's files. People, agents and Lore read and diff them as JSON
//! ([`files`], [`scene_entities`]); the player plays the rkyv archives converted from them
//! ([`archive`], [`world`]), and parses no JSON while playing.

extern crate alloc;

pub mod archive;
pub mod files;
pub mod gltf;
pub mod overlay;
pub mod scene_entities;
pub mod world;

pub use archive::{
    ARCHIVED_SUFFIXES, ArchiveFile, ReadArchiveError, SCHEMA_VERSION, WriteArchiveError,
    archive_json, archive_raw, read_archive, write_archive,
};
pub use files::{
    AssetRef, CameraComponent, CameraPath, CharacterComponent, CharacterFile, ClipEntry,
    EntityFile, EntityOverride, IrradianceVolumeComponent, LightComponent, MaterialFile, Overrides,
    PathComponent, PathPoint, ReflectionProbeComponent, SceneFile, list_folder,
};
pub use scene_entities::{
    ENTITY_SUFFIX, SceneEntities, SceneEntity, SceneProblem, entity_file, entity_files,
};
pub use world::{
    AssetIndex, AssetKind, Cell, CellCoord, CellTable, CheckoutWorld, Partition, WorldIndex,
    cell_path, read_cell, read_cell_table, read_world, world_from_folder, world_path, write_cell,
};
