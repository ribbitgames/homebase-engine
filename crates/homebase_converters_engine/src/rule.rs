use alloc::sync::Arc;
use std::collections::HashMap;

use bytes::Bytes;
use futures_util::future::BoxFuture;

use crate::task::LISTING_RULE;
use crate::{ASSET_RULE, Context, FILE_RULE};

/// A way to convert one kind of thing. Must be deterministic: the same inputs give the same bytes,
/// on any worker, or a shared cache serves different results for one key.
pub trait Rule: Send + Sync + 'static {
    fn name(&self) -> &'static str;

    /// Part of every key the rule makes. Bump it whenever the rule, or a tool it runs, would
    /// produce different bytes from the same inputs. In production the worker image's digest
    /// joins it.
    fn version(&self) -> u64;

    fn run<'a>(
        &'a self,
        context: &'a Context,
        argument: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Bytes>>;

    /// Whether workers take a lease before running a step of this rule, so that of many workers
    /// asking for it at once only one runs it and the others wait for its trace. Worth a query
    /// and a wait only for a step that takes seconds or more: a release-quality texture, a probe
    /// bake.
    fn leased(&self) -> bool {
        false
    }
}

/// The rules a build knows, by name.
#[derive(Default, Clone)]
pub struct Rules(HashMap<&'static str, Arc<dyn Rule>>);

impl Rules {
    #[must_use]
    pub fn with(mut self, rule: impl Rule) -> Self {
        self.0.insert(rule.name(), Arc::new(rule));
        self
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Arc<dyn Rule>> {
        self.0.get(name)
    }

    /// The static name of a known rule, or of a raw-file rule, for a name read from storage.
    pub fn intern(&self, name: &str) -> Option<&'static str> {
        if let Some(raw) = [FILE_RULE, ASSET_RULE, LISTING_RULE]
            .into_iter()
            .find(|raw| *raw == name)
        {
            return Some(raw);
        }
        self.0.get_key_value(name).map(|(known, _)| *known)
    }
}
