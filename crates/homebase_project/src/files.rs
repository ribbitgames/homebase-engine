//! The files of a Homebase project, as people and agents edit them.
//!
//! `tools/import/split_fbx.py` writes them: a scene file, one file per entity, one per material.
//! Each type also derives rkyv, so the archives the player plays hold the same types
//! ([`crate::archive`]). Files refer to assets by [`AssetGuid`], never by path, so moving or
//! renaming an asset's file breaks nothing (game engine decision 93).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use std::path::Path;

use homebase_content::{AssetGuid, AssetPaths};
use rkyv::{Archive, Deserialize as FromArchive, Serialize};
use serde::Deserialize;

/// How a raw file refers to another asset: by its GUID, wherever its file lies (decision 93).
pub type AssetRef = AssetGuid;

/// `scenes/<scene>.scene.json`: what a scene needs besides its entities.
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct SceneFile {
    /// Equirectangular HDR sky.
    pub sky: Option<AssetGuid>,
    /// How bright the sky is, as the source renderer meant it.
    pub sky_intensity: Option<f32>,
    /// Factor on every emissive material in this scene.
    pub emissive_scale: Option<f32>,
    /// The GUID of the camera entity to start from.
    pub camera: Option<uuid::Uuid>,
    /// Exposure of the scene's view, as EV100; `play --ev100` overrides it.
    pub ev100: Option<f32>,
    /// Flat fill light in cd/m², none if absent: baked probes carry indirect light (decision 37).
    pub ambient: Option<f32>,
    /// The side of the square cells the scene streams in, in metres; none makes it one cell.
    pub cell_metres: Option<f32>,
}

/// `<ab>/<guid>.entity.json`: an entity's name, parent, transform and components.
///
/// The file is named by the entity's GUID, which references name, so a rename or a move breaks
/// nothing. `R` is how it refers to other assets: an [`AssetRef`] in the raw file, an index into
/// its cell's asset table in a cell archive.
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct EntityFile<R = AssetRef> {
    /// What people call it; not unique, and free to change.
    #[serde(default)]
    pub name: String,
    /// The GUID of the entity it hangs under; none at the top of its scene.
    pub parent: Option<uuid::Uuid>,
    /// Another scene, its file and the folder beside it, placed here as this entity's children:
    /// a prefab. A scene that ends up embedding itself is refused.
    pub scene: Option<R>,
    /// Relative to the parent entity, Y up, in metres.
    #[serde(default)]
    pub translation: [f32; 3],
    /// x, y, z, w.
    pub rotation: Option<[f32; 4]>,
    /// A negative x means mirrored.
    pub scale: Option<[f32; 3]>,
    /// A GLB; it names each of its materials by the material's GUID.
    pub mesh: Option<R>,
    /// A light at the entity's place, shining along its -Z.
    pub light: Option<LightComponent>,
    /// A camera at the entity's place, looking along its -Z.
    pub camera: Option<CameraComponent>,
    /// Diffuse light baked into a grid filling the entity's box: its scale, not turned.
    pub irradiance_volume: Option<IrradianceVolumeComponent>,
    /// Reflections baked from the entity's place, for the surfaces in its box.
    pub reflection_probe: Option<ReflectionProbeComponent>,
    /// A character at the entity's place, facing its +Z.
    pub character: Option<CharacterComponent<R>>,
    /// A path the entity walks; it replaces the entity's translation and rotation.
    pub path: Option<PathComponent>,
    /// What this copy of its prefab changes (`scene` above), by the changed entity's GUID in the
    /// prefab; inside a prefab of the prefab, the GUIDs from here down, joined by `/`. A copy
    /// further out wins over one further in.
    #[serde(default)]
    pub overrides: Overrides,
}

impl<R> EntityFile<R> {
    /// The same entity, referring to other assets through `to`: an [`AssetRef`] interned as an
    /// index into a cell's table, or an index resolved back.
    pub fn map_refs<S>(self, mut to: impl FnMut(R) -> S) -> EntityFile<S> {
        EntityFile {
            name: self.name,
            parent: self.parent,
            scene: self.scene.map(&mut to),
            translation: self.translation,
            rotation: self.rotation,
            scale: self.scale,
            mesh: self.mesh.map(&mut to),
            light: self.light,
            camera: self.camera,
            irradiance_volume: self.irradiance_volume,
            reflection_probe: self.reflection_probe,
            character: self.character.map(|character| CharacterComponent {
                file: to(character.file),
                idle: character.idle,
                walk: character.walk,
            }),
            path: self.path,
            overrides: self.overrides,
        }
    }
}

/// A prefab copy's changes, by GUID path inside the prefab.
pub type Overrides = BTreeMap<String, EntityOverride>;

/// The fields one copy of a prefab changes on one of its entities; the rest come from the prefab.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct EntityOverride {
    /// Relative to the parent entity, as in the prefab.
    pub translation: Option<[f32; 3]>,
    /// x, y, z, w.
    pub rotation: Option<[f32; 4]>,
    /// A negative x means mirrored.
    pub scale: Option<[f32; 3]>,
    /// The light, replaced whole.
    pub light: Option<LightComponent>,
}

/// A grid of ambient cubes; the bake fills it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Archive, Serialize, FromArchive)]
pub struct IrradianceVolumeComponent {
    /// Voxels along x, y and z.
    pub voxels: [u32; 3],
}

/// A cubemap; the bake renders it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Archive, Serialize, FromArchive)]
pub struct ReflectionProbeComponent {
    /// Pixels along a side of each face, a power of two.
    pub face: Option<u32>,
}

/// A light, in the units of the tool that made it.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct LightComponent {
    /// `point`, `spot`, `sun` or `area`.
    pub kind: String,
    /// Linear RGB.
    pub colour: [f32; 3],
    /// Power as Blender reads it: watts for point, spot and area lights, W/m² for the sun.
    pub watts: f32,
    /// Full cone angle of a spot light.
    pub cone_degrees: Option<f32>,
    /// Whether it casts shadows; lights placed in glowing fixtures do not.
    pub shadows: Option<bool>,
}

/// A perspective camera.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct CameraComponent {
    /// Horizontal field of view; the vertical one follows from the window's aspect.
    pub horizontal_fov_degrees: f32,
    /// Near clip distance.
    pub near: f32,
    /// Far clip distance.
    pub far: f32,
    /// A path the camera can fly.
    pub path: Option<CameraPath>,
}

/// Keys of a camera path: seconds, translation x y z, rotation x y z w.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct CameraPath {
    /// One key per frame of the source animation.
    pub keys: Vec<[f32; 8]>,
}

/// A skinned character, animated by the compressed clips of its character file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Archive, Serialize, FromArchive)]
pub struct CharacterComponent<R = AssetRef> {
    /// The character file.
    pub file: R,
    /// The clip it plays standing still.
    pub idle: String,
    /// The clip it plays walking a path; its speed keeps the feet planted.
    pub walk: Option<String>,
}

/// A path walked at a steady speed, in the space of the entity's parent, again and again.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct PathComponent {
    /// The points walked through, in order.
    pub points: Vec<PathPoint>,
    /// Whether the last point leads back to the first; otherwise the path is walked there and
    /// back.
    #[serde(default)]
    pub closed: bool,
    /// Walking speed. The walk clip plays at this speed over its own, so feet do not slide.
    pub metres_per_second: f32,
    /// Where along its timeline the walk starts, so walkers on one path keep apart.
    #[serde(default)]
    pub start_seconds: f32,
}

/// A point of a path.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct PathPoint {
    /// Y up, in metres; on the ground.
    pub point: [f32; 3],
    /// Seconds spent standing here on arriving.
    #[serde(default)]
    pub pause: f32,
}

/// A character file, `<name>.<guid>.character.json`, as `tools/import/import_character.py`
/// writes it.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct CharacterFile {
    /// The skinned GLB, its joints named as the clips' tracks.
    pub mesh: AssetGuid,
    /// Clips by name.
    pub clips: BTreeMap<String, ClipEntry>,
}

/// A clip of a character.
#[derive(Debug, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct ClipEntry {
    /// The raw clip, ACL's SJSON; the player loads what the converter made of it.
    pub file: AssetGuid,
    /// Duration.
    pub seconds: f32,
    /// For a clip walking on the spot, the speed of the planted foot.
    pub metres_per_second: Option<f32>,
}

/// A material file, `<name>.<guid>.material.json`.
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Archive, Serialize, FromArchive)]
pub struct MaterialFile {
    /// `opaque`, `mask` or `blend`.
    #[serde(default)]
    pub alpha: String,
    /// Linear RGB colour, multiplied with the colour texture if there is one.
    pub base_colour: Option<[f32; 3]>,
    /// sRGB colour texture; its alpha is opacity.
    pub base_color: Option<AssetGuid>,
    /// Occlusion in red, roughness in green, metalness in blue.
    pub occlusion_roughness_metal: Option<AssetGuid>,
    /// Normal map with DirectX's green (Y down).
    pub normal_directx: Option<AssetGuid>,
    /// sRGB emissive texture.
    pub emissive: Option<AssetGuid>,
    /// Linear RGB emitted colour.
    pub emissive_colour: Option<[f32; 3]>,
    /// Factor on the emitted colour.
    pub emissive_strength: Option<f32>,
    /// Draw both faces.
    #[serde(default)]
    pub double_sided: bool,
    /// Overrides the texture's roughness.
    pub roughness: Option<f32>,
    /// Overrides the texture's metalness.
    pub metallic: Option<f32>,
    /// Index of refraction.
    pub ior: Option<f32>,
    /// 1 for clear glass and liquids.
    pub specular_transmission: Option<f32>,
    /// How far light travels inside a transmissive volume, in metres: a glass wall's
    /// thickness, or a drink's width. Bevy absorbs and refracts over this distance.
    pub thickness: Option<f32>,
    /// Absorption coefficients of the volume, per metre, linear RGB.
    pub absorption_per_metre: Option<[f32; 3]>,
}

/// Every asset in a folder, by the GUID its file name carries. Converted files keep their raw
/// file's GUID, so a published folder lists the same way.
pub fn list_folder(root: &Path) -> AssetPaths {
    fn walk(folder: &Path, prefix: &str, files: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if prefix.is_empty() && name.starts_with('.') {
                continue;
            }
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(&entry.path(), &relative, files);
            } else {
                files.push(relative);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, "", &mut files);
    AssetPaths::from_paths(files.iter().map(String::as_str))
}
