use alloc::sync::Arc;
use core::time::Duration;

use homebase_content::{SharedStore, SweepPolicy, Swept};

/// How often a worker sweeps. Any worker may; a sweep that finds nothing costs two queries.
pub const SWEEP_EVERY: Duration = Duration::from_hours(6);

/// Sweeps until a call forgets fewer blobs than a batch, and returns the totals.
///
/// # Errors
///
/// The shared store refused a sweep; what was already forgotten stays forgotten.
pub async fn sweep_all<S: SharedStore>(shared: &S, policy: SweepPolicy) -> anyhow::Result<Swept> {
    let mut total = Swept::default();
    loop {
        let swept = shared.sweep(policy).await?;
        total.blobs += swept.blobs;
        total.traces += swept.traces;
        if swept.blobs < u64::from(policy.batch) {
            return Ok(total);
        }
    }
}

/// Runs beside a worker's builds: sweeps at once, then every `every`, forever. A failed sweep
/// is logged and tried again at the next turn; nothing depends on it.
pub async fn run_sweeper<S: SharedStore>(shared: Arc<S>, policy: SweepPolicy, every: Duration) {
    loop {
        match sweep_all(shared.as_ref(), policy).await {
            Ok(swept) if swept != Swept::default() => {
                eprintln!(
                    "swept {} unused blobs and {} old traces",
                    swept.blobs, swept.traces
                );
            }
            Ok(_) => {}
            Err(error) => eprintln!("sweeping the shared store failed: {error:#}"),
        }
        tokio::time::sleep(every).await;
    }
}
