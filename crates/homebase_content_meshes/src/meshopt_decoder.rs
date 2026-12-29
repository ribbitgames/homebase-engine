//! meshoptimizer's vertex and index codecs, decoded in Rust.
//!
//! The converters encode with meshoptimizer's C library. Its decoder would need a C compiler for
//! WebAssembly, which neither the studio's Windows machines nor `cargo` alone provide, so the
//! player decodes with this port of the scalar decoder (meshoptimizer 0.25, `vertexcodec.cpp`
//! version 0 and `indexcodec.cpp` version 1). Every read is checked: a corrupt buffer is an
//! error, never a panic.

/// Why an encoded buffer could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MeshoptDecodeError {
    #[error("not a meshoptimizer buffer of a version this player reads")]
    UnknownHeader,
    #[error("the buffer ends early or has bytes left over")]
    WrongLength,
    #[error("a vertex size must be a multiple of 4, at most 256")]
    VertexSize,
    #[error("an index count must be a multiple of 3")]
    IndexCount,
}

const VERTEX_HEADER: u8 = 0xa0;
const VERTEX_BLOCK_SIZE_BYTES: usize = 8192;
const VERTEX_BLOCK_MAX_SIZE: usize = 256;
const BYTE_GROUP_SIZE: usize = 16;
const BYTE_GROUP_DECODE_LIMIT: usize = 24;
const TAIL_MIN_SIZE: usize = 32;
const BITS: [u32; 4] = [0, 2, 4, 8];

const INDEX_HEADER: u8 = 0xe0;

/// Decodes `vertex_count` vertices of `vertex_size` bytes from `meshopt_encodeVertexBuffer`'s
/// output (version 0, its default).
///
/// # Errors
///
/// The buffer is not such an encoding of that many vertices of that size.
pub fn decode_vertex_buffer(
    vertex_count: usize,
    vertex_size: usize,
    buffer: &[u8],
) -> Result<Vec<u8>, MeshoptDecodeError> {
    if vertex_size == 0 || vertex_size > 256 || !vertex_size.is_multiple_of(4) {
        return Err(MeshoptDecodeError::VertexSize);
    }
    let (&header, data) = buffer
        .split_first()
        .ok_or(MeshoptDecodeError::WrongLength)?;
    if header != VERTEX_HEADER {
        return Err(MeshoptDecodeError::UnknownHeader);
    }
    let tail_padded = vertex_size.max(TAIL_MIN_SIZE);
    let body_length = data
        .len()
        .checked_sub(tail_padded)
        .ok_or(MeshoptDecodeError::WrongLength)?;
    let mut last_vertex = data
        .get(data.len() - vertex_size..)
        .ok_or(MeshoptDecodeError::WrongLength)?
        .to_vec();
    let mut reader = Bytes {
        data,
        at: 0,
        end: data.len(),
    };
    let block_size = ((VERTEX_BLOCK_SIZE_BYTES / vertex_size) & !(BYTE_GROUP_SIZE - 1))
        .min(VERTEX_BLOCK_MAX_SIZE);
    let mut vertices = vec![0_u8; vertex_count * vertex_size];
    let mut start = 0;
    while start < vertex_count {
        let count = block_size.min(vertex_count - start);
        let block = vertices
            .get_mut(start * vertex_size..(start + count) * vertex_size)
            .ok_or(MeshoptDecodeError::WrongLength)?;
        decode_vertex_block(&mut reader, block, count, vertex_size, &mut last_vertex)?;
        start += count;
    }
    if reader.at != body_length {
        return Err(MeshoptDecodeError::WrongLength);
    }
    Ok(vertices)
}

/// The encoded bytes, read forward with bounds checks.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
    end: usize,
}

impl Bytes<'_> {
    const fn left(&self) -> usize {
        self.end.saturating_sub(self.at)
    }

    fn byte(&mut self) -> Result<u8, MeshoptDecodeError> {
        let byte = *self
            .data
            .get(self.at)
            .filter(|_| self.at < self.end)
            .ok_or(MeshoptDecodeError::WrongLength)?;
        self.at += 1;
        Ok(byte)
    }

    fn take(&mut self, length: usize) -> Result<&[u8], MeshoptDecodeError> {
        if self.left() < length {
            return Err(MeshoptDecodeError::WrongLength);
        }
        let taken = self
            .data
            .get(self.at..self.at + length)
            .ok_or(MeshoptDecodeError::WrongLength)?;
        self.at += length;
        Ok(taken)
    }
}

fn decode_vertex_block(
    reader: &mut Bytes<'_>,
    block: &mut [u8],
    vertex_count: usize,
    vertex_size: usize,
    last_vertex: &mut [u8],
) -> Result<(), MeshoptDecodeError> {
    let aligned = vertex_count.div_ceil(BYTE_GROUP_SIZE) * BYTE_GROUP_SIZE;
    // Each byte of a vertex is one stream: all the vertices' first bytes, then their second...
    let mut stream = vec![0_u8; aligned];
    for k in 0..vertex_size {
        decode_bytes(reader, &mut stream)?;
        let mut previous = *last_vertex.get(k).ok_or(MeshoptDecodeError::WrongLength)?;
        for (i, &delta) in stream.iter().take(vertex_count).enumerate() {
            let value = unzigzag(delta).wrapping_add(previous);
            *block
                .get_mut(i * vertex_size + k)
                .ok_or(MeshoptDecodeError::WrongLength)? = value;
            previous = value;
        }
    }
    let last = block
        .get((vertex_count - 1) * vertex_size..vertex_count * vertex_size)
        .ok_or(MeshoptDecodeError::WrongLength)?;
    last_vertex.copy_from_slice(last);
    Ok(())
}

const fn unzigzag(value: u8) -> u8 {
    (0_u8.wrapping_sub(value & 1)) ^ (value >> 1)
}

/// One byte stream of a block: a header of 2 bits per group of 16 saying how many bits each
/// value takes, then the groups.
fn decode_bytes(reader: &mut Bytes<'_>, output: &mut [u8]) -> Result<(), MeshoptDecodeError> {
    let groups = output.len() / BYTE_GROUP_SIZE;
    let header = reader.take(groups.div_ceil(4))?.to_vec();
    for (group, chunk) in output
        .as_chunks_mut::<BYTE_GROUP_SIZE>()
        .0
        .iter_mut()
        .enumerate()
    {
        if reader.left() < BYTE_GROUP_DECODE_LIMIT {
            return Err(MeshoptDecodeError::WrongLength);
        }
        let selector = header
            .get(group / 4)
            .map_or(0, |byte| (byte >> ((group % 4) * 2)) & 3);
        let bits = BITS
            .get(usize::from(selector))
            .copied()
            .ok_or(MeshoptDecodeError::WrongLength)?;
        decode_group(reader, chunk, bits)?;
    }
    Ok(())
}

/// Sixteen values of `bits` bits each, packed high bits first; a value of all ones is an escape
/// whose byte follows the packed ones.
fn decode_group(
    reader: &mut Bytes<'_>,
    output: &mut [u8],
    bits: u32,
) -> Result<(), MeshoptDecodeError> {
    match bits {
        0 => output.fill(0),
        8 => output.copy_from_slice(reader.take(BYTE_GROUP_SIZE)?),
        _ => {
            let packed_length = BYTE_GROUP_SIZE * bits as usize / 8;
            let packed = reader.take(packed_length)?.to_vec();
            let escape = (1_u8 << bits) - 1;
            let per_byte = 8 / bits as usize;
            for (i, value) in output.iter_mut().enumerate() {
                let byte = packed
                    .get(i / per_byte)
                    .ok_or(MeshoptDecodeError::WrongLength)?;
                let shift = 8 - bits as usize * (i % per_byte + 1);
                let code = (byte >> shift) & escape;
                *value = if code == escape { reader.byte()? } else { code };
            }
        }
    }
    Ok(())
}

/// Decodes `index_count` indices from `meshopt_encodeIndexBuffer`'s output (version 1, its
/// default, or 0).
///
/// # Errors
///
/// The buffer is not such an encoding of that many indices.
pub fn decode_index_buffer(
    index_count: usize,
    buffer: &[u8],
) -> Result<Vec<u32>, MeshoptDecodeError> {
    if !index_count.is_multiple_of(3) {
        return Err(MeshoptDecodeError::IndexCount);
    }
    let triangles = index_count / 3;
    if buffer.len() < 1 + triangles + 16 {
        return Err(MeshoptDecodeError::WrongLength);
    }
    let header = *buffer.first().ok_or(MeshoptDecodeError::WrongLength)?;
    let version = header & 0x0f;
    if header & 0xf0 != INDEX_HEADER || version > 1 {
        return Err(MeshoptDecodeError::UnknownHeader);
    }
    let fec_max = if version >= 1 { 13 } else { 15 };
    let codes = buffer
        .get(1..=triangles)
        .ok_or(MeshoptDecodeError::WrongLength)?;
    let table_start = buffer.len() - 16;
    let table = buffer
        .get(table_start..)
        .ok_or(MeshoptDecodeError::WrongLength)?;
    let mut data = Bytes {
        data: buffer,
        at: 1 + triangles,
        end: table_start,
    };
    let mut state = Fifos::default();
    let mut indices = Vec::with_capacity(index_count);
    for &code in codes {
        let triangle = if code < 0xf0 {
            state.edge_triangle(code, fec_max, &mut data)?
        } else if code < 0xfe {
            let aux = *table
                .get(usize::from(code & 15))
                .ok_or(MeshoptDecodeError::WrongLength)?;
            state.table_triangle(aux)
        } else {
            state.free_triangle(code, &mut data)?
        };
        indices.extend_from_slice(&triangle);
    }
    if data.at != table_start {
        return Err(MeshoptDecodeError::WrongLength);
    }
    Ok(indices)
}

/// The decoder's recent edges and vertices, and its counters, as the encoder kept them.
struct Fifos {
    edges: [[u32; 2]; 16],
    edge_offset: usize,
    vertices: [u32; 16],
    vertex_offset: usize,
    next: u32,
    last: u32,
}

impl Default for Fifos {
    fn default() -> Self {
        Self {
            edges: [[u32::MAX; 2]; 16],
            edge_offset: 0,
            vertices: [u32::MAX; 16],
            vertex_offset: 0,
            next: 0,
            last: 0,
        }
    }
}

impl Fifos {
    fn push_edge(&mut self, a: u32, b: u32) {
        if let Some(slot) = self.edges.get_mut(self.edge_offset) {
            *slot = [a, b];
        }
        self.edge_offset = (self.edge_offset + 1) & 15;
    }

    fn push_vertex(&mut self, vertex: u32, advance: bool) {
        if let Some(slot) = self.vertices.get_mut(self.vertex_offset) {
            *slot = vertex;
        }
        self.vertex_offset = (self.vertex_offset + usize::from(advance)) & 15;
    }

    /// The vertex `back` places before the newest; `back` 0 is one past it, as the encoder counts.
    fn vertex(&self, back: usize) -> u32 {
        self.vertices
            .get(self.vertex_offset.wrapping_sub(back) & 15)
            .copied()
            .unwrap_or_default()
    }

    /// A triangle on an edge from the FIFO, its third vertex new, recent, or coded.
    fn edge_triangle(
        &mut self,
        code: u8,
        fec_max: u8,
        data: &mut Bytes<'_>,
    ) -> Result<[u32; 3], MeshoptDecodeError> {
        let fe = usize::from(code >> 4);
        let [a, b] = self
            .edges
            .get(self.edge_offset.wrapping_sub(1 + fe) & 15)
            .copied()
            .unwrap_or_default();
        let fec = code & 15;
        let c = if fec < fec_max {
            let c = if fec == 0 {
                self.next
            } else {
                self.vertex(1 + usize::from(fec))
            };
            self.next += u32::from(fec == 0);
            self.push_vertex(c, fec == 0);
            c
        } else {
            let c = match fec {
                13 => self.last.wrapping_sub(1),
                14 => self.last.wrapping_add(1),
                _ => decode_index(data, self.last)?,
            };
            self.last = c;
            self.push_vertex(c, true);
            c
        };
        self.push_edge(c, b);
        self.push_edge(a, c);
        Ok([a, b, c])
    }

    /// A triangle with no edge in the FIFO, its second and third vertices described by a byte of
    /// the encoder's table.
    fn table_triangle(&mut self, aux: u8) -> [u32; 3] {
        let feb = usize::from(aux >> 4);
        let fec = usize::from(aux & 15);
        let a = self.next;
        self.next += 1;
        let b = if feb == 0 {
            self.next
        } else {
            self.vertex(feb)
        };
        self.next += u32::from(feb == 0);
        let c = if fec == 0 {
            self.next
        } else {
            self.vertex(fec)
        };
        self.next += u32::from(fec == 0);
        self.push_vertex(a, true);
        self.push_vertex(b, feb == 0);
        self.push_vertex(c, fec == 0);
        self.push_edge(b, a);
        self.push_edge(c, b);
        self.push_edge(a, c);
        [a, b, c]
    }

    /// A triangle described by a byte of its own, any of its vertices coded in full.
    fn free_triangle(
        &mut self,
        code: u8,
        data: &mut Bytes<'_>,
    ) -> Result<[u32; 3], MeshoptDecodeError> {
        let aux = data.byte()?;
        let fea = if code == 0xfe { 0 } else { 15 };
        let feb = usize::from(aux >> 4);
        let fec = usize::from(aux & 15);
        if aux == 0 {
            self.next = 0;
        }
        let mut new = || {
            let vertex = self.next;
            self.next += 1;
            vertex
        };
        let mut a = if fea == 0 { new() } else { 0 };
        let mut b = if feb == 0 { new() } else { 0 };
        let mut c = if fec == 0 { new() } else { 0 };
        if feb != 0 && feb != 15 {
            b = self.vertex(feb);
        }
        if fec != 0 && fec != 15 {
            c = self.vertex(fec);
        }
        if fea == 15 {
            a = decode_index(data, self.last)?;
            self.last = a;
        }
        if feb == 15 {
            b = decode_index(data, self.last)?;
            self.last = b;
        }
        if fec == 15 {
            c = decode_index(data, self.last)?;
            self.last = c;
        }
        self.push_vertex(a, true);
        self.push_vertex(b, feb == 0 || feb == 15);
        self.push_vertex(c, fec == 0 || fec == 15);
        self.push_edge(b, a);
        self.push_edge(c, b);
        self.push_edge(a, c);
        Ok([a, b, c])
    }
}

/// An index coded as a zigzag difference from the last coded one, in up to five 7-bit groups.
fn decode_index(data: &mut Bytes<'_>, last: u32) -> Result<u32, MeshoptDecodeError> {
    let lead = data.byte()?;
    let mut value = u32::from(lead & 127);
    if lead >= 128 {
        let mut shift = 7;
        for _ in 0..4 {
            let group = data.byte()?;
            value |= u32::from(group & 127) << shift;
            shift += 7;
            if group < 128 {
                break;
            }
        }
    }
    let difference = (value >> 1) ^ 0_u32.wrapping_sub(value & 1);
    Ok(last.wrapping_add(difference))
}

#[cfg(test)]
mod tests {
    use super::{MeshoptDecodeError, decode_index_buffer, decode_vertex_buffer, unzigzag};

    #[test]
    fn zigzag_alternates_signs() {
        assert_eq!(
            [0, 1, 2, 3, 4].map(unzigzag),
            [0, 0xff, 1, 0xfe, 2],
            "0, -1, 1, -2, 2"
        );
    }

    #[test]
    fn a_corrupt_buffer_is_an_error_not_a_panic() {
        assert_eq!(
            decode_vertex_buffer(4, 8, &[0xa0, 1, 2]),
            Err(MeshoptDecodeError::WrongLength)
        );
        assert_eq!(
            decode_vertex_buffer(4, 8, &[0x10; 64]),
            Err(MeshoptDecodeError::UnknownHeader)
        );
        assert_eq!(
            decode_index_buffer(3, &[0xe1; 4]),
            Err(MeshoptDecodeError::WrongLength)
        );
        let mut garbage = vec![0xe1_u8];
        garbage.extend((0..200_u8).map(|byte| byte.wrapping_mul(37)));
        assert!(
            decode_index_buffer(30, &garbage).is_err(),
            "garbage decodes"
        );
    }
}
