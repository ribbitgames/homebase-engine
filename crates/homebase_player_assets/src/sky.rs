//! The scene's sky from its raw file: an equirectangular HDR turned into the cubemap Bevy's
//! skybox and environment light take. In the browser the sky arrives converted instead.

use alloc::vec::Vec;

use bevy::asset::RenderAssetUsages;
use bevy::image::Image;
use bevy::render::render_resource::{
    Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
};
use homebase_content_sky::cube_faces_from_equirect;

/// Decodes an equirectangular Radiance HDR and resamples it into a cubemap of `face` pixels a
/// side.
///
/// # Errors
///
/// When the bytes are not a Radiance HDR.
pub fn cubemap_from_equirect(hdr: &[u8], face: u32) -> Result<Image, image::ImageError> {
    let source = image::load_from_memory_with_format(hdr, image::ImageFormat::Hdr)?.into_rgb32f();
    let (width, height) = source.dimensions();
    let pixels: Vec<[f32; 3]> = source.pixels().map(|pixel| pixel.0).collect();
    let mut data = Vec::with_capacity((face * face * 6 * 8) as usize);
    for colour in cube_faces_from_equirect(&pixels, width, height, face) {
        for channel in [colour[0], colour[1], colour[2], 1.0] {
            data.extend_from_slice(&half_bits(channel).to_le_bytes());
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: face,
            height: face,
            depth_or_array_layers: 6,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..Default::default()
    });
    Ok(image)
}

/// An `f32` as IEEE half-precision bits, rounding toward zero and clamping to the largest half.
const fn half_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = bits & 0x007f_ffff;
    if value.is_nan() {
        return 0x7e00;
    }
    if exponent <= 0 {
        if exponent < -10 {
            return sign;
        }
        let full = mantissa | 0x0080_0000;
        return sign | (full >> (14 - exponent)) as u16;
    }
    if exponent >= 31 {
        return sign | 0x7bff;
    }
    sign | ((exponent as u16) << 10) | (mantissa >> 13) as u16
}

#[cfg(test)]
mod tests {
    use super::half_bits;

    #[test]
    fn halves_match_known_values() {
        assert_eq!(half_bits(1.0), 0x3c00);
        assert_eq!(half_bits(-2.0), 0xc000);
        assert_eq!(half_bits(0.5), 0x3800);
        assert_eq!(half_bits(65504.0), 0x7bff);
        assert_eq!(half_bits(1.0e9), 0x7bff);
        assert_eq!(half_bits(0.0), 0);
    }
}
