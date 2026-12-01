//! Read handles for one live child's independent lifecycle boundaries.
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use cache::{
    FsCleanupState, FsOperationBackend, FsOperationReceipt, FsOperationWaiter, FsSnapshotError,
};
use serde_json::{json, Value};

#[derive(Clone)]
pub(crate) struct LifecycleReader(Arc<LifecycleObservation>);

struct LifecycleObservation {
    cleanup: rpc::CleanupObserver,
    filesystem: cache::FsCompletion,
    // Set by OwnedChildLifecycle after the Store drops, before the cleanup join.
    store_dropped: OnceLock<(Instant, i32)>,
}

impl LifecycleReader {
    pub(crate) fn new(cleanup: rpc::CleanupObserver, filesystem: cache::FsCompletion) -> Self {
        Self(Arc::new(LifecycleObservation {
            cleanup,
            filesystem,
            store_dropped: OnceLock::new(),
        }))
    }

    pub(crate) fn store_dropped(&self, exit_code: i32) {
        let _ = self.0.store_dropped.set((Instant::now(), exit_code));
    }

    pub(crate) fn snapshot(&self) -> Value {
        let filesystem = match self.0.filesystem.try_snapshot() {
            Err(error) => {
                let reason = match error {
                    FsSnapshotError::Busy => "Busy",
                    FsSnapshotError::Unavailable => "Unavailable",
                    FsSnapshotError::Poisoned => "Poisoned",
                };
                json!({"status":"unavailable","reason":reason})
            }
            Ok(fs) => {
                let builds: Vec<_> = fs
                    .directory_builds()
                    .iter()
                    .flatten()
                    .map(|build| {
                        let waiter = match build.waiter() {
                            FsOperationWaiter::Dropped => "Dropped",
                            FsOperationWaiter::Returned => "Returned",
                            FsOperationWaiter::Waiting => "Waiting",
                        };
                        let backend = match build.backend() {
                            FsOperationBackend::Queued => "Queued",
                            FsOperationBackend::Running => "Running",
                            FsOperationBackend::Succeeded => "Succeeded",
                            FsOperationBackend::Failed => "Failed",
                            FsOperationBackend::Panicked => "Panicked",
                            FsOperationBackend::NotExecuted => "NotExecuted",
                        };
                        let receipt = match build.receipt() {
                            FsOperationReceipt::Outstanding => "Outstanding",
                            FsOperationReceipt::Released => "Released",
                        };
                        json!({
                            "id": build.id(),
                            "waiter": waiter,
                            "backend": backend,
                            "receipt": receipt,
                        })
                    })
                    .collect();
                let cleanup = match fs.cleanup() {
                    FsCleanupState::Pending => "Pending",
                    FsCleanupState::Ready => "Ready",
                    FsCleanupState::Running => "Running",
                    FsCleanupState::Completed => "Completed",
                };
                json!({
                    "status":"observed",
                    "capture_age_us":fs.captured_at().elapsed().as_micros() as u64,
                    "root_generation":fs.root().generation(),
                    "admission_open":fs.root_admission_open(),
                    "outstanding_receipts":fs.outstanding_work(),
                    "cleanup":cleanup,
                    "cleanup_poisoned":fs.cleanup_poisoned(),
                    "failure_recorded":fs.failure_recorded(),
                    "directory_builds":builds,
                    "omitted_directory_builds":fs.omitted_directory_builds(),
                })
            }
        };
        let guest = match self.0.store_dropped.get() {
            Some((time, code)) => json!({"state":"StoreDropped","exit_code":code,
                                        "event_age_us":time.elapsed().as_micros() as u64}),
            None => json!({"state":"StoreDropUnobserved"}),
        };
        let cleanup = match self.0.cleanup.state() {
            rpc::CleanupState::Running => json!({"state":"Running"}),
            rpc::CleanupState::Cleaned(exit_code) => {
                json!({"state":"Cleaned","exit_code":exit_code})
            }
            rpc::CleanupState::Lost(rpc::LostReason::OwnerDropped) => {
                json!({"state":"Lost","reason":"OwnerDropped"})
            }
        };
        json!({"capture":"independent_owner_reads","guest":guest,"process_cleanup":cleanup,"filesystem":filesystem})
    }
}

#[cfg(test)]
pub(super) async fn fixture_query(
    endpoint: &crate::cell_diagnostics::fixture::Endpoint,
    id: u64,
) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let result = endpoint.query(id).await;
            if result["lifecycle"]["filesystem"]["reason"] != "Busy" {
                return result;
            }
        }
    })
    .await
    .expect("filesystem snapshot remained busy")
}

#[cfg(test)]
pub(super) async fn measure_held_queries(
    endpoint: &crate::cell_diagnostics::fixture::Endpoint,
    id: u64,
) {
    let mut samples = Vec::new();
    let mut sizes = Vec::new();
    let request = format!("{id}\n");
    for _ in 0..31 {
        let start = Instant::now();
        let bytes = endpoint.request(request.as_bytes()).await;
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        samples.push(start.elapsed().as_micros());
        assert_eq!(value["status"], "observed");
        sizes.push(bytes.len());
    }
    samples.sort_unstable();
    sizes.sort_unstable();
    eprintln!(
        "31 held queries including JSON decode: p50={} us p95={} us bytes={}..={}",
        samples[15], samples[29], sizes[0], sizes[30]
    );
}
