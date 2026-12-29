//! How far a scene has come, for what waits on it: streaming, the reports, a rehearsal.

use bevy::asset::UntypedHandle;
use bevy::ecs::resource::Resource;

/// Counts of what the scene spawned.
#[derive(Resource, Default, Debug)]
pub struct SceneStatistics {
    /// Entities spawned.
    pub entities: usize,
    /// Entities placing a mesh.
    pub mesh_entities: usize,
    /// Scenes placed inside another scene, as prefabs.
    pub embedded_scenes: usize,
    /// Entities a prefab copy changes.
    pub overridden: usize,
    /// Embeddings refused because the scene would contain itself.
    pub refused_cycles: usize,
    /// Distinct mesh files.
    pub mesh_files: usize,
    /// Distinct materials.
    pub materials: usize,
    /// Materials whose file has been read, or failed to.
    pub materials_ready: usize,
    /// Entities whose mesh has been given its primitives, or failed to load.
    pub meshes_ready: usize,
    /// Every texture the materials asked for.
    pub textures: Vec<UntypedHandle>,
}

impl SceneStatistics {
    /// Whether every entity is placed with its mesh and materials. Textures may still be arriving.
    pub const fn placed(&self) -> bool {
        self.entities > 0
            && self.meshes_ready == self.mesh_entities
            && self.materials_ready == self.materials
    }
}
