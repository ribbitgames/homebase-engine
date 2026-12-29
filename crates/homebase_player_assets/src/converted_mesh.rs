//! Loads the `mesh.compress` converter's `.mesh` files: one Bevy [`Mesh`] per primitive, with
//! Bevy's compressed vertex attributes, so the GPU holds half the bytes of the GLB's floats.
//!
//! The streams are undone with [`homebase_content_meshes::meshopt_decoder`], in Rust, so the browser
//! reads them too. Bevy offers no way to hand it attributes already compressed, so each primitive
//! goes through 32-bit floats for an instant and Bevy's `Mesh::compress_*` quantizes them again,
//! to the same values the converter stored. The meshes keep no copy in RAM.

use alloc::string::String;
use alloc::vec::Vec;

use bevy::asset::io::Reader;
use bevy::asset::{Asset, AssetLoader, Handle, LoadContext, RenderAssetUsages};
use bevy::math::{Vec2, Vec3};
use bevy::mesh::{
    Indices, Mesh, MeshAttributeCompressionError, PrimitiveTopology, octahedral_decode_signed,
    octahedral_decode_tangent,
};
use bevy::reflect::TypePath;
use homebase_content_meshes::mesh_file::{MeshFile, MeshFileError, MeshPrimitive};
use homebase_content_meshes::meshopt_decoder::{
    MeshoptDecodeError, decode_index_buffer, decode_vertex_buffer,
};

/// A converted GLB: its primitives, each a mesh and the name of its material.
#[derive(Asset, TypePath, Debug)]
pub struct ConvertedMesh {
    pub primitives: Vec<ConvertedPrimitive>,
}

/// One primitive of a [`ConvertedMesh`], labelled as Bevy's glTF loader labels it,
/// `Mesh<m>/Primitive<p>`.
#[derive(Debug, Clone)]
pub struct ConvertedPrimitive {
    pub mesh: Handle<Mesh>,
    /// Names `materials/<name>.material.json`.
    pub material: Option<String>,
}

/// Reads `.mesh` files.
#[derive(TypePath, Default)]
pub struct ConvertedMeshLoader;

/// Why a converted mesh could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConvertedMeshError {
    #[error("could not read the converted mesh")]
    Read(#[from] std::io::Error),
    #[error("not a converted mesh: {0}")]
    File(#[from] MeshFileError),
    #[error("a stream of the converted mesh is corrupt: {0}")]
    Stream(#[from] MeshoptDecodeError),
    #[error("Bevy could not compress a primitive: {0}")]
    Compress(#[from] MeshAttributeCompressionError),
}

impl AssetLoader for ConvertedMeshLoader {
    type Asset = ConvertedMesh;
    type Settings = ();
    type Error = ConvertedMeshError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<ConvertedMesh, ConvertedMeshError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let file = MeshFile::read(&bytes)?;
        let mut primitives = Vec::with_capacity(file.primitives.len());
        for primitive in &file.primitives {
            if primitive.vertex_count == 0 || primitive.index_count == 0 {
                continue;
            }
            let mesh = build_mesh(primitive)?;
            let label = format!("Mesh{}/Primitive{}", primitive.mesh, primitive.primitive);
            primitives.push(ConvertedPrimitive {
                mesh: load_context.add_labeled_asset(label, mesh),
                material: primitive.material.map(String::from),
            });
        }
        Ok(ConvertedMesh { primitives })
    }

    fn extensions(&self) -> &[&str] {
        &["mesh"]
    }
}

/// A primitive as a Bevy mesh with compressed attributes, uploaded and then dropped from RAM.
///
/// # Errors
///
/// A stream does not decode to the primitive's counts.
pub fn build_mesh(primitive: &MeshPrimitive<'_>) -> Result<Mesh, ConvertedMeshError> {
    let count = primitive.vertex_count as usize;
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );

    let low = Vec3::from_array(primitive.bounds_min);
    let high = Vec3::from_array(primitive.bounds_max);
    let (centre, half) = ((low + high) * 0.5, (high - low) * 0.5);
    let positions: Vec<[f32; 3]> = decode_vertex_buffer(count, 8, primitive.positions)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|vertex| {
            let [x, y, z] = [0, 2, 4].map(|at| snorm16(vertex, at));
            (centre + Vec3::new(x, y, z) * half).to_array()
        })
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.compress_positions()?;

    if !primitive.normals.is_empty() {
        let normals: Vec<[f32; 3]> = decode_vertex_buffer(count, 4, primitive.normals)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|vertex| {
                octahedral_decode_signed(Vec2::new(snorm16(vertex, 0), snorm16(vertex, 2)))
                    .to_array()
            })
            .collect();
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
        mesh.compress_normals()?;
    }
    if !primitive.uv0.is_empty() {
        let low = Vec2::from_array(primitive.uv_min);
        let range = Vec2::from_array(primitive.uv_max) - low;
        let uvs: Vec<[f32; 2]> = decode_vertex_buffer(count, 4, primitive.uv0)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|vertex| {
                (low + Vec2::new(unorm16(vertex, 0), unorm16(vertex, 2)) * range).to_array()
            })
            .collect();
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
        mesh.compress_uv0()?;
    }
    if !primitive.tangents.is_empty() {
        let tangents: Vec<[f32; 4]> = decode_vertex_buffer(count, 4, primitive.tangents)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|vertex| {
                let (direction, handedness) =
                    octahedral_decode_tangent(Vec2::new(snorm16(vertex, 0), snorm16(vertex, 2)));
                direction.extend(handedness).to_array()
            })
            .collect();
        mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, tangents);
        mesh.compress_tangents()?;
    }

    let indices = decode_index_buffer(primitive.index_count as usize, primitive.indices)?;
    mesh.insert_indices(if u16::try_from(count).is_ok() {
        Indices::U16(
            indices
                .into_iter()
                .map(|index| u16::try_from(index).unwrap_or_default())
                .collect(),
        )
    } else {
        Indices::U32(indices)
    });
    Ok(mesh)
}

/// The two bytes at `at` of a vertex.
fn word(vertex: &[u8], at: usize) -> [u8; 2] {
    vertex
        .get(at..at + 2)
        .and_then(|bytes| bytes.try_into().ok())
        .unwrap_or_default()
}

/// The `Snorm16` at byte `at` of a vertex, in [-1, 1].
fn snorm16(vertex: &[u8], at: usize) -> f32 {
    let value = i16::from_le_bytes(word(vertex, at));
    (f32::from(value) / f32::from(i16::MAX)).max(-1.0)
}

/// The `Unorm16` at byte `at` of a vertex, in [0, 1].
fn unorm16(vertex: &[u8], at: usize) -> f32 {
    f32::from(u16::from_le_bytes(word(vertex, at))) / f32::from(u16::MAX)
}

#[cfg(test)]
mod tests {
    use bevy::math::Vec3;
    use bevy::mesh::{Indices, Mesh, VertexAttributeValues, octahedral_encode_signed};
    use homebase_content_meshes::mesh_file::MeshPrimitive;

    use super::build_mesh;

    #[test]
    fn bevy_compresses_a_converted_primitive_to_the_values_stored() {
        // A fan of 300 vertices: Bevy's compressed meshes are what the file stores.
        let positions: Vec<[i16; 4]> = (0..300_i16)
            .map(|i| [i * 100 - 15_000, (i * 37) % 32767 - 16_000, -i * 50, 0])
            .chain([[-32767, -32767, -32767, 0], [32767, 32767, 32767, 0]])
            .collect();
        let count = positions.len();
        let normals: Vec<[i16; 2]> = (0..count)
            .map(|i| {
                let angle = i as f32 * 0.1;
                let encoded =
                    octahedral_encode_signed(Vec3::new(angle.cos(), 0.5, angle.sin()).normalize());
                [encoded.x, encoded.y].map(|value| (value * 32767.0).round() as i16)
            })
            .collect();
        let uvs: Vec<[u16; 2]> = (0..300_u16)
            .map(|i| [i * 200, 65535 - i * 100])
            .chain([[0, 0], [65535, 65535]])
            .collect();
        let indices: Vec<u32> = (1..count as u32 - 1).flat_map(|i| [0, i, i + 1]).collect();
        let encoded = [
            meshopt::encode_vertex_buffer(&positions).unwrap(),
            meshopt::encode_vertex_buffer(&normals).unwrap(),
            meshopt::encode_vertex_buffer(&uvs).unwrap(),
            meshopt::encode_index_buffer(&indices, count).unwrap(),
        ];
        let primitive = MeshPrimitive {
            vertex_count: count as u32,
            index_count: indices.len() as u32,
            bounds_min: [-3.0, 0.0, 10.0],
            bounds_max: [5.0, 0.25, 70.0],
            uv_min: [-2.0, 0.0],
            uv_max: [6.0, 1.0],
            positions: &encoded[0],
            normals: &encoded[1],
            uv0: &encoded[2],
            indices: &encoded[3],
            ..MeshPrimitive::default()
        };
        let mesh = build_mesh(&primitive).unwrap();
        let Some(VertexAttributeValues::Snorm16x4(stored)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("compressed positions");
        };
        assert_eq!(stored, &positions);
        let Some(VertexAttributeValues::Snorm16x2(stored)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            panic!("compressed normals");
        };
        let off: Vec<i32> = stored
            .iter()
            .zip(&normals)
            .flat_map(|(a, b)| {
                [
                    i32::from(a[0]) - i32::from(b[0]),
                    i32::from(a[1]) - i32::from(b[1]),
                ]
            })
            .filter(|difference| difference.abs() > 1)
            .collect();
        assert!(off.is_empty(), "normals within one step: {off:?}");
        let Some(VertexAttributeValues::Unorm16x2(stored)) = mesh.attribute(Mesh::ATTRIBUTE_UV_0)
        else {
            panic!("compressed UVs");
        };
        assert_eq!(stored, &uvs);
        let aabb = mesh.final_aabb.unwrap();
        assert!(
            (Vec3::from(aabb.min) - Vec3::new(-3.0, 0.0, 10.0)).length() < 1e-5,
            "the bounds the file gives"
        );
        let Some(Indices::U16(stored)) = mesh.indices() else {
            panic!("16-bit indices");
        };

        assert_eq!(stored.len(), indices.len());
        // Extracting a mesh that keeps no copy in RAM keeps the bounds the GPU decodes positions
        // with (our patched bevy_mesh fixes this).
        let mut mesh = mesh;
        let _gpu = mesh.take_gpu_data().unwrap();
        assert_eq!(mesh.final_aabb, Some(aabb), "the bounds survive extraction");
    }
}
