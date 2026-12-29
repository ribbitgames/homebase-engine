use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};

use bevy::prelude::*;
use homebase_camera_pose::CameraPose;
use homebase_player_camera::StartCamera;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;

/// Asked for by the page; applied to virtual time on the next frame.
static PAUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Where the camera is now, as `window.homebaseCamera()` answers.
    static CAMERA: Cell<Option<CameraPose>> = const { Cell::new(None) };
}

/// Pauses or resumes the game: animations, characters and anything else on virtual time.
#[wasm_bindgen]
pub fn feedback_pause(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

/// The view the page's address names, if it names one (`?camera=`, a [`CameraPose`]).
#[must_use]
pub fn start_camera() -> Option<StartCamera> {
    let search = web_sys::window()?.location().search().ok()?;
    let camera = web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get(CameraPose::PARAMETER)?;
    CameraPose::decode(&camera).map(|camera| StartCamera {
        translation: Vec3::from_array(camera.translation),
        rotation: Quat::from_array(camera.rotation).normalize(),
        fov_y: camera.fov_y,
    })
}

/// Answers the page's F8 script.
pub struct PagePlugin;

impl Plugin for PagePlugin {
    fn build(&self, app: &mut App) {
        export_camera();
        app.add_systems(Update, apply_pause)
            .add_systems(PostUpdate, keep_camera.after(TransformSystems::Propagate));
    }
}

fn apply_pause(mut asked: Local<'_, bool>, mut time: ResMut<'_, Time<Virtual>>) {
    let paused = PAUSED.load(Ordering::Relaxed);
    // Only when the page changes its mind: a game may pause itself too.
    if paused != *asked {
        *asked = paused;
        if paused {
            time.pause();
        } else {
            time.unpause();
        }
    }
}

/// Lets the page around read where the camera is: `window.homebaseCamera()` answers its pose
/// as JSON ([`CameraPose`]), or `null` before the scene's camera is placed. A whiteboard
/// keeps it with a paused game's picture, and links carry it as `?camera=`.
fn export_camera() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let read = Closure::<dyn Fn() -> JsValue>::new(|| {
        CAMERA
            .get()
            .and_then(|camera| serde_json::to_string(&camera).ok())
            .map_or(JsValue::NULL, |json| JsValue::from_str(&json))
    });
    // Without it the page only lacks the pose; the game plays the same.
    let _set = js_sys::Reflect::set(&window, &"homebaseCamera".into(), read.as_ref());
    // Lives as long as the page.
    read.forget();
}

/// Keeps [`CAMERA`] current, writing only when the camera moved.
fn keep_camera(
    cameras: Query<
        '_,
        '_,
        (&GlobalTransform, &Projection),
        (With<Camera3d>, Changed<GlobalTransform>),
    >,
) {
    for (place, projection) in &cameras {
        let Projection::Perspective(perspective) = projection else {
            continue;
        };
        let place = place.compute_transform();
        CAMERA.set(Some(CameraPose {
            translation: place.translation.to_array(),
            rotation: place.rotation.to_array(),
            fov_y: perspective.fov,
        }));
    }
}
