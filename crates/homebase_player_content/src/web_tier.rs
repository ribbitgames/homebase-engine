use bytes::Bytes;
use homebase_content::{BlobFuture, Key, Tier};
use js_sys::Uint8Array;
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Cache, Response};

/// The browser's tiers behind the player's RAM: its Cache API storage, which outlives the tab,
/// then Homebase at `/cas/<hash>`, which Cloudflare's edge may answer before the origin.
///
/// A blob is named by its content, so a cached one is never stale and is never checked again;
/// [`homebase_content::BlobCache`] still verifies its hash before using it.
pub struct WebTier {
    prefix: String,
    /// Whether blobs are kept in the Cache API, or only as long as the browser's HTTP cache does.
    stores: bool,
}

/// Every converted blob lives in one cache; eviction is the browser's.
const CACHE_NAME: &str = "homebase-content";

impl WebTier {
    /// `prefix` is the route the blobs are served at, `"/cas/"`.
    pub fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
            stores: true,
        }
    }

    /// Keeps nothing where another page on the same address could list it: the blobs then stay in the
    /// browser's HTTP cache alone, which must be told to by their responses.
    #[must_use]
    pub const fn without_storage(mut self) -> Self {
        self.stores = false;
        self
    }
}

impl Tier for WebTier {
    fn get(&self, hash: Key) -> BlobFuture {
        let url = format!("{}{hash}", self.prefix);
        if self.stores {
            Box::pin(async move { fetch_and_store(&url).await.ok() })
        } else {
            Box::pin(async move { read(fetch(&url).await.ok()?).await.ok() })
        }
    }
}

async fn fetch(url: &str) -> Result<Response, JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let response: Response = JsFuture::from(window.fetch_with_str(url))
        .await?
        .dyn_into()?;
    if response.ok() {
        Ok(response)
    } else {
        Err(JsValue::from_str("not converted yet"))
    }
}

async fn read(response: Response) -> Result<Bytes, JsValue> {
    let buffer = JsFuture::from(response.array_buffer()?).await?;
    Ok(Bytes::from(Uint8Array::new(&buffer).to_vec()))
}

async fn fetch_and_store(url: &str) -> Result<Bytes, JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let cache: Cache = JsFuture::from(window.caches()?.open(CACHE_NAME))
        .await?
        .dyn_into()?;
    let cached = JsFuture::from(cache.match_with_str(url)).await?;
    let response: Response = if cached.is_undefined() {
        let response = fetch(url).await?;
        JsFuture::from(cache.put_with_str(url, &response.clone()?)).await?;
        response
    } else {
        cached.dyn_into()?
    };
    read(response).await
}
