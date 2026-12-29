# Homebase engine

The crates that games made in [Homebase](https://github.com/ribbitgames) build on, over
[Bevy](https://bevy.org). They stream a game as it is played: scenes come in cells as the camera moves, and
each mesh, texture and sound is downloaded only when something needs it, by the hash of its bytes, so what a
player already has is never downloaded again.

Homebase itself is private and builds on these crates as games do, by commit. Comments that name `docs/` or a
numbered decision mean documents that stay there.

## Use

A game pins one commit, and the same patched Bevy crates. There are no numbered versions yet: the crates go to
crates.io once they are stable.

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

## Change

`sh check.sh` checks everything: formatting, lints for the desktop and the browser, and tests. It needs the
`wasm32-unknown-unknown` target. Run it before each push to `main`. Never rewrite `main`: games name its commits.

## License

MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE)), as you prefer.
