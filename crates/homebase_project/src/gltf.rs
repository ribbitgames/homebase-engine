//! What a scene's cells need to know of a glTF mesh: the names of its materials, read from its
//! JSON alone, never its buffers.

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize)]
struct GltfMaterials {
    #[serde(default)]
    materials: Vec<GltfMaterial>,
}

#[derive(Deserialize)]
struct GltfMaterial {
    name: Option<String>,
}

/// The JSON of a GLB, whose first chunk it is, or of a `.gltf`, which is all JSON.
///
/// # Errors
///
/// A GLB too short for its header or its JSON, or whose first chunk is not JSON.
pub fn gltf_json(bytes: &[u8]) -> Result<&[u8], String> {
    if !bytes.starts_with(b"glTF") {
        return Ok(bytes);
    }
    let length = bytes
        .get(12..16)
        .and_then(|length| <[u8; 4]>::try_from(length).ok())
        .map(u32::from_le_bytes)
        .ok_or("a GLB too short for its header")?;
    if bytes.get(16..20) != Some(b"JSON".as_slice()) {
        return Err("a GLB whose first chunk is not JSON".to_owned());
    }
    let end = usize::try_from(length).map_or(usize::MAX, |length| length.saturating_add(20));
    bytes
        .get(20..end)
        .ok_or_else(|| "a GLB shorter than its JSON".to_owned())
}

/// The names of the materials in a glTF's JSON, or a GLB's.
///
/// # Errors
///
/// It is not a GLB or glTF JSON.
pub fn material_names(gltf: &[u8]) -> Result<Vec<String>, String> {
    let json: GltfMaterials =
        serde_json::from_slice(gltf_json(gltf)?).map_err(|error| error.to_string())?;
    Ok(json
        .materials
        .into_iter()
        .filter_map(|material| material.name)
        .collect())
}

/// The names of the materials of a mesh on disk, reading a GLB's header and JSON only.
///
/// # Errors
///
/// The file could not be read, or is not a GLB or glTF JSON.
pub fn material_names_on_disk(path: &Path) -> Result<Vec<String>, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut header = [0; 20];
    let read = |file: &mut File, buffer: &mut [u8]| -> io::Result<()> { file.read_exact(buffer) };
    read(&mut file, &mut header).map_err(|error| error.to_string())?;
    if !header.starts_with(b"glTF") {
        return material_names(&std::fs::read(path).map_err(|error| error.to_string())?);
    }
    let length = header
        .get(12..16)
        .and_then(|length| <[u8; 4]>::try_from(length).ok())
        .map_or(0, u32::from_le_bytes);
    let mut json = vec![0; usize::try_from(length).unwrap_or_default()];
    read(&mut file, &mut json).map_err(|error| error.to_string())?;
    let mut bytes = header.to_vec();
    bytes.extend_from_slice(&json);
    material_names(&bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::material_names;

    /// A GLB holding only its JSON chunk.
    pub fn glb(json: &str) -> Vec<u8> {
        let mut json = json.as_bytes().to_vec();
        json.resize(json.len().next_multiple_of(4), b' ');
        let length = u32::try_from(json.len()).unwrap();
        let mut bytes = b"glTF".to_vec();
        bytes.extend_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&(length + 20).to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&json);
        bytes
    }

    #[test]
    fn a_meshs_materials_are_read_from_its_json() {
        let json = r#"{"materials": [{"name": "glass"}, {}, {"name": "chrome"}]}"#;
        assert_eq!(material_names(&glb(json)).unwrap(), ["glass", "chrome"]);
        assert_eq!(
            material_names(json.as_bytes()).unwrap(),
            ["glass", "chrome"]
        );
        assert!(material_names(b"glTF").is_err());
    }
}
