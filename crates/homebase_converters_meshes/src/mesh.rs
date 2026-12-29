use anyhow::{Context as _, bail, ensure};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use gltf::mesh::Mode;
use homebase_content_meshes::mesh_file::{MeshFile, MeshPrimitive};
use homebase_converters_engine::{Context, Rule, TaskId};

/// How much the overdraw pass may cost the vertex cache: meshopt's recommended 5 %.
const OVERDRAW_THRESHOLD: f32 = 1.05;

/// Converts a GLB into the [`MeshFile`] the player loads: quantized as Bevy's compressed meshes
/// are on the GPU, ordered for the GPU's caches, and compressed with meshoptimizer's codecs.
///
/// Each triangle list is ordered for the post-transform vertex cache, then for overdraw, and its
/// vertices are put in the order the triangles first use them; a vertex no triangle uses is
/// dropped. Positions, normals, UV0 and tangents are kept; skins and morph targets are refused,
/// so a skinned character stays a GLB until it has a converter of its own.
pub struct CompressMesh;

impl CompressMesh {
    pub const NAME: &'static str = "mesh.compress";

    /// The step converting `input`: an asset's GUID, or a file's path.
    pub fn task(input: &str) -> TaskId {
        TaskId::new(Self::NAME, input)
    }
}

impl Rule for CompressMesh {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn version(&self) -> u64 {
        1
    }

    fn run<'a>(
        &'a self,
        context: &'a Context,
        argument: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Bytes>> {
        Box::pin(async move {
            let raw = context.read_input(argument).await?;
            context
                .compute(move || compress_glb(&raw).map(|compressed| Bytes::from(compressed.file)))
                .await?
        })
    }
}

/// A GLB converted, with what it holds.
pub struct CompressedMesh {
    /// The [`MeshFile`]'s bytes.
    pub file: Vec<u8>,
    pub primitives: usize,
    pub vertices: usize,
    pub triangles: usize,
    /// Bytes of vertices and indices the GPU holds for it, as the player uploads them, and as
    /// Bevy's glTF loader uploads the GLB (32-bit floats).
    pub gpu_bytes: usize,
    pub gpu_bytes_raw: usize,
}

/// The vertices of one primitive, in Bevy's compressed layout.
struct Quantized {
    positions: Vec<[i16; 4]>,
    normals: Option<Vec<[i16; 2]>>,
    uv0: Option<Vec<[u16; 2]>>,
    tangents: Option<Vec<[i16; 2]>>,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    uv_min: [f32; 2],
    uv_max: [f32; 2],
}

/// One primitive converted, owned until the file is written.
struct Encoded {
    mesh: u32,
    primitive: u32,
    material: Option<String>,
    vertex_count: u32,
    index_count: u32,
    quantized: Quantized,
    streams: [Vec<u8>; 5],
}

/// Converts every primitive of a GLB; see [`CompressMesh`].
///
/// # Errors
///
/// Fails when the bytes are not a GLB, or a primitive is not a triangle list with positions, or
/// is skinned or morphed.
pub fn compress_glb(raw: &[u8]) -> anyhow::Result<CompressedMesh> {
    let document = gltf::Gltf::from_slice(raw).context("not a glTF binary")?;
    let blob = document.blob.as_deref();
    let mut encoded = Vec::new();
    for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            let mut one = encode_primitive(&primitive, blob).with_context(|| {
                format!("mesh {} primitive {}", mesh.index(), primitive.index())
            })?;
            one.mesh = u32::try_from(mesh.index())?;
            one.primitive = u32::try_from(primitive.index())?;
            encoded.push(one);
        }
    }
    let (mut vertices, mut triangles, mut gpu_bytes, mut gpu_bytes_raw) = (0, 0, 0, 0);
    for one in &encoded {
        let vertex_count = one.vertex_count as usize;
        let index_count = one.index_count as usize;
        vertices += vertex_count;
        triangles += index_count / 3;
        let quantized = &one.quantized;
        // Bytes per vertex: compressed, then as 32-bit floats.
        let attributes = [
            (true, 8, 12),
            (quantized.normals.is_some(), 4, 12),
            (quantized.uv0.is_some(), 4, 8),
            (quantized.tangents.is_some(), 4, 16),
        ];
        for (present, compressed, float) in attributes {
            if present {
                gpu_bytes += compressed * vertex_count;
                gpu_bytes_raw += float * vertex_count;
            }
        }
        let index_size = if vertex_count <= 65_535 { 2 } else { 4 };
        gpu_bytes += index_size * index_count;
        gpu_bytes_raw += index_size * index_count;
    }
    let file = MeshFile {
        primitives: encoded.iter().map(Encoded::file_primitive).collect(),
    }
    .write();
    Ok(CompressedMesh {
        file,
        primitives: encoded.len(),
        vertices,
        triangles,
        gpu_bytes,
        gpu_bytes_raw,
    })
}

impl Encoded {
    fn file_primitive(&self) -> MeshPrimitive<'_> {
        let [positions, normals, uv0, tangents, indices] = &self.streams;
        MeshPrimitive {
            mesh: self.mesh,
            primitive: self.primitive,
            material: self.material.as_deref(),
            vertex_count: self.vertex_count,
            index_count: self.index_count,
            bounds_min: self.quantized.bounds_min,
            bounds_max: self.quantized.bounds_max,
            uv_min: self.quantized.uv_min,
            uv_max: self.quantized.uv_max,
            positions,
            normals,
            uv0,
            tangents,
            indices,
        }
    }
}

fn encode_primitive(
    primitive: &gltf::Primitive<'_>,
    blob: Option<&[u8]>,
) -> anyhow::Result<Encoded> {
    ensure!(
        primitive.mode() == Mode::Triangles,
        "a {:?} primitive; only triangle lists are converted",
        primitive.mode()
    );
    let reader = primitive.reader(|buffer| match buffer.source() {
        gltf::buffer::Source::Bin => blob,
        gltf::buffer::Source::Uri(_) => None,
    });
    if reader.read_joints(0).is_some() || reader.read_morph_targets().next().is_some() {
        bail!("skinned or morphed; such meshes are not converted yet");
    }
    let positions: Vec<[f32; 3]> = reader.read_positions().context("no positions")?.collect();
    let count = positions.len();
    let normals: Option<Vec<[f32; 3]>> = reader.read_normals().map(Iterator::collect);
    let uv0: Option<Vec<[f32; 2]>> = reader
        .read_tex_coords(0)
        .map(|read| read.into_f32().collect());
    let tangents: Option<Vec<[f32; 4]>> = reader.read_tangents().map(Iterator::collect);
    for (name, length) in [
        ("normals", normals.as_ref().map(Vec::len)),
        ("UVs", uv0.as_ref().map(Vec::len)),
        ("tangents", tangents.as_ref().map(Vec::len)),
    ] {
        if let Some(length) = length {
            ensure!(
                length == count,
                "{name} for {length} vertices, positions for {count}"
            );
        }
    }
    let indices: Vec<u32> = match reader.read_indices() {
        Some(read) => read.into_u32().collect(),
        None => (0..u32::try_from(count)?).collect(),
    };
    ensure!(
        indices.len().is_multiple_of(3) && indices.iter().all(|&index| (index as usize) < count),
        "indices that are not triangles over the vertices"
    );

    let mut ordered = meshopt::optimize_vertex_cache(&indices, count);
    meshopt::optimize_overdraw_in_place_decoder(&mut ordered, &positions, OVERDRAW_THRESHOLD);
    let (remap, used) = fetch_order(&ordered, count);
    let ordered: Vec<u32> = ordered
        .iter()
        .map(|&index| remap.get(index as usize).copied().unwrap_or_default())
        .collect();
    let positions = reorder(&positions, &remap, used);
    let normals = normals.map(|values| reorder(&values, &remap, used));
    let uv0 = uv0.map(|values| reorder(&values, &remap, used));
    let tangents = tangents.map(|values| reorder(&values, &remap, used));

    let quantized = quantize(
        &positions,
        normals.as_deref(),
        uv0.as_deref(),
        tangents.as_deref(),
    );
    let streams = [
        meshopt::encode_vertex_buffer(&quantized.positions)?,
        encode_optional(quantized.normals.as_deref())?,
        encode_optional(quantized.uv0.as_deref())?,
        encode_optional(quantized.tangents.as_deref())?,
        meshopt::encode_index_buffer(&ordered, used)?,
    ];
    Ok(Encoded {
        mesh: 0,
        primitive: 0,
        material: primitive.material().name().map(String::from),
        vertex_count: u32::try_from(used)?,
        index_count: u32::try_from(ordered.len())?,
        quantized,
        streams,
    })
}

fn encode_optional<T>(values: Option<&[T]>) -> anyhow::Result<Vec<u8>> {
    values.map_or_else(
        || Ok(Vec::new()),
        |values| Ok(meshopt::encode_vertex_buffer(values)?),
    )
}

/// Where each old vertex goes: in the order the triangles first use it. Returns the map, where
/// an unused vertex maps to `u32::MAX`, and how many vertices are used.
fn fetch_order(indices: &[u32], vertex_count: usize) -> (Vec<u32>, usize) {
    const UNSEEN: u32 = u32::MAX;
    let mut remap = vec![UNSEEN; vertex_count];
    let mut next = 0_u32;
    for &index in indices {
        if let Some(slot) = remap.get_mut(index as usize)
            && *slot == UNSEEN
        {
            *slot = next;
            next += 1;
        }
    }
    (remap, next as usize)
}

/// The used vertices in their new order.
fn reorder<T: Copy + Default>(values: &[T], remap: &[u32], used: usize) -> Vec<T> {
    let mut reordered = vec![T::default(); used];
    for (&value, &target) in values.iter().zip(remap) {
        if let Some(slot) = reordered.get_mut(target as usize) {
            *slot = value;
        }
    }
    reordered
}

/// Quantizes as Bevy's `Mesh::compress_*` do, so the player's Bevy gets back the same values.
fn quantize(
    positions: &[[f32; 3]],
    normals: Option<&[[f32; 3]]>,
    uv0: Option<&[[f32; 2]]>,
    tangents: Option<&[[f32; 4]]>,
) -> Quantized {
    let (bounds_min, bounds_max) = bounds(positions);
    let positions = positions
        .iter()
        .map(|position| {
            let [x, y, z] = core::array::from_fn(|axis| {
                let low = bounds_min.get(axis).copied().unwrap_or_default();
                let high = bounds_max.get(axis).copied().unwrap_or_default();
                let half = (high - low) / 2.0;
                let value = position.get(axis).copied().unwrap_or_default();
                if half > 0.0 {
                    snorm16((value - f32::midpoint(low, high)) / half)
                } else {
                    0
                }
            });
            [x, y, z, 0]
        })
        .collect();
    let (uv_min, uv_max) = uv0.map_or(([0.0; 2], [0.0; 2]), bounds);
    let uv0 = uv0.map(|uvs| {
        uvs.iter()
            .map(|uv| {
                core::array::from_fn(|axis| {
                    let low = uv_min.get(axis).copied().unwrap_or_default();
                    let range = uv_max.get(axis).copied().unwrap_or_default() - low;
                    let value = uv.get(axis).copied().unwrap_or_default();
                    if range > 0.0 {
                        unorm16((value - low) / range)
                    } else {
                        0
                    }
                })
            })
            .collect()
    });
    Quantized {
        positions,
        normals: normals.map(|normals| {
            normals
                .iter()
                .map(|&normal| octahedral(normal).map(snorm16))
                .collect()
        }),
        uv0,
        tangents: tangents.map(|tangents| {
            tangents
                .iter()
                .map(|&[x, y, z, handedness]| {
                    octahedral_tangent([x, y, z], handedness).map(snorm16)
                })
                .collect()
        }),
        bounds_min,
        bounds_max,
        uv_min,
        uv_max,
    }
}

/// The smallest and largest value on each axis; zeros when there are none.
fn bounds<const N: usize>(values: &[[f32; N]]) -> ([f32; N], [f32; N]) {
    let Some(first) = values.first() else {
        return ([0.0; N], [0.0; N]);
    };
    values.iter().fold((*first, *first), |(low, high), value| {
        (
            core::array::from_fn(|axis| {
                let pair = low.get(axis).zip(value.get(axis));
                pair.map_or(0.0, |(a, b)| a.min(*b))
            }),
            core::array::from_fn(|axis| {
                let pair = high.get(axis).zip(value.get(axis));
                pair.map_or(0.0, |(a, b)| a.max(*b))
            }),
        )
    })
}

fn snorm16(value: f32) -> i16 {
    (value.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

fn unorm16(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

/// A direction as octahedral coordinates in [-1, 1], as Bevy's `octahedral_encode_signed`.
fn octahedral([x, y, z]: [f32; 3]) -> [f32; 2] {
    let length = x.abs() + y.abs() + z.abs();
    if length <= 0.0 {
        return [0.0, 0.0];
    }
    let (x, y, z) = (x / length, y / length, z / length);
    if z >= 0.0 {
        [x, y]
    } else {
        let sign = |value: f32| if value >= 0.0 { 1.0 } else { -1.0 };
        [(1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y)]
    }
}

/// A tangent as Bevy's `octahedral_encode_tangent`: the second coordinate moved to [0, 1],
/// kept off zero so its sign survives, and negated for a left-handed tangent.
fn octahedral_tangent(direction: [f32; 3], handedness: f32) -> [f32; 2] {
    let bias = 1.0 / f32::from(i16::MAX);
    let [x, y] = octahedral(direction);
    let y = y.mul_add(0.5, 0.5).max(bias);
    [x, if handedness < 0.0 { -y } else { y }]
}

#[cfg(test)]
mod tests {
    use homebase_content_meshes::mesh_file::MeshFile;
    use homebase_content_meshes::meshopt_decoder::{decode_index_buffer, decode_vertex_buffer};

    use super::{compress_glb, fetch_order, octahedral, reorder, snorm16, unorm16};

    /// A GLB of one `side`×`side` grid of vertices, gently curved, with normals and UVs from -1
    /// to 3, and a material named `stone`.
    fn grid_glb(side: u32) -> Vec<u8> {
        let mut bin = Vec::new();
        let count = side * side;
        let at = |i: u32| (i % side, i / side);
        for i in 0..count {
            let (x, z) = at(i);
            let y = (x as f32 * 0.3).sin();
            for value in [x as f32 * 0.1, y, z as f32 * 0.1] {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        for i in 0..count {
            let (x, _) = at(i);
            let slope = (x as f32 * 0.3).cos() * 3.0;
            let length = slope.hypot(1.0);
            for value in [-slope / length, 1.0 / length, 0.0] {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        for i in 0..count {
            let (x, z) = at(i);
            let span = (side - 1) as f32;
            for value in [(x as f32 / span).mul_add(4.0, -1.0), z as f32 / span] {
                bin.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut indices = 0;
        for z in 0..side - 1 {
            for x in 0..side - 1 {
                let corner = z * side + x;
                for index in [
                    corner,
                    corner + side,
                    corner + 1,
                    corner + 1,
                    corner + side,
                    corner + side + 1,
                ] {
                    bin.extend_from_slice(&index.to_le_bytes());
                    indices += 1;
                }
            }
        }
        let (positions, normals, uvs) = (count * 12, count * 12, count * 8);
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{length}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{positions}}},
              {{"buffer":0,"byteOffset":{positions},"byteLength":{normals}}},
              {{"buffer":0,"byteOffset":{uv_offset},"byteLength":{uvs}}},
              {{"buffer":0,"byteOffset":{index_offset},"byteLength":{index_bytes}}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":{count},"type":"VEC3","min":[0,-1,0],"max":[9,1,9]}},
              {{"bufferView":1,"componentType":5126,"count":{count},"type":"VEC3"}},
              {{"bufferView":2,"componentType":5126,"count":{count},"type":"VEC2"}},
              {{"bufferView":3,"componentType":5125,"count":{indices},"type":"SCALAR"}}],
            "materials":[{{"name":"stone"}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}]}}"#,
            length = bin.len(),
            uv_offset = positions + normals,
            index_offset = positions + normals + uvs,
            index_bytes = indices * 4,
        );
        let mut json = json.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut glb = Vec::new();
        for word in [0x4654_6c67, 2, total as u32, json.len() as u32, 0x4e4f_534a] {
            glb.extend_from_slice(&u32::to_le_bytes(word));
        }
        glb.extend_from_slice(&json);
        for word in [bin.len() as u32, 0x004e_4942] {
            glb.extend_from_slice(&u32::to_le_bytes(word));
        }
        glb.extend_from_slice(&bin);
        glb
    }

    #[test]
    fn a_converted_grid_decodes_to_its_triangles_within_a_quantization_step() {
        let side = 40;
        let converted = compress_glb(&grid_glb(side)).unwrap();
        let file = MeshFile::read(&converted.file).unwrap();
        let [primitive] = file.primitives.as_slice() else {
            panic!("one primitive");
        };
        assert_eq!(primitive.material, Some("stone"));
        assert_eq!(primitive.vertex_count, side * side);
        assert_eq!(primitive.uv_min, [-1.0, 0.0]);
        assert_eq!(primitive.uv_max, [3.0, 1.0]);
        let count = primitive.vertex_count as usize;
        let positions = decode_vertex_buffer(count, 8, primitive.positions).unwrap();
        let uvs = decode_vertex_buffer(count, 4, primitive.uv0).unwrap();
        let indices =
            decode_index_buffer(primitive.index_count as usize, primitive.indices).unwrap();
        let half = [
            (primitive.bounds_max[0] - primitive.bounds_min[0]) / 2.0,
            (primitive.bounds_max[1] - primitive.bounds_min[1]) / 2.0,
            (primitive.bounds_max[2] - primitive.bounds_min[2]) / 2.0,
        ];
        let position = |vertex: u32| -> [f32; 3] {
            let at = vertex as usize * 8;
            core::array::from_fn(|axis| {
                let raw =
                    i16::from_le_bytes([positions[at + axis * 2], positions[at + axis * 2 + 1]]);
                let centre = f32::midpoint(primitive.bounds_min[axis], primitive.bounds_max[axis]);
                (f32::from(raw) / 32767.0).mul_add(half[axis], centre)
            })
        };
        let grid_point = |vertex: u32| -> (u32, u32) {
            let [x, y, z] = position(vertex);
            let (column, row) = ((x / 0.1).round() as u32, (z / 0.1).round() as u32);
            assert!(
                (y - (column as f32 * 0.3).sin()).abs() < 1e-4,
                "a height off by more than a step"
            );
            let at = vertex as usize * 4;
            let u = (f32::from(u16::from_le_bytes([uvs[at], uvs[at + 1]])) / 65535.0)
                .mul_add(4.0, -1.0);
            assert!(
                (u - (column as f32 / (side - 1) as f32).mul_add(4.0, -1.0)).abs() < 1e-4,
                "a UV off by more than a step"
            );
            (column, row)
        };
        let mut triangles: Vec<[(u32, u32); 3]> = indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triangle| {
                let mut corners = [
                    grid_point(triangle[0]),
                    grid_point(triangle[1]),
                    grid_point(triangle[2]),
                ];
                let first = corners
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, corner)| **corner)
                    .unwrap()
                    .0;
                corners.rotate_left(first);
                corners
            })
            .collect();
        triangles.sort_unstable();
        let mut expected = Vec::new();
        for z in 0..side - 1 {
            for x in 0..side - 1 {
                for mut corners in [
                    [(x, z), (x, z + 1), (x + 1, z)],
                    [(x + 1, z), (x, z + 1), (x + 1, z + 1)],
                ] {
                    let first = corners
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, corner)| **corner)
                        .unwrap()
                        .0;
                    corners.rotate_left(first);
                    expected.push(corners);
                }
            }
        }
        expected.sort_unstable();
        assert_eq!(
            triangles, expected,
            "the same triangles, the same way round"
        );
        let index_bytes = converted.triangles * 3 * 2;
        assert_eq!(
            converted.gpu_bytes - index_bytes,
            16 * 1600,
            "16 bytes a vertex"
        );
        assert_eq!(
            converted.gpu_bytes_raw - index_bytes,
            32 * 1600,
            "32 as floats"
        );
    }

    #[test]
    fn the_rust_decoder_reads_what_meshoptimizer_encodes() {
        // Smooth data, as vertices are, and noise, over more than one block of vertices.
        let wave: Vec<[i16; 4]> = (0..1000_i32)
            .map(|i| {
                [
                    (i * 7) as i16,
                    ((i as f32 * 0.05).sin() * 3e4) as i16,
                    -(i as i16),
                    0,
                ]
            })
            .collect();
        let encoded = meshopt::encode_vertex_buffer(&wave).unwrap();
        let decoded = decode_vertex_buffer(wave.len(), 8, &encoded).unwrap();
        let expected: Vec<u8> = wave
            .iter()
            .flatten()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        assert_eq!(decoded, expected);
        let mut state = 12345_u32;
        let noise: Vec<[u8; 16]> = (0..700)
            .map(|_| {
                core::array::from_fn(|_| {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (state >> 16) as u8
                })
            })
            .collect();
        let encoded = meshopt::encode_vertex_buffer(&noise).unwrap();
        assert_eq!(
            decode_vertex_buffer(noise.len(), 16, &encoded).unwrap(),
            noise.concat()
        );

        let mut indices = Vec::new();
        for z in 0..50_u32 {
            for x in 0..50 {
                let corner = z * 51 + x;
                indices.extend([
                    corner,
                    corner + 51,
                    corner + 1,
                    corner + 1,
                    corner + 51,
                    corner + 52,
                ]);
            }
        }
        for ordered in [
            indices.clone(),
            meshopt::optimize_vertex_cache(&indices, 51 * 51),
        ] {
            // The codec may rotate a triangle's corners: compare with meshoptimizer's decoder.
            let encoded = meshopt::encode_index_buffer(&ordered, 51 * 51).unwrap();
            assert_eq!(
                decode_index_buffer(ordered.len(), &encoded).unwrap(),
                meshopt::decode_index_buffer::<u32>(&encoded, ordered.len()).unwrap()
            );
        }
    }

    #[test]
    fn vertices_go_in_the_order_triangles_first_use_them_and_unused_ones_are_dropped() {
        // Vertex 1 is never used.
        let (remap, used) = fetch_order(&[3, 0, 2, 2, 0, 4], 5);
        assert_eq!(remap, [1, u32::MAX, 2, 0, 3]);
        assert_eq!(used, 4);
        assert_eq!(
            reorder(&['a', 'b', 'c', 'd', 'e'], &remap, used),
            ['d', 'a', 'c', 'e']
        );
    }

    #[test]
    fn quantizing_keeps_the_ends_of_the_range() {
        assert_eq!(
            [snorm16(-1.0), snorm16(0.0), snorm16(1.0)],
            [-32767, 0, 32767]
        );
        assert_eq!([unorm16(0.0), unorm16(1.0)], [0, 65535]);
        assert_eq!(octahedral([0.0, 0.0, 1.0]), [0.0, 0.0]);
        assert_eq!(octahedral([0.0, 0.0, -1.0]), [1.0, 1.0]);
    }
}
