//! Meshes ordered and compressed for the GPU and the wire, and cut into meshlets (feature
//! `meshlet`, which builds Bevy's renderer).

#[cfg(feature = "meshlet")]
extern crate alloc;

mod mesh;
#[cfg(feature = "meshlet")]
mod meshlet;

pub use mesh::{CompressMesh, CompressedMesh, compress_glb};
#[cfg(feature = "meshlet")]
pub use meshlet::{
    MESHLETS_MAGIC, MeshletMeshes, MeshletOutcome, MeshletPrimitive, MeshletTiming, split_meshlets,
};
