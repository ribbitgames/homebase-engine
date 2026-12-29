//! Where a camera of a game stood: what links carry, captures keep and players start from.

use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Where a camera stood and looked: a moment of a game to come back to.
///
/// Its JSON is the shared one, `{"translation":[x,y,z],"rotation":[x,y,z,w],"fov_y":radians}`,
/// in the scene's world (y up), and a link carries it as `?camera=<base64url of that JSON>`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    pub translation: [f32; 3],
    /// A unit quaternion.
    pub rotation: [f32; 4],
    /// The vertical field of view, in radians.
    pub fov_y: f32,
}

impl CameraPose {
    /// The query parameter a link carries it in.
    pub const PARAMETER: &str = "camera";

    /// The pose as a link carries it: its JSON in base64url, unpadded.
    #[must_use]
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).unwrap_or_default();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
    }

    /// A pose from [`Self::encode`]'s form (padded or not), if it is a valid one.
    #[must_use]
    pub fn decode(text: &str) -> Option<Self> {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text.trim_end_matches('='))
            .ok()?;
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(Self::is_valid)
    }

    /// Finite numbers, a rotation that is a turn, and a field of view a camera can have.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let finite = self
            .translation
            .iter()
            .chain(&self.rotation)
            .chain(core::iter::once(&self.fov_y))
            .all(|value| value.is_finite());
        let length = self.rotation.iter().map(|value| value * value).sum::<f32>();
        finite && length > 0.5 && length < 1.5 && self.fov_y > 0.01 && self.fov_y < 3.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pose_travels_as_text_and_one_without_a_turn_is_refused() {
        let camera = CameraPose {
            translation: [1.5, 2.0, -3.25],
            rotation: [0.0, 0.382_683_4, 0.0, 0.923_879_5],
            fov_y: 0.8,
        };
        assert_eq!(CameraPose::decode(&camera.encode()), Some(camera));
        let still = CameraPose {
            rotation: [0.0; 4],
            ..camera
        };
        assert_eq!(CameraPose::decode(&still.encode()), None);
    }
}
