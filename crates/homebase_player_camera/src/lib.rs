//! What playing a scene adds to spawning it, the same in a window and in the browser: the scene's
//! camera with its exposure and post-processing, the sky, a free camera to walk with, and the
//! camera's recorded path.
//!
//! Fly with WASD, Q and E, and the mouse while the left button is held. P plays the camera's
//! recorded path.

use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::camera::{Exposure, Hdr};
use bevy::camera_controller::free_camera::{FreeCamera, FreeCameraPlugin};
use bevy::core_pipeline::prepass::{DepthPrepass, MotionVectorPrepass, NormalPrepass};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::light::{AmbientLight, GeneratedEnvironmentMapLight, Skybox};
use bevy::pbr::{ScreenSpaceAmbientOcclusion, ScreenSpaceTransmission};
use bevy::post_process::bloom::Bloom;
use bevy::prelude::*;
use bevy::render::camera::TemporalJitter;
use homebase_player_assets::Sky;
use homebase_player_scene::AssetFiles;
use homebase_player_scene::{
    NITS_PER_BLENDER_UNIT, ProjectScene, ProjectScenePlugin, SceneCamera, SceneSettings,
};

use homebase_content::formats::PlayedAs;

/// Overrides of what the scene file says.
#[derive(Resource, Clone, Copy, Default)]
pub struct PlayerOptions {
    /// Exposure as EV100; the scene's own, else Blender's, when `None`.
    pub ev100: Option<f32>,
    /// FXAA without prepasses instead of TAA and SSAO: the cheapest camera.
    pub fxaa: bool,
    /// No tonemapping, dithering or bloom, to measure light against Cycles rendered with the
    /// Standard view (`tools/import/render_project.py`).
    pub linear: bool,
    /// Where the camera starts instead of the scene's own: a link's `?camera=`, "jump to
    /// this moment".
    pub start: Option<StartCamera>,
    /// Whether the keys and the mouse leave the camera alone: a game moves it.
    pub still: bool,
}

/// A camera pose to start from, in the world (y up): where it stands, where it looks, and its
/// vertical field of view in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StartCamera {
    pub translation: Vec3,
    pub rotation: Quat,
    pub fov_y: f32,
}

/// Spawns the scene and looks at it through its camera.
pub struct PlayerPlugin;

impl Plugin for PlayerPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((FreeCameraPlugin, ProjectScenePlugin))
            // Light comes from the scene's lights, sky and probes only; Bevy's default ambient
            // light would add 80 cd/m² everywhere on top of them. A scene may set its own.
            .insert_resource(GlobalAmbientLight::NONE)
            .init_resource::<PlayerOptions>()
            .init_resource::<CameraReady>()
            .init_resource::<PathPlayback>()
            .add_systems(Update, (set_up_camera, show_sky, play_path));
    }
}

/// Whether the camera has been set up.
#[derive(Resource, Default)]
struct CameraReady(bool);

/// A camera waiting for the scene's sky: raw, resampled as it loads, or converted already.
#[derive(Component)]
enum PendingSky {
    Raw(Handle<Sky>),
    Converted(Handle<Image>),
}

/// Time along the camera's path while it plays.
#[derive(Resource, Default)]
struct PathPlayback(Option<f32>);

/// Once every entity file is read, so the scene's camera is known, looks through it.
fn set_up_camera(
    mut commands: Commands<'_, '_>,
    settings: Res<'_, SceneSettings>,
    project: Res<'_, ProjectScene>,
    options: Res<'_, PlayerOptions>,
    assets: Res<'_, AssetServer>,
    files: Res<'_, AssetFiles>,
    mut cameras: Query<'_, '_, &mut SceneCamera>,
    hierarchy: Query<'_, '_, (&Transform, Option<&ChildOf>)>,
    windows: Query<'_, '_, &Window>,
    mut ready: ResMut<'_, CameraReady>,
) {
    if ready.0 || !settings.ready {
        return;
    }
    ready.0 = true;
    let aspect = windows
        .iter()
        .next()
        .map_or(16.0 / 9.0, |window| window.width() / window.height());
    let camera = settings
        .camera
        .unwrap_or_else(|| commands.spawn(Transform::from_xyz(0.0, 2.0, 8.0)).id());
    // The free camera rebuilds the camera's own rotation from yaw and pitch, with no roll, so the
    // camera hangs from the world: a parent's turn (the Bistro's camera group turns Z up into Y
    // up) would otherwise become a roll on the first drag. Its path moves to world space with it.
    let parent = hierarchy
        .get(camera)
        .ok()
        .and_then(|(_, child_of)| child_of)
        .map_or(Transform::IDENTITY, |child_of| {
            world_transform(child_of.parent(), &hierarchy)
        });
    if let Ok(mut scene_camera) = cameras.get_mut(camera) {
        for key in &mut scene_camera.path {
            let world = parent.mul_transform(Transform {
                translation: Vec3::new(key[1], key[2], key[3]),
                rotation: Quat::from_xyzw(key[4], key[5], key[6], key[7]),
                ..default()
            });
            key[1..4].copy_from_slice(&world.translation.to_array());
            key[4..8].copy_from_slice(&world.rotation.to_array());
        }
    }
    let own = hierarchy
        .get(camera)
        .map_or(Transform::IDENTITY, |(transform, _)| *transform);
    let lens = cameras.get(camera).ok();
    let mut entity = commands.entity(camera);
    entity.remove::<ChildOf>().insert((
        options.start.map_or_else(
            || parent.mul_transform(own).with_scale(Vec3::ONE),
            |start| Transform::from_translation(start.translation).with_rotation(start.rotation),
        ),
        Camera3d::default(),
        Hdr,
        Projection::Perspective(PerspectiveProjection {
            fov: options.start.map_or_else(
                || lens.map_or(0.8, |lens| vertical_fov(lens.horizontal_fov, aspect)),
                |start| start.fov_y,
            ),
            near: lens.map_or(0.05, |lens| lens.near.max(0.01)),
            far: lens.map_or(1000.0, |lens| lens.far),
            ..default()
        }),
        Exposure {
            ev100: options
                .ev100
                .or(settings.file.ev100)
                .unwrap_or(Exposure::BLENDER.ev100),
        },
        if options.linear {
            Tonemapping::None
        } else {
            Tonemapping::AgX
        },
        Msaa::Off,
        TemporalAntiAliasing::default(),
        ScreenSpaceAmbientOcclusion::default(),
        // Glass refracts what is on screen; without this it refracts the sky's cubemap only.
        ScreenSpaceTransmission::default(),
    ));
    if !options.still {
        entity.insert(FreeCamera {
            walk_speed: 3.0,
            run_speed: 12.0,
            ..default()
        });
    }
    if options.linear {
        entity.insert(DebandDither::Disabled);
    } else {
        entity.insert(Bloom::NATURAL);
    }
    if options.fxaa {
        entity
            .remove::<(
                TemporalAntiAliasing,
                TemporalJitter,
                ScreenSpaceAmbientOcclusion,
            )>()
            .remove::<(DepthPrepass, NormalPrepass, MotionVectorPrepass)>()
            .insert(Fxaa::default());
    }
    if let Some(brightness) = settings.file.ambient {
        entity.insert(AmbientLight {
            brightness,
            ..default()
        });
    }
    if let Some(sky) = settings.file.sky {
        let path = files.played_or_missing(sky, PlayedAs::Texture);
        entity.insert(if project.converted {
            PendingSky::Converted(assets.load(path))
        } else {
            PendingSky::Raw(assets.load(path))
        });
    }
}

/// Lights the scene with its sky, and shows it behind, once it is resampled.
fn show_sky(
    mut commands: Commands<'_, '_>,
    cameras: Query<'_, '_, (Entity, &PendingSky)>,
    skies: Res<'_, Assets<Sky>>,
    assets: Res<'_, AssetServer>,
    settings: Res<'_, SceneSettings>,
) {
    for (camera, pending) in &cameras {
        let image = match pending {
            PendingSky::Raw(handle) => match skies.get(handle) {
                Some(Sky(image)) => image,
                None => continue,
            },
            PendingSky::Converted(handle) if assets.is_loaded(handle) => handle,
            PendingSky::Converted(_) => continue,
        };
        let brightness = settings.file.sky_intensity.unwrap_or(1.0) * NITS_PER_BLENDER_UNIT;
        commands.entity(camera).remove::<PendingSky>().insert((
            Skybox {
                image: Some(image.clone()),
                brightness,
                ..default()
            },
            GeneratedEnvironmentMapLight {
                environment_map: image.clone(),
                intensity: brightness,
                ..default()
            },
        ));
    }
}

/// Where an entity is in the world, from its own transform and its parents'.
fn world_transform(
    entity: Entity,
    hierarchy: &Query<'_, '_, (&Transform, Option<&ChildOf>)>,
) -> Transform {
    let mut world = Transform::IDENTITY;
    let mut next = Some(entity);
    while let Some(current) = next {
        let Ok((transform, child_of)) = hierarchy.get(current) else {
            break;
        };
        world = transform.mul_transform(world);
        next = child_of.map(ChildOf::parent);
    }
    world
}

/// The vertical field of view that shows `horizontal` across a frame of this aspect.
fn vertical_fov(horizontal: f32, aspect: f32) -> f32 {
    2.0 * ((horizontal / 2.0).tan() / aspect).atan()
}

fn play_path(
    options: Res<'_, PlayerOptions>,
    keys: Res<'_, ButtonInput<KeyCode>>,
    time: Res<'_, Time>,
    mut playback: ResMut<'_, PathPlayback>,
    mut cameras: Query<'_, '_, (&SceneCamera, &mut Transform)>,
) {
    if !options.still && keys.just_pressed(KeyCode::KeyP) {
        playback.0 = if playback.0.is_some() {
            None
        } else {
            Some(0.0)
        };
    }
    let Some(elapsed) = playback.0.as_mut() else {
        return;
    };
    *elapsed += time.delta_secs();
    for (camera, mut transform) in &mut cameras {
        let Some(key) = camera
            .path
            .iter()
            .find(|key| key[0] >= *elapsed)
            .or_else(|| camera.path.last())
        else {
            continue;
        };
        transform.translation = Vec3::new(key[1], key[2], key[3]);
        transform.rotation = Quat::from_xyzw(key[4], key[5], key[6], key[7]);
    }
}

#[cfg(test)]
mod tests {
    use core::f32::consts::FRAC_1_SQRT_2;

    use bevy::prelude::*;

    /// What Bevy's free camera does to a rotation as it starts turning: yaw and pitch kept, roll
    /// dropped (`bevy_camera_controller`'s `run_freecamera_controller`).
    fn free_camera_rebuild(rotation: Quat) -> Quat {
        let (yaw, pitch, _roll) = rotation.to_euler(EulerRot::YXZ);
        Quat::from_euler(EulerRot::ZYX, 0.0, yaw, pitch)
    }

    #[test]
    fn the_bistro_camera_stays_upright_once_it_hangs_from_the_world() {
        // The interior's camera and the camera group it hangs from, as the import wrote them.
        let group =
            Transform::from_rotation(Quat::from_xyzw(FRAC_1_SQRT_2, 0.0, 0.0, FRAC_1_SQRT_2));
        let camera = Transform::from_rotation(
            Quat::from_xyzw(-0.537_712, -0.479_084, 0.461_53, 0.518_01).normalize(),
        );
        // Under its group, the free camera drops the group's turn: the view tips onto its side.
        let local = camera.rotation;
        assert!(free_camera_rebuild(local).angle_between(local) > 1.4);
        // In the world, the camera has no roll for it to drop.
        let world = group.mul_transform(camera).rotation;
        assert!(free_camera_rebuild(world).angle_between(world) < 0.01);
    }
}
