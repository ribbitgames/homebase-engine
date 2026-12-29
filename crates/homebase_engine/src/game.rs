use std::path::PathBuf;

use bevy::asset::AssetMetaCheck;
use bevy::prelude::*;
use homebase_player_camera::{PlayerOptions, PlayerPlugin, StartCamera};
use homebase_player_scene::{CharacterPlugin, NpcPlugin, ProbesPlugin, ProjectScene};

/// A game about to start.
#[derive(Debug, Clone)]
pub struct Game {
    title: String,
    scene: Option<String>,
    fly: bool,
}

/// Where the game's files are.
pub struct Files {
    /// The game's folder; `None` in a browser, where everything comes from Homebase.
    pub root: Option<PathBuf>,
    /// Where the scene's camera starts instead of its own place: the moment a link is to.
    pub start: Option<StartCamera>,
}

impl Game {
    #[must_use]
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            scene: None,
            fly: false,
        }
    }

    /// The scene it opens, `scenes/<name>.scene.json`, seen through the scene's own camera. Its cells come
    /// and go as the camera moves. Without one the game spawns all it shows, its camera included.
    #[must_use]
    pub fn scene(mut self, name: &str) -> Self {
        self.scene = Some(name.to_owned());
        self
    }

    /// Lets whoever plays fly the scene's camera, with WASD, Q, E and the mouse. Otherwise only the game's
    /// systems move it.
    #[must_use]
    pub const fn fly(mut self) -> Self {
        self.fly = true;
        self
    }

    /// Starts the game, once `build` has added its systems and plugins. In a browser it returns at once.
    pub fn run(self, build: impl FnOnce(&mut App) + 'static) {
        #[cfg(target_arch = "wasm32")]
        crate::page::run(self, build);
        #[cfg(not(target_arch = "wasm32"))]
        crate::folder::run(self, build);
    }

    /// Adds the window, the scene and the game to an app whose asset sources are registered.
    pub(crate) fn play(self, mut app: App, files: Files, build: impl FnOnce(&mut App)) {
        app.add_plugins(
            DefaultPlugins
                .set(AssetPlugin {
                    file_path: files
                        .root
                        .as_deref()
                        .map_or_else(String::new, |root| root.to_string_lossy().into_owned()),
                    // Projects carry no `.meta` files, and Homebase has none to give.
                    meta_check: AssetMetaCheck::Never,
                    ..default()
                })
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: self.title,
                        // In a browser: as large as the page, and its keys do not scroll it.
                        fit_canvas_to_parent: true,
                        prevent_default_event_handling: true,
                        ..default()
                    }),
                    ..default()
                }),
        );
        if let Some(scene) = self.scene {
            app.insert_resource(ProjectScene {
                converted: files.root.is_none(),
                root: files.root,
                scene,
            })
            .insert_resource(PlayerOptions {
                still: !self.fly,
                start: files.start,
                ..PlayerOptions::default()
            })
            .add_plugins((PlayerPlugin, CharacterPlugin, NpcPlugin, ProbesPlugin));
        }
        build(&mut app);
        app.run();
    }
}
