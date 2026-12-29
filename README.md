# Homebase engine

The crates that games made in [Homebase](https://github.com/ribbitgames) build on, over
[Bevy](https://bevy.org). They stream a game as it is played: scenes come in cells as the camera moves, and
each mesh, texture and sound is downloaded only when something needs it, by the hash of its bytes, so what a
player already has is never downloaded again.

This is a copy. The crates are developed inside Homebase, which is private, and copied here with each change, so
pull requests can't be merged here. Comments that name `docs/` or a numbered decision mean documents that stay
there.

## Use

A game pins one commit, and the same patched Bevy crates:

```toml
[dependencies]
bevy = { version = "=0.20.1", default-features = false, features = ["3d"] }
homebase_engine = { git = "https://github.com/ribbitgames/homebase-engine", rev = "<commit>" }
```

Copy the `[patch.crates-io]` table of this repository's `Cargo.toml` too: Cargo only reads the one of the
program it builds.

```rust
use homebase_engine::Game;

fn main() {
    Game::new("Racer").scene("track").run(|app| {
        // Add the game's systems.
    });
}
```

`cargo run` plays the folder it runs in. In a browser a game needs Homebase, which converts its files and
serves them.

## License

MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)), as you prefer.
