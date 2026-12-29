use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use foldhash::HashMap;

use bytes::Bytes;
use bytesize::ByteSize;
use futures_util::FutureExt;
use futures_util::future::Shared;
use lru::LruCache;
use parking_lot::Mutex;

use crate::Key;

/// A blob that may arrive later. Not `Send` in the browser, where fetching is tied to the one
/// thread.
#[cfg(not(target_arch = "wasm32"))]
pub type BlobFuture = futures_util::future::BoxFuture<'static, Option<Bytes>>;
#[cfg(target_arch = "wasm32")]
pub type BlobFuture = futures_util::future::LocalBoxFuture<'static, Option<Bytes>>;

/// A fetch other callers can join. In the browser a fetch is a JavaScript promise, which is not
/// `Send`, yet Bevy wants its asset reader `Send + Sync` on every target. The player's wasm build
/// runs on one thread, so the wrapper only moves that promise between owners on that thread; it
/// would panic, not misbehave, if another thread ever touched it.
#[cfg(not(target_arch = "wasm32"))]
type InFlight = Shared<BlobFuture>;
#[cfg(target_arch = "wasm32")]
type InFlight = send_wrapper::SendWrapper<Shared<BlobFuture>>;

#[cfg(not(target_arch = "wasm32"))]
const fn in_flight(fetch: Shared<BlobFuture>) -> InFlight {
    fetch
}
#[cfg(target_arch = "wasm32")]
fn in_flight(fetch: Shared<BlobFuture>) -> InFlight {
    send_wrapper::SendWrapper::new(fetch)
}

#[cfg(not(target_arch = "wasm32"))]
fn joined(fetch: &InFlight) -> Shared<BlobFuture> {
    fetch.clone()
}
#[cfg(target_arch = "wasm32")]
fn joined(fetch: &InFlight) -> Shared<BlobFuture> {
    (**fetch).clone()
}

/// The next, slower place to look: the browser's persistent cache, then the network.
pub trait Tier: Send + Sync + 'static {
    fn get(&self, hash: Key) -> BlobFuture;
}

/// Blobs in RAM, least recently used first out, in front of a slower [`Tier`].
pub struct BlobCache<T> {
    next: T,
    ram: Mutex<Ram>,
    in_flight: Mutex<HashMap<Key, InFlight>>,
    counters: Arc<Counters>,
}

struct Ram {
    entries: LruCache<Key, Bytes>,
    bytes: u64,
    budget: u64,
}

#[derive(Default)]
struct Counters {
    ram_hits: AtomicUsize,
    joined: AtomicUsize,
    fetched: AtomicUsize,
    rejected: AtomicUsize,
}

/// What the cache has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStatistics {
    /// Answered from RAM.
    pub ram_hits: usize,
    /// Waited on a fetch another caller had already started.
    pub joined: usize,
    /// Asked the next tier.
    pub fetched: usize,
    /// Came back from the next tier with bytes that do not match their hash.
    pub rejected: usize,
}

impl<T: Tier> BlobCache<T> {
    pub fn new(next: T, ram_budget: ByteSize) -> Self {
        Self {
            next,
            ram: Mutex::new(Ram {
                entries: LruCache::unbounded(),
                bytes: 0,
                budget: ram_budget.as_u64(),
            }),
            in_flight: Mutex::default(),
            counters: Arc::default(),
        }
    }

    /// The blob, if it is in RAM. Never waits.
    pub fn get_cached(&self, hash: &Key) -> Option<Bytes> {
        let found = self.ram.lock().entries.get(hash).cloned();
        if found.is_some() {
            self.counters.ram_hits.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// The blob, from RAM or else from the next tier. However many callers ask for the same blob
    /// at once, the next tier is asked once. `None` if no tier has it, or it came back wrong.
    pub async fn get(&self, hash: Key) -> Option<Bytes> {
        if let Some(bytes) = self.get_cached(&hash) {
            return Some(bytes);
        }
        let mut started = false;
        let pending = joined(self.in_flight.lock().entry(hash).or_insert_with(|| {
            started = true;
            in_flight(verified(self.next.get(hash), hash, Arc::clone(&self.counters)).shared())
        }));
        let counter = if started {
            &self.counters.fetched
        } else {
            &self.counters.joined
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let bytes = pending.await;
        // Whichever caller finishes first files it; the rest find it already done.
        if self.in_flight.lock().remove(&hash).is_some()
            && let Some(bytes) = &bytes
        {
            self.ram.lock().insert(hash, bytes.clone());
        }
        bytes
    }

    pub fn statistics(&self) -> CacheStatistics {
        CacheStatistics {
            ram_hits: self.counters.ram_hits.load(Ordering::Relaxed),
            joined: self.counters.joined.load(Ordering::Relaxed),
            fetched: self.counters.fetched.load(Ordering::Relaxed),
            rejected: self.counters.rejected.load(Ordering::Relaxed),
        }
    }
}

fn verified(fetching: BlobFuture, hash: Key, counters: Arc<Counters>) -> BlobFuture {
    Box::pin(fetching.map(move |bytes| {
        let bytes = bytes?;
        if Key::of_bytes(&bytes) == hash {
            Some(bytes)
        } else {
            counters.rejected.fetch_add(1, Ordering::Relaxed);
            None
        }
    }))
}

impl Ram {
    fn insert(&mut self, hash: Key, bytes: Bytes) {
        let size = bytes.len() as u64;
        if size > self.budget {
            return;
        }
        if let Some(replaced) = self.entries.put(hash, bytes) {
            self.bytes -= replaced.len() as u64;
        }
        self.bytes += size;
        while self.bytes > self.budget {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes -= evicted.len() as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;
    use core::future::Future;
    use core::pin::Pin;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use core::task::{Context as TaskContext, Poll};
    use std::collections::HashMap;

    use bytes::Bytes;
    use bytesize::ByteSize;
    use futures_executor::block_on;
    use futures_util::future::join_all;

    use super::{BlobCache, BlobFuture, Tier};
    use crate::Key;

    #[derive(Default)]
    struct Origin {
        blobs: HashMap<Key, Bytes>,
        asked: Arc<AtomicUsize>,
    }

    impl Origin {
        fn with(mut self, content: &'static [u8]) -> Self {
            self.blobs
                .insert(Key::of_bytes(content), Bytes::from_static(content));
            self
        }
    }

    /// Not ready on its first poll, as a real fetch is not, so concurrent callers overlap.
    struct YieldOnce(bool);

    impl Future for YieldOnce {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<()> {
            if self.0 {
                return Poll::Ready(());
            }
            self.0 = true;
            context.waker().wake_by_ref();
            Poll::Pending
        }
    }

    impl Tier for Origin {
        fn get(&self, hash: Key) -> BlobFuture {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let found = self.blobs.get(&hash).cloned();
            Box::pin(async move {
                YieldOnce(false).await;
                found
            })
        }
    }

    #[test]
    fn many_callers_for_one_blob_fetch_it_once_then_hit_ram() {
        let origin = Origin::default().with(b"rock");
        let asked = Arc::clone(&origin.asked);
        let cache = BlobCache::new(origin, ByteSize::mib(1));
        let hash = Key::of_bytes(b"rock");
        let results = block_on(join_all((0..8).map(|_| cache.get(hash))));
        assert!(
            results
                .iter()
                .all(|bytes| bytes.as_deref() == Some(b"rock".as_slice()))
        );
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(cache.get_cached(&hash).as_deref(), Some(b"rock".as_slice()));
        let statistics = cache.statistics();
        assert_eq!(statistics.fetched, 1, "{statistics:?}");
        assert_eq!(
            statistics.joined + statistics.ram_hits,
            8,
            "the other seven joined the fetch or found it in RAM, plus the last check: {statistics:?}"
        );
    }

    #[test]
    fn a_blob_that_does_not_match_its_hash_is_refused() {
        let mut origin = Origin::default();
        let hash = Key::of_bytes(b"real");
        origin.blobs.insert(hash, Bytes::from_static(b"forged"));
        let cache = BlobCache::new(origin, ByteSize::mib(1));
        assert_eq!(block_on(cache.get(hash)), None);
        assert_eq!(cache.statistics().rejected, 1);
        assert_eq!(cache.get_cached(&hash), None);
    }

    #[test]
    fn ram_keeps_to_its_budget_dropping_the_least_recently_used() {
        let origin = Origin::default().with(b"aaaa").with(b"bbbb").with(b"cccc");
        let cache = BlobCache::new(origin, ByteSize::b(8));
        let [a, b, c] = [b"aaaa", b"bbbb", b"cccc"].map(|content| Key::of_bytes(content));
        block_on(cache.get(a));
        block_on(cache.get(b));
        cache.get_cached(&a);
        block_on(cache.get(c));
        assert!(cache.get_cached(&a).is_some(), "a was used last");
        assert!(
            cache.get_cached(&b).is_none(),
            "b was the least recently used"
        );
        assert!(cache.get_cached(&c).is_some());
    }
}
