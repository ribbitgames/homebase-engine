//! Split-mip textures: what the converters write for a texture and the player reads.
//!
//! A texture is a **mip tail**, a KTX2 file holding its levels of at most
//! [`MIP_TAIL_MAX_SIZE`] pixels a side, and one **high mip** blob per larger level, each its own
//! content-addressed file. The browser plays the tail alone; the native player starts from it and
//! adds the high levels the camera needs. No level is stored twice.
//!
//! The tail is played at the texture's converted path (`textures/a.ktx2`), as a plain KTX2 file
//! Bevy loads itself. Its key/value data lists the high levels under [`HIGH_MIPS_KEY`], largest
//! first, so a player knows what it may fetch without asking; each sits in the manifest at
//! [`high_mip_path`]. The manifest is the list of keys: one entry for the tail, one per level.

/// The largest side of a mip tail: 512² of BC1 is 128 KiB, of BC5 256 KiB.
pub const MIP_TAIL_MAX_SIZE: u32 = 512;

/// The KTX2 key whose value lists a tail's high levels, as `2048x2048 1024x1024`.
pub const HIGH_MIPS_KEY: &str = "homebase.high_mips";

/// The first bytes of a high mip: then its width and height as little-endian `u32`, then its
/// GPU blocks as the tail's format lays them out.
pub const HIGH_MIP_MAGIC: &[u8; 8] = b"HBMIP1\0\0";

/// The KTX2 file identifier.
const KTX2_IDENTIFIER: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

/// The size of one mip level as its texture declares it: whole blocks, so a multiple of 4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MipSize {
    pub width: u32,
    pub height: u32,
}

impl MipSize {
    /// The longer side, which names the level's file.
    #[must_use]
    pub const fn side(self) -> u32 {
        if self.width > self.height {
            self.width
        } else {
            self.height
        }
    }
}

/// Where a high level of a texture sits beside its tail: `textures/a.ktx2` and 2048 give
/// `textures/a.2048.mip`.
#[must_use]
pub fn high_mip_path(tail: &str, side: u32) -> String {
    let stem = tail.strip_suffix(".ktx2").unwrap_or(tail);
    format!("{stem}.{side}.mip")
}

/// The value of [`HIGH_MIPS_KEY`] for these levels.
#[must_use]
pub fn write_high_mips(sizes: &[MipSize]) -> String {
    sizes
        .iter()
        .map(|size| format!("{}x{}", size.width, size.height))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The levels a value of [`HIGH_MIPS_KEY`] lists, or `None` when it is not one.
#[must_use]
pub fn parse_high_mips(value: &str) -> Option<Vec<MipSize>> {
    value
        .split_whitespace()
        .map(|size| {
            let (width, height) = size.split_once('x')?;
            Some(MipSize {
                width: width.parse().ok()?,
                height: height.parse().ok()?,
            })
        })
        .collect()
}

/// Why a converted texture could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReadMipsError {
    #[error("not a KTX2 file")]
    NotKtx2,
    #[error("not a high mip")]
    NotHighMip,
    #[error("the file ends early")]
    Truncated,
    #[error("a supercompressed or layered KTX2 file is not a mip tail")]
    NotATail,
    #[error("the tail's list of high levels cannot be read")]
    BadHighMips,
}

/// A mip tail, read without copying.
#[derive(Debug)]
pub struct MipTail<'a> {
    pub size: MipSize,
    /// Each level's blocks, largest first.
    pub levels: Vec<&'a [u8]>,
    /// The larger levels stored apart, largest first; empty when the tail is the whole texture.
    pub high_mips: Vec<MipSize>,
}

/// Reads a mip tail's levels and the list of its high levels.
///
/// # Errors
///
/// The bytes are not an uncompressed single-face KTX2 file, or are cut short.
pub fn read_mip_tail(bytes: &[u8]) -> Result<MipTail<'_>, ReadMipsError> {
    if bytes.get(..KTX2_IDENTIFIER.len()) != Some(KTX2_IDENTIFIER.as_slice()) {
        return Err(ReadMipsError::NotKtx2);
    }
    let u32_at = |at: usize| -> Result<u32, ReadMipsError> {
        let field = bytes.get(at..at + 4).ok_or(ReadMipsError::Truncated)?;
        Ok(u32::from_le_bytes(
            field
                .try_into()
                .map_err(|_error| ReadMipsError::Truncated)?,
        ))
    };
    let usize_at = |at: usize| -> Result<usize, ReadMipsError> {
        let field = bytes.get(at..at + 8).ok_or(ReadMipsError::Truncated)?;
        let value = u64::from_le_bytes(
            field
                .try_into()
                .map_err(|_error| ReadMipsError::Truncated)?,
        );
        usize::try_from(value).map_err(|_error| ReadMipsError::Truncated)
    };
    let size = MipSize {
        width: u32_at(20)?,
        height: u32_at(24)?,
    };
    let (depth, layers, faces, level_count, supercompression) = (
        u32_at(28)?,
        u32_at(32)?,
        u32_at(36)?,
        u32_at(40)?,
        u32_at(44)?,
    );
    if depth > 0 || layers > 0 || faces != 1 || supercompression != 0 {
        return Err(ReadMipsError::NotATail);
    }
    let (key_values_at, key_values_length) = (u32_at(56)? as usize, u32_at(60)? as usize);
    let levels = (0..level_count.max(1) as usize)
        .map(|level| {
            let index = 80 + level * 24;
            let start = usize_at(index)?;
            let length = usize_at(index + 8)?;
            bytes
                .get(start..start.saturating_add(length))
                .ok_or(ReadMipsError::Truncated)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let key_values = bytes
        .get(key_values_at..key_values_at.saturating_add(key_values_length))
        .ok_or(ReadMipsError::Truncated)?;
    let high_mips = match find_key_value(key_values, HIGH_MIPS_KEY) {
        Some(value) => core::str::from_utf8(value)
            .ok()
            .and_then(|text| parse_high_mips(text.trim_end_matches('\0')))
            .ok_or(ReadMipsError::BadHighMips)?,
        None => Vec::new(),
    };
    Ok(MipTail {
        size,
        levels,
        high_mips,
    })
}

/// The value under `key` in KTX2 key/value data: entries of a `u32` length, the key, a zero byte
/// and the value, each padded to 4 bytes.
fn find_key_value<'a>(mut data: &'a [u8], key: &str) -> Option<&'a [u8]> {
    while let Some(length) = data.get(..4) {
        let length = u32::from_le_bytes(length.try_into().ok()?) as usize;
        let entry = data.get(4..4 + length)?;
        let split = entry.iter().position(|byte| *byte == 0)?;
        let (name, value) = entry.split_at(split);
        if name == key.as_bytes() {
            return value.get(1..);
        }
        data = data.get((4 + length).next_multiple_of(4)..)?;
    }
    None
}

/// A high mip's file: [`HIGH_MIP_MAGIC`], its size, its blocks.
#[must_use]
pub fn write_high_mip(size: MipSize, blocks: &[u8]) -> Vec<u8> {
    let mut file = Vec::with_capacity(HIGH_MIP_MAGIC.len() + 8 + blocks.len());
    file.extend_from_slice(HIGH_MIP_MAGIC);
    file.extend_from_slice(&size.width.to_le_bytes());
    file.extend_from_slice(&size.height.to_le_bytes());
    file.extend_from_slice(blocks);
    file
}

/// A high mip's size and blocks.
///
/// # Errors
///
/// The bytes are not a high mip.
pub fn read_high_mip(bytes: &[u8]) -> Result<(MipSize, &[u8]), ReadMipsError> {
    let rest = bytes
        .strip_prefix(HIGH_MIP_MAGIC.as_slice())
        .ok_or(ReadMipsError::NotHighMip)?;
    let field = |at: usize| -> Result<u32, ReadMipsError> {
        let bytes = rest.get(at..at + 4).ok_or(ReadMipsError::Truncated)?;
        Ok(u32::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_error| ReadMipsError::Truncated)?,
        ))
    };
    let size = MipSize {
        width: field(0)?,
        height: field(4)?,
    };
    Ok((size, rest.get(8..).ok_or(ReadMipsError::Truncated)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_high_mip_sits_beside_its_tail() {
        assert_eq!(
            high_mip_path("textures/a.ktx2", 2048),
            "textures/a.2048.mip"
        );
    }

    #[test]
    fn the_list_of_high_levels_reads_back() {
        let sizes = [
            MipSize {
                width: 2048,
                height: 1024,
            },
            MipSize {
                width: 1024,
                height: 512,
            },
        ];
        let value = write_high_mips(&sizes);
        assert_eq!(value, "2048x1024 1024x512");
        assert_eq!(parse_high_mips(&value).as_deref(), Some(sizes.as_slice()));
        assert_eq!(parse_high_mips(""), Some(Vec::new()));
        assert_eq!(parse_high_mips("2048"), None);
        assert_eq!(sizes[0].side(), 2048);
    }

    #[test]
    fn a_high_mip_reads_back() {
        let size = MipSize {
            width: 8,
            height: 4,
        };
        let file = write_high_mip(size, &[7; 16]);
        assert_eq!(read_high_mip(&file), Ok((size, [7_u8; 16].as_slice())));
        assert_eq!(read_high_mip(b"HBMIPS"), Err(ReadMipsError::NotHighMip));
    }

    #[test]
    fn key_values_are_found_past_padding() {
        let mut data = Vec::new();
        for (key, value) in [("a", "xy"), (HIGH_MIPS_KEY, "8x8")] {
            let entry = format!("{key}\0{value}");
            data.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
            data.extend_from_slice(entry.as_bytes());
            data.resize(data.len().next_multiple_of(4), 0);
        }
        assert_eq!(
            find_key_value(&data, HIGH_MIPS_KEY),
            Some(b"8x8".as_slice())
        );
        assert_eq!(find_key_value(&data, "b"), None);
        assert_eq!(
            read_mip_tail(b"not a texture").err(),
            Some(ReadMipsError::NotKtx2)
        );
    }
}
