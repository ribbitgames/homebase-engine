//! The scene's live socket (`/api/scenes/{project}/{branch}/{scene}/live`), carrying
//! [`LiveEdits`]' frames both ways: in the browser a `WebSocket` on the page's session, natively
//! a Tokio WebSocket with the runner's token. Both reconnect by themselves, waiting half a second
//! and doubling up to ten; [`LiveEdits`] then watches its cells again and resends what was
//! edited meanwhile. See docs/architecture/game-pipeline/live-editing.md.

use core::time::Duration;

use crate::live_edits::LiveEdits;

/// How long to wait before reconnecting; doubles up to [`MAX_RETRY`].
const FIRST_RETRY: Duration = Duration::from_millis(500);
const MAX_RETRY: Duration = Duration::from_secs(10);

#[cfg(not(target_arch = "wasm32"))]
pub use native::NativeLiveSocket;
#[cfg(target_arch = "wasm32")]
pub use web::BrowserLiveSocket;

/// The socket's path on the server, under `prefix` (`/api/scenes/`, or `/runner-api/scenes/`
/// for a runner's token).
#[must_use]
pub fn live_path(prefix: &str, project: &str, branch: &str, scene: &str) -> String {
    let segment = |text: &str| {
        text.bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect::<String>()
    };
    format!(
        "{prefix}{}/{}/{}/live",
        segment(project),
        segment(branch),
        segment(scene)
    )
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use alloc::sync::Arc;

    use bevy::prelude::*;
    use futures_util::{SinkExt as _, StreamExt as _};
    use homebase_collab::cell_sync::CellFrame;
    use secrecy::{ExposeSecret as _, SecretString};
    use tokio::sync::Notify;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

    use super::{FIRST_RETRY, LiveEdits, MAX_RETRY};
    use crate::live_edits::{LiveLink, Received};

    /// Pings this often, so proxies keep a quiet socket open.
    const PING_EVERY: core::time::Duration = core::time::Duration::from_secs(30);

    /// Connects the native player to a scene's live socket, on a thread of its own.
    pub struct NativeLiveSocket {
        /// `ws://` or `wss://`.
        pub url: url::Url,
        /// The header that signs it in: the runner's token, or a session cookie.
        pub header: (&'static str, SecretString),
    }

    impl Plugin for NativeLiveSocket {
        fn build(&self, app: &mut App) {
            app.init_resource::<LiveEdits>();
            let link = app.world().resource::<LiveEdits>().link();
            let url = self.url.clone();
            let header = self.header.clone();
            let started = std::thread::Builder::new()
                .name("live edits".to_owned())
                .spawn(move || {
                    match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime.block_on(run(&url, &header, &link)),
                        Err(error) => warn!("live edits: no runtime: {error}"),
                    }
                });
            if let Err(error) = started {
                warn!("live edits: no thread: {error}");
            }
        }
    }

    async fn run(url: &url::Url, header: &(&'static str, SecretString), link: &LiveLink) {
        let queued = Arc::new(Notify::new());
        let wake = Arc::clone(&queued);
        link.on_queued(move || wake.notify_one());
        let mut retry = FIRST_RETRY;
        loop {
            match connect(url, header).await {
                Ok(socket) => {
                    retry = FIRST_RETRY;
                    info!("live edits: connected to {url}");
                    link.inbox.lock().push(Received::Connected);
                    serve(socket, link, &queued).await;
                    link.inbox.lock().push(Received::Disconnected);
                    warn!("live edits: the connection dropped; connecting again");
                }
                Err(error) => warn!("live edits: could not connect to {url}: {error:#}"),
            }
            tokio::time::sleep(retry).await;
            retry = (retry * 2).min(MAX_RETRY);
        }
    }

    type Socket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn connect(
        url: &url::Url,
        (name, value): &(&'static str, SecretString),
    ) -> anyhow::Result<Socket> {
        let mut request = url.as_str().into_client_request()?;
        let mut value = HeaderValue::from_str(value.expose_secret())?;
        value.set_sensitive(true);
        request
            .headers_mut()
            .insert(HeaderName::from_static(name), value);
        let (socket, _response) = tokio_tungstenite::connect_async(request).await?;
        Ok(socket)
    }

    /// Passes frames until the socket closes.
    async fn serve(socket: Socket, link: &LiveLink, queued: &Notify) {
        let (mut sink, mut stream) = socket.split();
        let mut ping = tokio::time::interval(PING_EVERY);
        loop {
            let frames = core::mem::take(&mut *link.outbox.lock());
            for frame in frames {
                if sink
                    .send(Message::Binary(frame.encode().into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            tokio::select! {
                message = stream.next() => match message {
                    Some(Ok(Message::Binary(bytes))) => match CellFrame::decode(&bytes) {
                        Ok(frame) => link.inbox.lock().push(Received::Frame(frame)),
                        Err(error) => warn!("live edits: {error:#}"),
                    },
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
                () = queued.notified() => {}
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use alloc::rc::Rc;
    use core::cell::Cell;

    use bevy::prelude::*;
    use homebase_collab::cell_sync::CellFrame;
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::closure::Closure;
    use web_sys::{BinaryType, MessageEvent, WebSocket};

    use super::{FIRST_RETRY, LiveEdits, MAX_RETRY};
    use crate::live_edits::{LiveLink, Received};

    /// Connects the browser player to a scene's live socket on the page's own server, signed in
    /// by the page's session cookie.
    pub struct BrowserLiveSocket {
        /// The socket's path, from [`super::live_path`].
        pub path: String,
    }

    impl Plugin for BrowserLiveSocket {
        fn build(&self, app: &mut App) {
            app.init_resource::<LiveEdits>();
            let link = app.world().resource::<LiveEdits>().link();
            let location = web_sys::window().map(|window| window.location());
            let host = location
                .as_ref()
                .and_then(|location| location.host().ok())
                .unwrap_or_default();
            let secure = location
                .and_then(|location| location.protocol().ok())
                .is_some_and(|protocol| protocol == "https:");
            let scheme = if secure { "wss" } else { "ws" };
            app.insert_non_send(Connection {
                url: format!("{scheme}://{host}{}", self.path),
                socket: None,
                link,
                closed: Rc::new(Cell::new(false)),
                retry_in: FIRST_RETRY.as_secs_f64(),
                retry_at: Some(0.0),
                handlers: Vec::new(),
            })
            .add_systems(Update, pump);
        }
    }

    /// The socket, kept on the main thread.
    struct Connection {
        url: String,
        socket: Option<WebSocket>,
        link: LiveLink,
        /// Set by the socket's close handler.
        closed: Rc<Cell<bool>>,
        retry_in: f64,
        /// When to connect next, in seconds of the app's time.
        retry_at: Option<f64>,
        /// The handlers must live as long as the socket.
        handlers: Vec<Closure<dyn FnMut(web_sys::Event)>>,
    }

    impl Connection {
        fn connect(&mut self) {
            let Ok(socket) = WebSocket::new(&self.url) else {
                self.closed.set(true);
                return;
            };
            socket.set_binary_type(BinaryType::Arraybuffer);
            let inbox = self.link.inbox.clone();
            let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event| {
                info!("live edits: connected");
                inbox.lock().push(Received::Connected);
            });
            let inbox = self.link.inbox.clone();
            let on_message =
                Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
                    let Some(buffer) = event
                        .dyn_into::<MessageEvent>()
                        .ok()
                        .and_then(|event| event.data().dyn_into::<js_sys::ArrayBuffer>().ok())
                    else {
                        return;
                    };
                    match CellFrame::decode(&js_sys::Uint8Array::new(&buffer).to_vec()) {
                        Ok(frame) => inbox.lock().push(Received::Frame(frame)),
                        Err(error) => warn!("live edits: {error:#}"),
                    }
                });
            let closed = Rc::clone(&self.closed);
            let on_close = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event| {
                closed.set(true);
            });
            socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
            socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
            self.handlers = vec![on_open, on_message, on_close];
            self.socket = Some(socket);
        }
    }

    /// Sends what is queued, and connects again once it is time after a drop.
    fn pump(mut connection: NonSendMut<'_, Connection>, time: Res<'_, Time<Real>>) {
        let connection = &mut *connection;
        let now = time.elapsed_secs_f64();
        if connection.closed.replace(false) {
            if let Some(old) = connection.socket.take() {
                old.set_onclose(None);
                // Already closing; a second close only fails quietly.
                let _closed: Result<(), _> = old.close();
                connection.link.inbox.lock().push(Received::Disconnected);
                warn!("live edits: the connection dropped; connecting again");
            }
            connection.retry_at = Some(now + connection.retry_in);
            connection.retry_in = (connection.retry_in * 2.0).min(MAX_RETRY.as_secs_f64());
        }
        if connection.retry_at.is_some_and(|at| now >= at) {
            connection.retry_at = None;
            connection.connect();
        }
        let Some(open) = connection
            .socket
            .as_ref()
            .filter(|open| open.ready_state() == WebSocket::OPEN)
        else {
            return;
        };
        connection.retry_in = FIRST_RETRY.as_secs_f64();
        let frames = core::mem::take(&mut *connection.link.outbox.lock());
        for frame in frames {
            // A failed send means the socket is closing; the next connection resyncs.
            let _sent: Result<(), _> = open.send_with_u8_array(&frame.encode());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::live_path;

    #[test]
    fn a_path_names_its_scene_safely() {
        assert_eq!(
            live_path("/api/scenes/", "bistro", "main", "exterior"),
            "/api/scenes/bistro/main/exterior/live"
        );
        assert_eq!(
            live_path("/runner-api/scenes/", "bistro", "homebase/ab", "a b"),
            "/runner-api/scenes/bistro/homebase%2Fab/a%20b/live"
        );
    }
}
