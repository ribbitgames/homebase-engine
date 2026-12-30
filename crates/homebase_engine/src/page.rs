//! Playing a branch in a browser, from the link Homebase made to it.

use alloc::sync::Arc;

use bevy::asset::io::AssetSourceId;
use bevy::prelude::*;
use bytesize::ByteSize;
use homebase_content::{BlobCache, Key, LiveManifest};
use homebase_player_content::{GpuTextures, WebTier, content_store_source};
use homebase_player_page::{PagePlugin, start_camera};
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::Response;

use crate::game::{Files, Game};

/// Beside the game's page: which manifest its link plays, in hexadecimal. The backend's `game_links` answers.
const ROOT: &str = "manifest-root";

/// Files kept in RAM besides what Bevy holds.
const RAM_BUDGET: ByteSize = ByteSize::mib(256);

pub fn run(game: Game, build: impl FnOnce(&mut App) + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        let opened = async {
            let root = root().await?;
            // Every game is on one address, where any page could list what another kept in the browser's
            // storage. The browser's own cache keeps these files as long, and lists nothing.
            let tier = WebTier::new("/cas/").without_storage();
            let cache = Arc::new(BlobCache::new(tier, RAM_BUDGET));
            let manifest = LiveManifest::open(Arc::clone(&cache), root)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<_, String>(content_store_source(
                Arc::new(manifest),
                cache,
                GpuTextures::of_this_browser().await,
            ))
        };
        match opened.await {
            Ok(source) => {
                let mut app = App::new();
                app.register_asset_source(AssetSourceId::Default, source);
                let files = Files {
                    root: None,
                    start: start_camera(),
                };
                game.play(app, files, |app| {
                    app.add_plugins(PagePlugin);
                    build(app);
                });
            }
            Err(why) => say(&format!("The game's files could not be opened: {why}")),
        }
    });
}

async fn root() -> Result<Key, String> {
    let text = async {
        let window = web_sys::window().ok_or("no window")?;
        let response: Response = JsFuture::from(window.fetch_with_str(ROOT))
            .await?
            .dyn_into()?;
        if !response.ok() {
            return Err(JsValue::from_str("the link has run out"));
        }
        JsFuture::from(response.text()?).await
    };
    let text = text
        .await
        .map_err(|error| error.as_string().unwrap_or_else(|| format!("{error:?}")))?;
    text.as_string()
        .as_deref()
        .map(str::trim)
        .and_then(Key::from_hex)
        .ok_or_else(|| "Homebase did not say which version plays".to_owned())
}

/// Shows why nothing plays, where the page says that it loads.
fn say(text: &str) {
    error!("{text}");
    if let Some(status) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("status"))
    {
        status.set_text_content(Some(text));
    }
}
