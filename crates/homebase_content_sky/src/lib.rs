//! A scene's sky as a cubemap, the layout the skybox and the environment light take.
//!
//! The sky converter and the native player, which reads raw files, share it so both show the
//! same sky.

use core::f32::consts::{PI, TAU};

/// Resamples an equirectangular image into six square faces of `face` pixels a side.
///
/// The image is linear RGB, `width` × `height` pixels row by row. Faces come in wgpu's order
/// +X −X +Y −Y +Z −Z, each row by row; each texel is the mean of a 2×2 grid of samples.
pub fn cube_faces_from_equirect(
    pixels: &[[f32; 3]],
    width: u32,
    height: u32,
    face: u32,
) -> Vec<[f32; 3]> {
    let mut faces = Vec::with_capacity((face * face * 6) as usize);
    for side in 0..6 {
        for row in 0..face {
            for column in 0..face {
                faces.push(texel(pixels, width, height, side, column, row, face));
            }
        }
    }
    faces
}

fn texel(
    pixels: &[[f32; 3]],
    width: u32,
    height: u32,
    side: u32,
    column: u32,
    row: u32,
    face: u32,
) -> [f32; 3] {
    const SAMPLES: u32 = 2;
    let mut sum = [0.0_f32; 3];
    for sample in 0..SAMPLES * SAMPLES {
        let step = |index: u32, offset: u32| {
            ((index * SAMPLES + offset) as f32 + 0.5) / (face * SAMPLES) as f32
        };
        let u = step(column, sample % SAMPLES).mul_add(2.0, -1.0);
        let v = step(row, sample / SAMPLES).mul_add(2.0, -1.0);
        // Cube faces are addressed left-handed: world Z is the face's −Z.
        let [right, up, forward] = face_direction(side, u, v);
        let length = forward
            .mul_add(forward, right.mul_add(right, up * up))
            .sqrt();
        // Blender's mapping, so the sky matches its renders: u = atan2(z, x) / 2π + ½ with Y up.
        let longitude = (-forward / length).atan2(right / length);
        let latitude = (up / length).clamp(-1.0, 1.0).asin();
        let column = (((longitude / TAU + 0.5) * width as f32) as u32).min(width - 1);
        let row = (((0.5 - latitude / PI) * height as f32) as u32).min(height - 1);
        let pixel = pixels
            .get((row * width + column) as usize)
            .copied()
            .unwrap_or_default();
        sum = [sum[0] + pixel[0], sum[1] + pixel[1], sum[2] + pixel[2]];
    }
    let count = (SAMPLES * SAMPLES) as f32;
    [sum[0] / count, sum[1] / count, sum[2] / count]
}

/// The direction through a point of a cube face, in wgpu's face order +X −X +Y −Y +Z −Z.
const fn face_direction(side: u32, u: f32, v: f32) -> [f32; 3] {
    match side {
        0 => [1.0, -v, -u],
        1 => [-1.0, -v, u],
        2 => [u, 1.0, v],
        3 => [u, -1.0, -v],
        4 => [u, -v, 1.0],
        _ => [-u, -v, -1.0],
    }
}

#[cfg(test)]
mod tests {
    use super::cube_faces_from_equirect;

    #[test]
    fn the_top_face_sees_the_top_row() {
        // Two rows: bright sky above, dark ground below.
        let pixels = [[4.0, 4.0, 4.0], [4.0, 4.0, 4.0], [0.0; 3], [0.0; 3]];
        let faces = cube_faces_from_equirect(&pixels, 2, 2, 4);
        assert_eq!(faces.len(), 4 * 4 * 6);
        let top = &faces[2 * 16..3 * 16];
        let bottom = &faces[3 * 16..4 * 16];
        assert!(top.iter().all(|texel| (texel[0] - 4.0).abs() < 1e-6));
        assert!(bottom.iter().all(|texel| texel[0].abs() < 1e-6));
    }
}
