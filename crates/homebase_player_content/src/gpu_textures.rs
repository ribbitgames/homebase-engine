//! Textures for GPUs that cannot sample BC blocks, as in most phones. Textures are converted to BC once, which
//! every desktop samples as it is; elsewhere the player decodes them as it reads them, so that everything
//! plays everywhere from the same files.

use bytesize::ByteSize;

/// What the GPU can do with a texture's file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuTextures {
    /// It samples BC blocks, as every desktop GPU does.
    #[default]
    Blocks,
    /// It does not: they are decoded to pixels first.
    Pixels,
}

impl GpuTextures {
    /// Asks the browser. Without WebGPU nothing is drawn either way.
    #[cfg(target_arch = "wasm32")]
    pub async fn of_this_browser() -> Self {
        match browser_samples_bc().await {
            Ok(false) => Self::Pixels,
            Ok(true) | Err(_) => Self::Blocks,
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn browser_samples_bc() -> Result<bool, wasm_bindgen::JsValue> {
    use js_sys::{Function, Reflect};
    use wasm_bindgen::JsCast as _;

    // By name: web-sys has WebGPU only behind a flag for the whole build.
    let window = web_sys::window().ok_or("no window")?;
    let gpu = Reflect::get(&window.navigator(), &"gpu".into())?;
    let request: Function = Reflect::get(&gpu, &"requestAdapter".into())?.dyn_into()?;
    let asked: js_sys::Promise = request.call0(&gpu)?.dyn_into()?;
    let adapter = wasm_bindgen_futures::JsFuture::from(asked).await?;
    let features = Reflect::get(&adapter, &"features".into())?;
    let has: Function = Reflect::get(&features, &"has".into())?.dyn_into()?;
    let has = has.call1(&features, &"texture-compression-bc".into())?;
    has.as_bool().ok_or_else(|| "not an answer".into())
}

/// Pixels take four to eight times the memory of blocks, and a phone ends a page that takes too much. Once
/// this much was decoded, a texture's levels above [`SMALLER_SIDE`] are left out: a quarter of its memory.
pub const FULL_SIZE_BUDGET: ByteSize = ByteSize::mib(256);

/// The largest side of a texture past [`FULL_SIZE_BUDGET`].
const SMALLER_SIDE: u32 = 256;

/// Before the level index: the identifier, nine fields, four of the index, and two 64-bit ones.
const HEADER: usize = 80;
const LEVEL_ENTRY: usize = 24;

/// A block format the converters write, and the pixels it becomes.
#[derive(Clone, Copy)]
enum Blocks {
    Bc1,
    Bc3,
    Bc5,
    Bc6hUfloat,
    Bc7,
}

impl Blocks {
    /// By its number in Vulkan, and whether its colours are sRGB.
    const fn read(vk_format: u32) -> Option<(Self, bool)> {
        Some(match vk_format {
            131 | 133 => (Self::Bc1, false),
            132 | 134 => (Self::Bc1, true),
            137 => (Self::Bc3, false),
            138 => (Self::Bc3, true),
            141 => (Self::Bc5, false),
            143 => (Self::Bc6hUfloat, false),
            145 => (Self::Bc7, false),
            146 => (Self::Bc7, true),
            _ => return None,
        })
    }

    const fn block_bytes(self) -> usize {
        match self {
            Self::Bc1 => 8,
            Self::Bc3 | Self::Bc5 | Self::Bc6hUfloat | Self::Bc7 => 16,
        }
    }

    /// Channels of a pixel, and bytes of a channel.
    const fn pixel(self) -> (usize, usize) {
        match self {
            Self::Bc1 | Self::Bc3 | Self::Bc7 => (4, 1),
            // Bevy finds the third axis of a normal of two channels itself.
            Self::Bc5 => (2, 1),
            Self::Bc6hUfloat => (4, 2),
        }
    }

    /// The pixels' format, by its number in Vulkan.
    const fn pixels_vk_format(self, srgb: bool) -> u32 {
        match (self, srgb) {
            (Self::Bc1 | Self::Bc3 | Self::Bc7, false) => 37,
            (Self::Bc1 | Self::Bc3 | Self::Bc7, true) => 43,
            (Self::Bc5, _) => 16,
            (Self::Bc6hUfloat, _) => 97,
        }
    }

    /// Decodes one block into 4×4 pixels, row after row.
    fn decode(self, block: &[u8], pixels: &mut [u8; 128]) {
        match self {
            Self::Bc1 => bcdec_rs::bc1(block, pixels, 16),
            Self::Bc3 => bcdec_rs::bc3(block, pixels, 16),
            Self::Bc5 => bcdec_rs::bc5(block, pixels, 8, false),
            Self::Bc7 => bcdec_rs::bc7(block, pixels, 16),
            Self::Bc6hUfloat => {
                let mut halves = [0_u16; 48];
                bcdec_rs::bc6h_half(block, &mut halves, 12, false);
                for (pixel, [red, green, blue]) in pixels
                    .as_chunks_mut::<8>()
                    .0
                    .iter_mut()
                    .zip(halves.as_chunks::<3>().0)
                {
                    const OPAQUE: u16 = 0x3c00;
                    let colour = [*red, *green, *blue, OPAQUE];
                    for (channel, half) in pixel.as_chunks_mut::<2>().0.iter_mut().zip(colour) {
                        *channel = half.to_le_bytes();
                    }
                }
            }
        }
    }

    /// A level's pixels: `faces` images of `width` by `height`, one after another.
    fn decode_level(self, blocks: &[u8], width: u32, height: u32, faces: u32) -> Option<Vec<u8>> {
        let (width, height, faces) = (width as usize, height as usize, faces as usize);
        let (channels, channel_bytes) = self.pixel();
        let pixel = channels * channel_bytes;
        let face_blocks = width.div_ceil(4) * height.div_ceil(4) * self.block_bytes();
        if blocks.len() != face_blocks * faces {
            return None;
        }
        let row = width * pixel;
        let mut output = vec![0; row * height * faces];
        let mut decoded = [0_u8; 128];
        for (face, blocks) in output
            .chunks_exact_mut(row * height)
            .zip(blocks.chunks_exact(face_blocks))
        {
            for (index, block) in blocks.chunks_exact(self.block_bytes()).enumerate() {
                self.decode(block, &mut decoded);
                let left = index % width.div_ceil(4) * 4;
                let top = index / width.div_ceil(4) * 4;
                // A level's last blocks reach past its edge.
                let wide = (width - left).min(4) * pixel;
                for (line, from) in decoded.chunks_exact(4 * pixel).take(4).enumerate() {
                    let start = (top + line) * row + left * pixel;
                    if top + line < height
                        && let Some(into) = face.get_mut(start..start + wide)
                        && let Some(from) = from.get(..wide)
                    {
                        into.copy_from_slice(from);
                    }
                }
            }
        }
        Some(output)
    }
}

/// `file` with its BC blocks decoded to pixels, or `None` when it is not a KTX2 file of them: then it is
/// read as it is. `full_size` keeps every level; otherwise those above [`SMALLER_SIDE`] are left out.
#[must_use]
pub fn decode_blocks(file: &[u8], full_size: bool) -> Option<Vec<u8>> {
    const IDENTIFIER: &[u8; 12] = b"\xABKTX 20\xBB\r\n\x1A\n";
    if !file.starts_with(IDENTIFIER) {
        return None;
    }
    let [
        vk_format,
        _type_size,
        width,
        height,
        depth,
        layers,
        faces,
        levels,
        supercompression,
    ] = fields::<9>(file, 12)?;
    let (blocks, srgb) = Blocks::read(vk_format)?;
    if depth > 1 || layers > 1 || supercompression != 0 || width == 0 || height == 0 {
        return None;
    }
    let (faces, levels) = (faces.max(1), levels.max(1));
    let side = |level: u32| ((width >> level).max(1), (height >> level).max(1));
    let first = (0..levels)
        .find(|level| full_size || side(*level).0.max(side(*level).1) <= SMALLER_SIDE)
        .unwrap_or(levels - 1);
    let decoded = (first..levels)
        .map(|level| {
            let entry = HEADER + level as usize * LEVEL_ENTRY;
            let start = usize::try_from(long(file, entry)?).ok()?;
            let length = usize::try_from(long(file, entry + 8)?).ok()?;
            let (width, height) = side(level);
            let level = file.get(start..start.checked_add(length)?)?;
            blocks.decode_level(level, width, height, faces)
        })
        .collect::<Option<Vec<_>>>()?;
    write(blocks, srgb, side(first), faces, &decoded)
}

/// A KTX2 file of pixels.
fn write(
    blocks: Blocks,
    srgb: bool,
    (width, height): (u32, u32),
    faces: u32,
    levels: &[Vec<u8>],
) -> Option<Vec<u8>> {
    let descriptor = data_format_descriptor(blocks, srgb)?;
    let descriptor_at = HEADER + levels.len() * LEVEL_ENTRY;
    // What a pixel of every format here is aligned to.
    let mut at = (descriptor_at + descriptor.len()).next_multiple_of(8);
    let mut file =
        Vec::with_capacity(at + levels.iter().map(|level| level.len() + 8).sum::<usize>());
    file.extend_from_slice(b"\xABKTX 20\xBB\r\n\x1A\n");
    for field in [
        blocks.pixels_vk_format(srgb),
        u32::try_from(blocks.pixel().1).ok()?,
        width,
        height,
        0,
        0,
        faces,
        u32::try_from(levels.len()).ok()?,
        0,
        u32::try_from(descriptor_at).ok()?,
        u32::try_from(descriptor.len()).ok()?,
        0,
        0,
        // No data shared by the levels, whose place and length are 64-bit.
        0,
        0,
        0,
        0,
    ] {
        file.extend_from_slice(&field.to_le_bytes());
    }
    // The smallest level comes first in the file, the largest in the index.
    let mut places = Vec::with_capacity(levels.len());
    for level in levels.iter().rev() {
        places.push(at as u64);
        at = (at + level.len()).next_multiple_of(8);
    }
    for (place, level) in places.iter().rev().zip(levels) {
        for field in [*place, level.len() as u64, level.len() as u64] {
            file.extend_from_slice(&field.to_le_bytes());
        }
    }
    file.extend_from_slice(&descriptor);
    for level in levels.iter().rev() {
        file.resize(file.len().next_multiple_of(8), 0);
        file.extend_from_slice(level);
    }
    Some(file)
}

/// What a KTX2 file says of its pixels: one sample for each channel.
fn data_format_descriptor(blocks: Blocks, srgb: bool) -> Option<Vec<u8>> {
    let (channels, channel_bytes) = blocks.pixel();
    let block = 24 + 16 * channels;
    let mut descriptor = Vec::with_capacity(4 + block);
    descriptor.extend_from_slice(&u32::try_from(4 + block).ok()?.to_le_bytes());
    descriptor.extend_from_slice(&[0; 4]);
    descriptor.extend_from_slice(&2_u16.to_le_bytes());
    descriptor.extend_from_slice(&u16::try_from(block).ok()?.to_le_bytes());
    // Red, green, blue and alpha; BT.709; sRGB or linear; straight alpha; a "block" of one pixel.
    descriptor.extend_from_slice(&[1, 1, if srgb { 2 } else { 1 }, 0, 0, 0, 0, 0]);
    descriptor.extend_from_slice(&[u8::try_from(channels * channel_bytes).ok()?, 0, 0, 0]);
    descriptor.extend_from_slice(&[0; 4]);
    let bits = channel_bytes * 8;
    let (lower, upper) = match blocks {
        Blocks::Bc6hUfloat => ((-1.0_f32).to_bits(), 1.0_f32.to_bits()),
        Blocks::Bc1 | Blocks::Bc3 | Blocks::Bc5 | Blocks::Bc7 => (0, 255),
    };
    for channel in 0..channels {
        descriptor.extend_from_slice(&u16::try_from(channel * bits).ok()?.to_le_bytes());
        descriptor.push(u8::try_from(bits - 1).ok()?);
        let mut kind = if channel == 3 {
            // Alpha, which is never sRGB.
            if srgb { 15 | 0x10 } else { 15 }
        } else {
            u8::try_from(channel).ok()?
        };
        if matches!(blocks, Blocks::Bc6hUfloat) {
            // Signed, and floating point.
            kind |= 0xC0;
        }
        descriptor.push(kind);
        descriptor.extend_from_slice(&[0; 4]);
        descriptor.extend_from_slice(&lower.to_le_bytes());
        descriptor.extend_from_slice(&upper.to_le_bytes());
    }
    Some(descriptor)
}

fn fields<const COUNT: usize>(file: &[u8], at: usize) -> Option<[u32; COUNT]> {
    let mut found = [0; COUNT];
    for (field, bytes) in found
        .iter_mut()
        .zip(file.get(at..at + COUNT * 4)?.as_chunks::<4>().0)
    {
        *field = u32::from_le_bytes(*bytes);
    }
    Some(found)
}

fn long(file: &[u8], at: usize) -> Option<u64> {
    let bytes = file.get(at..at + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use bevy::image::{CompressedImageFormats, Image, ktx2_buffer_to_image};
    use wgpu_types::TextureFormat;

    use super::*;

    /// A file as the converters write it, every level full of `block`.
    fn file(vk_format: u32, block: &[u8], size: (u32, u32), faces: u32, levels: u32) -> Vec<u8> {
        let mut file = b"\xABKTX 20\xBB\r\n\x1A\n".to_vec();
        for field in [vk_format, 1, size.0, size.1, 0, 0, faces, levels, 0] {
            file.extend_from_slice(&field.to_le_bytes());
        }
        file.resize(HEADER + levels as usize * LEVEL_ENTRY, 0);
        for level in 0..levels {
            let count =
                (size.0 >> level).max(1).div_ceil(4) * (size.1 >> level).max(1).div_ceil(4) * faces;
            let entry = HEADER + level as usize * LEVEL_ENTRY;
            let (start, length) = (file.len() as u64, u64::from(count) * block.len() as u64);
            file[entry..entry + 8].copy_from_slice(&start.to_le_bytes());
            file[entry + 8..entry + 16].copy_from_slice(&length.to_le_bytes());
            file.extend(block.repeat(count as usize));
        }
        file
    }

    /// What Bevy makes of it on a GPU that samples no compressed format.
    fn load(file: &[u8], full_size: bool, srgb: bool) -> Image {
        let decoded = decode_blocks(file, full_size).unwrap();
        ktx2_buffer_to_image(&decoded, CompressedImageFormats::NONE, srgb).unwrap()
    }

    /// Red in RGB565, for every pixel.
    const RED: [u8; 8] = [0x00, 0xF8, 0x00, 0xF8, 0, 0, 0, 0];

    #[test]
    fn colours_load_without_bc() {
        let image = load(&file(134, &RED, (16, 8), 1, 5), true, true);
        assert_eq!(
            image.texture_descriptor.format,
            TextureFormat::Rgba8UnormSrgb
        );
        assert_eq!((image.width(), image.height()), (16, 8));
        assert_eq!(image.texture_descriptor.mip_level_count, 5);
        let data = image.data.unwrap();
        // 16×8, 8×4, 4×2, 2×1 and 1×1: smaller levels are less than a block.
        assert_eq!(data.len(), (128 + 32 + 8 + 2 + 1) * 4);
        assert!(
            data.as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [255, 0, 0, 255])
        );
    }

    #[test]
    fn normals_keep_two_channels() {
        // Each half: two ends, then every pixel at the first.
        let block = [128, 0, 0, 0, 0, 0, 0, 0, 64, 0, 0, 0, 0, 0, 0, 0];
        let image = load(&file(141, &block, (8, 8), 1, 1), true, false);
        assert_eq!(image.texture_descriptor.format, TextureFormat::Rg8Unorm);
        assert_eq!(image.data.unwrap(), [128, 64].repeat(64));
    }

    #[test]
    fn a_sky_keeps_its_six_faces() {
        let image = load(&file(143, &[0; 16], (8, 8), 6, 2), true, false);
        assert_eq!(image.texture_descriptor.format, TextureFormat::Rgba16Float);
        assert_eq!(image.texture_descriptor.size.depth_or_array_layers, 6);
        let data = image.data.unwrap();
        assert_eq!(data.len(), (64 + 16) * 6 * 8);
        assert!(
            data.as_chunks::<8>()
                .0
                .iter()
                .all(|pixel| pixel[6..] == [0x00, 0x3C])
        );
    }

    #[test]
    fn past_the_budget_the_largest_levels_are_left_out() {
        let image = load(&file(134, &RED, (512, 512), 1, 10), false, true);
        assert_eq!((image.width(), image.height()), (256, 256));
        assert_eq!(image.texture_descriptor.mip_level_count, 9);
        // One level is all there is of it.
        let image = load(&file(134, &RED, (512, 512), 1, 1), false, true);
        assert_eq!(image.width(), 512);
    }

    #[test]
    fn the_rest_is_read_as_it_is() {
        assert!(decode_blocks(b"not a texture", true).is_none());
        // A baked probe: floats in three dimensions.
        assert!(decode_blocks(&file(97, &[0; 8], (4, 4), 1, 1), true).is_none());
        let mut cut = file(134, &RED, (16, 16), 1, 1);
        cut.truncate(cut.len() - 1);
        assert!(decode_blocks(&cut, true).is_none());
    }
}
