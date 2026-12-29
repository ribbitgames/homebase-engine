//! Playing the files beside the game, in a window.

use bevy::prelude::*;
use homebase_player_content::CONVERTED_SOURCE;
use homebase_player_converting::converting_source;

use crate::game::{Files, Game};

/// Plays the folder it was started from, which `cargo run` makes the game's own.
pub fn run(game: Game, build: impl FnOnce(&mut App)) {
    let root = std::env::current_dir().unwrap_or_default();
    let mut app = App::new();
    match converting_source(&root) {
        Ok(source) => {
            app.register_asset_source(CONVERTED_SOURCE, source);
        }
        Err(error) => {
            eprintln!("{} could not be opened: {error:#}", root.display());
            return;
        }
    }
    let files = Files {
        root: Some(root),
        start: None,
    };
    game.play(app, files, build);
}
