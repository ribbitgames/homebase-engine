//! The converted mesh file, `.mesh`: what `mesh.compress` writes and the player reads in place
//! of a GLB.
//!
//! Each primitive keeps Bevy's own compressed vertex layout, so the GPU holds 16 bytes a vertex
//! instead of 32 (position, normal, UV): positions as `Snorm16x4` across the primitive's bounds,
//! normals and tangents as octahedral `Snorm16x2`, UVs as `Unorm16x2` across their range. Each
//! stream and the index buffer are then compressed with meshoptimizer's codecs, which the player
//! undoes with [`crate::meshopt_decoder`].
//!
//! Layout, little-endian: [`MESH_MAGIC`], a `u32` primitive count, then per primitive its header
//! and its five streams back to back (positions, normals, UV0, tangents, indices; an absent one
//! is empty):
//!
//! | Field | Bytes |
//! | --- | --- |
//! | glTF mesh and primitive index | 2 × `u32` |
//! | material name, `u32::MAX` for none | `u32` length, then UTF-8 |
//! | vertex count, index count | 2 × `u32` |
//! | bounds, min then max | 6 × `f32` |
//! | UV0 range, min then max | 4 × `f32` |
//! | stream lengths | 5 × `u32` |

/// The first bytes of a converted mesh. The last digit is the format's version.
pub const MESH_MAGIC: &[u8; 8] = b"HBMESH1\0";

const NO_MATERIAL: u32 = u32::MAX;

/// Why bytes are not a converted mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MeshFileError {
    #[error("not a converted mesh of this version")]
    WrongMagic,
    #[error("the file ends early")]
    Truncated,
    #[error("a material name is not UTF-8")]
    NotUtf8,
}

/// A converted mesh: its primitives, in the GLB's order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshFile<'a> {
    pub primitives: Vec<MeshPrimitive<'a>>,
}

/// One primitive: an indexed triangle list with one material.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshPrimitive<'a> {
    /// Which glTF mesh of the GLB, and which of its primitives: the label Bevy's glTF loader
    /// gives it, `Mesh<mesh>/Primitive<primitive>`.
    pub mesh: u32,
    pub primitive: u32,
    /// The material's name in the GLB, which names `materials/<name>.material.json`.
    pub material: Option<&'a str>,
    pub vertex_count: u32,
    pub index_count: u32,
    /// The positions' bounds; positions are stored across them.
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    /// The UVs' range; UVs are stored across it.
    pub uv_min: [f32; 2],
    pub uv_max: [f32; 2],
    /// `Snorm16x4`, the fourth always 0, meshopt-encoded.
    pub positions: &'a [u8],
    /// Octahedral `Snorm16x2`, meshopt-encoded; empty if the primitive has none.
    pub normals: &'a [u8],
    /// `Unorm16x2`, meshopt-encoded; empty if none.
    pub uv0: &'a [u8],
    /// Octahedral `Snorm16x2` with the handedness in the second's sign, meshopt-encoded; empty if
    /// none.
    pub tangents: &'a [u8],
    /// meshopt-encoded triangle list.
    pub indices: &'a [u8],
}

impl<'a> MeshFile<'a> {
    /// The file's bytes.
    pub fn write(&self) -> Vec<u8> {
        let mut output = Vec::new();
        output.extend_from_slice(MESH_MAGIC);
        push_u32(&mut output, self.primitives.len());
        for primitive in &self.primitives {
            output.extend_from_slice(&primitive.mesh.to_le_bytes());
            output.extend_from_slice(&primitive.primitive.to_le_bytes());
            match primitive.material {
                Some(name) => {
                    push_u32(&mut output, name.len());
                    output.extend_from_slice(name.as_bytes());
                }
                None => output.extend_from_slice(&NO_MATERIAL.to_le_bytes()),
            }
            output.extend_from_slice(&primitive.vertex_count.to_le_bytes());
            output.extend_from_slice(&primitive.index_count.to_le_bytes());
            let floats = primitive
                .bounds_min
                .iter()
                .chain(&primitive.bounds_max)
                .chain(&primitive.uv_min)
                .chain(&primitive.uv_max);
            for value in floats {
                output.extend_from_slice(&value.to_le_bytes());
            }
            let streams = primitive.streams();
            for stream in streams {
                push_u32(&mut output, stream.len());
            }
            for stream in streams {
                output.extend_from_slice(stream);
            }
        }
        output
    }

    /// Reads a file in place: the streams borrow `bytes`.
    ///
    /// # Errors
    ///
    /// The bytes are not a converted mesh of this version.
    pub fn read(bytes: &'a [u8]) -> Result<Self, MeshFileError> {
        let mut reader = Reader { bytes, at: 0 };
        if reader.take(MESH_MAGIC.len())? != MESH_MAGIC {
            return Err(MeshFileError::WrongMagic);
        }
        let count = reader.u32()? as usize;
        // A primitive's header alone is 80 bytes, so a corrupt count cannot reserve much.
        let mut primitives = Vec::with_capacity(count.min(bytes.len() / 80));
        for _ in 0..count {
            let mesh = reader.u32()?;
            let primitive = reader.u32()?;
            let material = match reader.u32()? {
                NO_MATERIAL => None,
                length => Some(
                    core::str::from_utf8(reader.take(length as usize)?)
                        .map_err(|_error| MeshFileError::NotUtf8)?,
                ),
            };
            let vertex_count = reader.u32()?;
            let index_count = reader.u32()?;
            let bounds_min = [reader.f32()?, reader.f32()?, reader.f32()?];
            let bounds_max = [reader.f32()?, reader.f32()?, reader.f32()?];
            let uv_min = [reader.f32()?, reader.f32()?];
            let uv_max = [reader.f32()?, reader.f32()?];
            let lengths = [
                reader.u32()?,
                reader.u32()?,
                reader.u32()?,
                reader.u32()?,
                reader.u32()?,
            ];
            let [positions, normals, uv0, tangents, indices] =
                lengths.map(|length| reader.take(length as usize));
            primitives.push(MeshPrimitive {
                mesh,
                primitive,
                material,
                vertex_count,
                index_count,
                bounds_min,
                bounds_max,
                uv_min,
                uv_max,
                positions: positions?,
                normals: normals?,
                uv0: uv0?,
                tangents: tangents?,
                indices: indices?,
            });
        }
        if reader.at != bytes.len() {
            return Err(MeshFileError::Truncated);
        }
        Ok(Self { primitives })
    }
}

impl MeshPrimitive<'_> {
    const fn streams(&self) -> [&[u8]; 5] {
        [
            self.positions,
            self.normals,
            self.uv0,
            self.tangents,
            self.indices,
        ]
    }
}

fn push_u32(output: &mut Vec<u8>, value: usize) {
    output.extend_from_slice(&u32::try_from(value).unwrap_or(u32::MAX).to_le_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], MeshFileError> {
        let end = self
            .at
            .checked_add(length)
            .ok_or(MeshFileError::Truncated)?;
        let taken = self
            .bytes
            .get(self.at..end)
            .ok_or(MeshFileError::Truncated)?;
        self.at = end;
        Ok(taken)
    }

    fn word(&mut self) -> Result<[u8; 4], MeshFileError> {
        self.take(4)?
            .try_into()
            .map_err(|_error| MeshFileError::Truncated)
    }

    fn u32(&mut self) -> Result<u32, MeshFileError> {
        Ok(u32::from_le_bytes(self.word()?))
    }

    fn f32(&mut self) -> Result<f32, MeshFileError> {
        Ok(f32::from_le_bytes(self.word()?))
    }
}

#[cfg(test)]
mod tests {
    use super::{MeshFile, MeshFileError, MeshPrimitive};

    #[test]
    fn a_mesh_file_reads_back_what_was_written() {
        let file = MeshFile {
            primitives: vec![
                MeshPrimitive {
                    mesh: 0,
                    primitive: 1,
                    material: Some("café_wood"),
                    vertex_count: 3,
                    index_count: 3,
                    bounds_min: [-1.0, 0.0, -2.5],
                    bounds_max: [1.0, 3.0, 2.5],
                    uv_min: [0.0, -1.0],
                    uv_max: [4.0, 1.0],
                    positions: &[1, 2, 3],
                    normals: &[4, 5],
                    uv0: &[6],
                    tangents: &[],
                    indices: &[7, 8, 9, 10],
                },
                MeshPrimitive {
                    material: None,
                    positions: &[11],
                    ..MeshPrimitive::default()
                },
            ],
        };
        let bytes = file.write();
        assert_eq!(MeshFile::read(&bytes), Ok(file), "the same file");
    }

    #[test]
    fn a_cut_or_foreign_file_is_refused() {
        let bytes = MeshFile {
            primitives: vec![MeshPrimitive::default()],
        }
        .write();
        assert_eq!(
            MeshFile::read(bytes.get(..bytes.len() - 1).unwrap()),
            Err(MeshFileError::Truncated)
        );
        assert_eq!(
            MeshFile::read(b"glTF\x02\0\0\0"),
            Err(MeshFileError::WrongMagic)
        );
    }
}
