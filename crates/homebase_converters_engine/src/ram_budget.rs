use bytesize::ByteSize;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

/// The share of the machine's RAM a worker keeps blobs in: generous, since
/// a blob in RAM spares a fetch from the shared store and a worker machine does little else.
pub const WORKER_RAM_SHARE: f64 = 0.5;

/// What a worker may keep in RAM: [`WORKER_RAM_SHARE`] of the machine's memory, or of its
/// container's ceiling if that is lower. Falls back to 4 GiB when the platform does not report
/// its memory.
pub fn worker_blob_budget() -> ByteSize {
    let total = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    )
    .map_or(0, |system| {
        let machine = system.total_memory();
        system
            .cgroup_limits()
            .map_or(machine, |container| container.total_memory.min(machine))
    });
    share_of(total, WORKER_RAM_SHARE)
}

fn share_of(total: u64, share: f64) -> ByteSize {
    if total == 0 {
        return ByteSize::gib(4);
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a budget needs no byte precision, and the share is between 0 and 1"
    )]
    ByteSize::b((total as f64 * share) as u64)
}

#[cfg(test)]
mod tests {
    use bytesize::ByteSize;

    use super::{share_of, worker_blob_budget};

    #[test]
    fn half_of_the_machine() {
        assert_eq!(share_of(64 * 1024 * 1024 * 1024, 0.5), ByteSize::gib(32));
        assert_eq!(share_of(0, 0.5), ByteSize::gib(4), "unknown memory");
        assert!(
            worker_blob_budget() >= ByteSize::mib(256),
            "this machine reports its memory"
        );
    }
}
