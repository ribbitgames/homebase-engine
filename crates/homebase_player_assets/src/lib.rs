//! The player's own asset types: converted meshes, the sky, and a project's scene, material and
//! character files.

extern crate alloc;

mod converted_mesh;
mod project_assets;
mod scene_statistics;
mod sky;

pub use converted_mesh::{
    ConvertedMesh, ConvertedMeshError, ConvertedMeshLoader, ConvertedPrimitive, build_mesh,
};
pub use project_assets::{
    CellAsset, CharacterAsset, MaterialAsset, ProjectAssetsPlugin, ProjectFileError, Sky,
    WorldAsset,
};
pub use scene_statistics::SceneStatistics;
pub use sky::cubemap_from_equirect;
