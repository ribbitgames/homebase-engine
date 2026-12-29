use alloc::sync::Arc;
use core::panic::AssertUnwindSafe;
use core::time::Duration;
use std::panic;
use std::time::Instant;

use anyhow::{Context as _, ensure};
use bevy::asset::saver::{AssetSaver as _, SavedAsset};
use bevy::asset::{AssetPath, RenderAssetUsages};
use bevy::mesh::{Indices, Mesh, PrimitiveTopology};
use bevy::pbr::experimental::meshlet::{
    MESHLET_DEFAULT_VERTEX_POSITION_QUANTIZATION_FACTOR, MESHLET_MESH_ASSET_VERSION, MeshletMesh,
    MeshletMeshSaver,
};
use bevy::tasks::{AsyncComputeTaskPool, TaskPoolBuilder, block_on};
use bytes::{Buf as _, BufMut as _, Bytes, BytesMut};
use futures_util::future::BoxFuture;
use homebase_converters_engine::{Context, Rule, TaskId};
use parking_lot::Mutex;

/// The first bytes of [`MeshletMeshes`]' output.
pub const MESHLETS_MAGIC: &[u8; 8] = b"HBMLET1\0";

/// Turns a GLB into one Bevy [`MeshletMesh`] per primitive, for Bevy's virtual geometry.
///
/// Its output is `MESHLETS_MAGIC`, a little-endian `u32` count, then per primitive its glTF mesh
/// and primitive index (`u32` each), a kind byte and a `u64` length: kind 1 is a
/// `.meshlet_mesh` file as Bevy's own loader reads it, kind 0 the reason the primitive has none.
/// [`split_meshlets`] reads it back. One output per GLB keeps one trace per raw file; the
/// player looks a primitive up by the label Bevy's glTF loader gives it.
///
/// A primitive that Bevy's builder rejects or panics on is kept as a reason, not a failure of
/// the whole file: the player draws it as a normal mesh, as it does every primitive whose
/// material meshlets cannot draw.
#[derive(Default)]
pub struct MeshletMeshes {
    timings: Option<Arc<Mutex<Vec<MeshletTiming>>>>,
}

/// How long one GLB took to convert, measured inside its compute slot.
#[derive(Clone, Debug)]
pub struct MeshletTiming {
    pub path: Arc<str>,
    pub compute: Duration,
    pub triangles: usize,
}

/// One primitive of [`MeshletMeshes`]' output.
#[derive(Clone, Debug)]
pub struct MeshletPrimitive {
    pub mesh: u32,
    pub primitive: u32,
    pub outcome: MeshletOutcome,
}

#[derive(Clone, Debug)]
pub enum MeshletOutcome {
    /// A `.meshlet_mesh` file.
    Converted(Bytes),
    /// Why the primitive has no meshlet mesh.
    Skipped(String),
}

impl MeshletMeshes {
    pub const NAME: &str = "mesh.meshlets";
    /// Part of the version, so a Bevy whose format changed converts every mesh again.
    const RULE_VERSION: u64 = 1;

    /// The step converting `input`: an asset's GUID, or a file's path.
    pub fn task(input: &str) -> TaskId {
        TaskId::new(Self::NAME, input)
    }

    /// Records how long each GLB it runs on takes.
    pub const fn timed(timings: Arc<Mutex<Vec<MeshletTiming>>>) -> Self {
        Self {
            timings: Some(timings),
        }
    }
}

impl Rule for MeshletMeshes {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn version(&self) -> u64 {
        Self::RULE_VERSION * 1_000 + MESHLET_MESH_ASSET_VERSION
    }

    fn run<'a>(
        &'a self,
        context: &'a Context,
        argument: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Bytes>> {
        Box::pin(async move {
            let glb = context.read_input(argument).await?;
            let path: Arc<str> = Arc::from(argument);
            let timings = self.timings.clone();
            context
                .compute(move || {
                    let started = Instant::now();
                    let converted = convert(&glb)?;
                    if let Some(timings) = timings {
                        timings.lock().push(MeshletTiming {
                            path,
                            compute: started.elapsed(),
                            triangles: converted.triangles,
                        });
                    }
                    Ok(converted.bytes)
                })
                .await?
        })
    }
}

struct Converted {
    bytes: Bytes,
    triangles: usize,
}

fn convert(glb: &[u8]) -> anyhow::Result<Converted> {
    // Bevy's builder simplifies groups on this pool. One thread: a step holds one CPU slot, and
    // the build runs as many steps at once as it has slots.
    AsyncComputeTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(1).build());
    let document = gltf::Gltf::from_slice(glb).context("not a glTF binary")?;
    let blob = document.blob.as_deref();
    let mut primitives = Vec::new();
    let mut triangles = 0;
    for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            let outcome = match primitive_mesh(&primitive, blob) {
                Ok(converted) => {
                    triangles += converted.indices().map_or(0, |indices| indices.len() / 3);
                    meshlet_bytes(&converted)
                }
                Err(error) => MeshletOutcome::Skipped(format!("{error:#}")),
            };
            primitives.push(MeshletPrimitive {
                mesh: u32::try_from(mesh.index())?,
                primitive: u32::try_from(primitive.index())?,
                outcome,
            });
        }
    }
    Ok(Converted {
        bytes: join_meshlets(&primitives)?,
        triangles,
    })
}

/// The primitive as the mesh Bevy's builder takes: positions, normals and first UVs, indexed.
fn primitive_mesh(primitive: &gltf::Primitive<'_>, blob: Option<&[u8]>) -> anyhow::Result<Mesh> {
    ensure!(
        primitive.mode() == gltf::mesh::Mode::Triangles,
        "not a triangle list"
    );
    let reader = primitive.reader(|buffer| match buffer.source() {
        gltf::buffer::Source::Bin => blob,
        gltf::buffer::Source::Uri(_) => None,
    });
    let positions: Vec<[f32; 3]> = reader.read_positions().context("no positions")?.collect();
    let normals: Vec<[f32; 3]> = reader.read_normals().context("no normals")?.collect();
    let uvs: Vec<[f32; 2]> = reader.read_tex_coords(0).map_or_else(
        || vec![[0.0; 2]; positions.len()],
        |uvs| uvs.into_f32().collect(),
    );
    let indices: Vec<u32> = match reader.read_indices() {
        Some(indices) => indices.into_u32().collect(),
        None => (0..u32::try_from(positions.len())?).collect(),
    };
    ensure!(!indices.is_empty(), "no triangles");
    Ok(Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices)))
}

fn meshlet_bytes(mesh: &Mesh) -> MeshletOutcome {
    let built = panic::catch_unwind(AssertUnwindSafe(|| {
        MeshletMesh::from_mesh(mesh, MESHLET_DEFAULT_VERTEX_POSITION_QUANTIZATION_FACTOR)
    }));
    let meshlet = match built {
        Ok(Ok(meshlet)) => meshlet,
        Ok(Err(error)) => return MeshletOutcome::Skipped(error.to_string()),
        Err(_) => return MeshletOutcome::Skipped("Bevy's meshlet builder panicked".to_owned()),
    };
    let mut bytes = Vec::new();
    let saved = block_on(MeshletMeshSaver.save(
        &mut bytes,
        SavedAsset::from_asset(&meshlet),
        &(),
        AssetPath::from("primitive.meshlet_mesh"),
    ));
    match saved {
        Ok(()) => MeshletOutcome::Converted(Bytes::from(bytes)),
        Err(error) => MeshletOutcome::Skipped(error.to_string()),
    }
}

fn join_meshlets(primitives: &[MeshletPrimitive]) -> anyhow::Result<Bytes> {
    let mut output = BytesMut::new();
    output.put_slice(MESHLETS_MAGIC);
    output.put_u32_le(u32::try_from(primitives.len())?);
    for primitive in primitives {
        output.put_u32_le(primitive.mesh);
        output.put_u32_le(primitive.primitive);
        let (kind, payload) = match &primitive.outcome {
            MeshletOutcome::Converted(bytes) => (1, bytes.as_ref()),
            MeshletOutcome::Skipped(reason) => (0, reason.as_bytes()),
        };
        output.put_u8(kind);
        output.put_u64_le(payload.len() as u64);
        output.put_slice(payload);
    }
    Ok(output.freeze())
}

/// Reads [`MeshletMeshes`]' output back into its primitives.
///
/// # Errors
///
/// The bytes are not that output, or are cut short.
pub fn split_meshlets(mut bytes: Bytes) -> anyhow::Result<Vec<MeshletPrimitive>> {
    ensure!(bytes.starts_with(MESHLETS_MAGIC), "not a meshlet set");
    bytes.advance(MESHLETS_MAGIC.len());
    ensure!(bytes.remaining() >= 4, "a short meshlet set");
    let count = bytes.get_u32_le();
    // Each primitive takes 17 bytes at least, whatever the count says.
    let mut primitives = Vec::with_capacity((count as usize).min(bytes.remaining() / 17));
    for _ in 0..count {
        ensure!(bytes.remaining() >= 17, "a short meshlet set");
        let mesh = bytes.get_u32_le();
        let primitive = bytes.get_u32_le();
        let kind = bytes.get_u8();
        let length = usize::try_from(bytes.get_u64_le())?;
        ensure!(bytes.remaining() >= length, "a short meshlet set");
        let payload = bytes.split_to(length);
        let outcome = if kind == 1 {
            MeshletOutcome::Converted(payload)
        } else {
            MeshletOutcome::Skipped(String::from_utf8_lossy(&payload).into_owned())
        };
        primitives.push(MeshletPrimitive {
            mesh,
            primitive,
            outcome,
        });
    }
    Ok(primitives)
}
