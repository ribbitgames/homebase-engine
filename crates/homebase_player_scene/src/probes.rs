//! Baked light probes: the entities with an `irradiance_volume` or a `reflection_probe` get the
//! textures `tools/import/bake_probes.py` converted for them: from the `converted://` source
//! beside a checkout, or at `probes/<scene>/` in a published project, as the browser plays it.
//! Bevy turns irradiance volumes off on WebGPU (game engine decision 79), so the browser does not
//! fetch them: its preview is lit by the sky and the reflection probes, and waits on no bake.
//!
//! An irradiance volume gives every surface in its box the diffuse light Cycles found there,
//! bounces and sky occlusion included, in place of the sky's flat ambient light. A reflection
//! probe gives the surfaces in its box reflections of what is around them, not of the sky.

use alloc::format;
use alloc::string::String;

use uuid::Uuid;

use bevy::light::{GeneratedEnvironmentMapLight, IrradianceVolume, LightProbe};
use bevy::prelude::*;

use crate::project_scene::{NITS_PER_BLENDER_UNIT, ProjectScene};
use homebase_player_content::{CONVERTED_SOURCE, converted_folder};
use homebase_project::EntityFile;

/// An entity the bake gives a texture to; the textures are named by its GUID.
#[derive(Component)]
pub struct BakedProbe {
    guid: Uuid,
    irradiance: bool,
    reflection: bool,
}

impl BakedProbe {
    /// The probe an entity file asks for, if any.
    #[must_use]
    pub fn from_file(file: &EntityFile, guid: Uuid) -> Option<Self> {
        let irradiance = file.irradiance_volume.is_some();
        let reflection = file.reflection_probe.is_some();
        (irradiance || reflection).then_some(Self {
            guid,
            irradiance,
            reflection,
        })
    }
}

/// Loads the baked textures of new probes.
pub struct ProbesPlugin;

impl Plugin for ProbesPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, load_probes);
    }
}

fn load_probes(
    mut commands: Commands<'_, '_>,
    probes: Query<'_, '_, (Entity, &BakedProbe), Added<BakedProbe>>,
    project: Res<'_, ProjectScene>,
    assets: Res<'_, AssetServer>,
) {
    let scene = &project.scene;
    // Where the files are on disk, natively, to warn about a missing one before loading it.
    let folder = project.root.as_ref().map(|root| {
        if project.converted {
            root.join("probes").join(scene)
        } else {
            converted_folder(root).join("probes").join(scene)
        }
    });
    for (entity, probe) in &probes {
        let guid = probe.guid;
        let load = |kind: &str| -> Option<Handle<Image>> {
            let file = format!("{guid}.{kind}.ktx2");
            if folder
                .as_ref()
                .is_none_or(|folder| folder.join(&file).is_file())
            {
                let path: String = if project.converted {
                    format!("probes/{scene}/{file}")
                } else {
                    format!("{CONVERTED_SOURCE}://probes/{scene}/{file}")
                };
                Some(assets.load(path))
            } else {
                warn!("{guid} has no baked {kind}: run tools/import/bake_probes.py on {scene}");
                None
            }
        };
        if probe.irradiance
            && !cfg!(target_arch = "wasm32")
            && let Some(voxels) = load("irradiance")
        {
            commands.entity(entity).insert((
                LightProbe::default(),
                IrradianceVolume {
                    voxels,
                    intensity: NITS_PER_BLENDER_UNIT,
                    ..default()
                },
            ));
        }
        if probe.reflection
            && let Some(environment_map) = load("reflection")
        {
            commands.entity(entity).insert((
                LightProbe::default(),
                GeneratedEnvironmentMapLight {
                    environment_map,
                    intensity: NITS_PER_BLENDER_UNIT,
                    ..default()
                },
            ));
        }
    }
}
