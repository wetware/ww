//! Force retirement on either side of the worker's dequeue boundary.
use super::*;
use std::cell::Cell;
use std::sync::mpsc as sync_channel;

const TIMEOUT: Duration = Duration::from_secs(10);

thread_local! {
    static AFTER_SEND: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    static BEFORE_CLOSE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

pub(super) fn after_send() {
    if let Some(wait) = AFTER_SEND.take() {
        wait();
    }
}

pub(super) fn before_receiver_close() {
    if let Some(wait) = BEFORE_CLOSE.take() {
        wait();
    }
}

#[tokio::test]
async fn immediate_cell_retires_before_producer_resumes() {
    let (_shutdown, shutdown_rx) = watch::channel(());
    let pool = ExecutorPool::new(1, shutdown_rx, test_filesystem_resources());
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let (resume, wait) = sync_channel::channel();
    let counts = pool.cell_counts.clone();
    let producer = tokio::task::spawn_blocking(move || {
        AFTER_SEND.set(Some(Box::new(move || wait.recv_timeout(TIMEOUT).unwrap())));
        assert!(pool
            .spawn(SpawnRequest {
                name: "immediate".into(),
                factory: Box::new(|_| Box::pin(async {})),
                result_tx: Some(result_tx),
            })
            .is_ok());
        pool
    });

    assert_eq!(
        tokio::time::timeout(TIMEOUT, result_rx)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(counts[0].load(Ordering::Relaxed), 0);
    resume.send(()).unwrap();
    let pool = producer.await.unwrap();
    assert_eq!(pool.cell_counts[0].load(Ordering::Relaxed), 0);
    let metrics = pool.metrics().snapshot();
    assert_eq!(metrics.completed, 1);
    assert_eq!(metrics.occupied, 0);
}

#[test]
fn shutdown_discards_queued_cell_before_dequeue() {
    let (shutdown, shutdown_rx) = watch::channel(());
    let pool = ExecutorPool::new(1, shutdown_rx, test_filesystem_resources());
    let counts = pool.cell_counts.clone();
    let metrics = pool.metrics();
    let (armed, armed_rx) = sync_channel::channel();
    let (entered, entered_rx) = sync_channel::channel();
    let (resume, wait) = sync_channel::channel();

    // Install the gate on this pool's worker, then leave one running cell
    // pending until shutdown cancels it.
    assert!(pool
        .spawn(SpawnRequest {
            name: "pending".into(),
            factory: Box::new(move |_| Box::pin(async move {
                BEFORE_CLOSE.set(Some(Box::new(move || {
                    entered.send(()).unwrap();
                    wait.recv_timeout(TIMEOUT).unwrap();
                })));
                armed.send(()).unwrap();
                std::future::pending().await
            })),
            result_tx: None,
        })
        .is_ok());
    armed_rx.recv_timeout(TIMEOUT).unwrap();
    drop(shutdown);
    entered_rx.recv_timeout(TIMEOUT).unwrap();

    // The worker has left its receive loop, but still owns the open receiver.
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    assert!(pool
        .spawn(SpawnRequest {
            name: "queued".into(),
            factory: Box::new(|_| panic!("discarded request must never start")),
            result_tx: Some(result_tx),
        })
        .is_ok());
    assert_eq!(counts[0].load(Ordering::Relaxed), 2);
    resume.send(()).unwrap();
    drop(pool);
    assert!(result_rx.blocking_recv().is_err());
    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.cancelled, 2);
    assert_eq!(snapshot.occupied, 0);
    assert_eq!(counts[0].load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn shutdown_discards_work_published_with_an_outstanding_permit() {
    let (shutdown, shutdown_rx) = watch::channel(());
    let mut pool = ExecutorPool::new(1, shutdown_rx, test_filesystem_resources());
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    assert!(pool
        .spawn(SpawnRequest {
            name: "pending".into(),
            factory: Box::new(move |_| Box::pin(async move {
                started.send(()).unwrap();
                std::future::pending().await
            })),
            result_tx: Some(result_tx),
        })
        .is_ok());
    tokio::time::timeout(TIMEOUT, started_rx)
        .await
        .unwrap()
        .unwrap();

    // Pause admission after try_reserve. The worker must cancel the running
    // cell while this producer still owns a permit on the closed receiver.
    let permit = pool.senders[0].try_reserve().unwrap();
    drop(shutdown);
    tokio::time::timeout(TIMEOUT, pool.senders[0].closed())
        .await
        .unwrap();
    let cancelled = tokio::time::timeout(TIMEOUT, result_rx)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(cancelled.to_string(), "executor shutting down");
    publish_late_admission(permit, &pool);
    join_executor_thread(&mut pool.threads[0]);
    assert_eq!(pool.cell_counts[0].load(Ordering::Relaxed), 0);
    let snapshot = pool.metrics().snapshot();
    assert_eq!(snapshot.cancelled, 2);
    assert_eq!(snapshot.occupied, 0);
}

#[tokio::test]
async fn worker_unwind_discards_outstanding_admission() {
    let (shutdown, shutdown_rx) = watch::channel(());
    let mut pool = ExecutorPool::new(1, shutdown_rx, test_filesystem_resources());
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    assert!(pool
        .spawn(SpawnRequest {
            name: "arm-worker-panic".into(),
            factory: Box::new(|_| Box::pin(async {
                BEFORE_CLOSE.set(Some(Box::new(|| panic!("worker failure before drain"))));
            })),
            result_tx: Some(result_tx),
        })
        .is_ok());
    tokio::time::timeout(TIMEOUT, result_rx)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let permit = pool.senders[0].try_reserve().unwrap();
    drop(shutdown);
    tokio::time::timeout(TIMEOUT, pool.senders[0].closed())
        .await
        .unwrap();
    publish_late_admission(permit, &pool);
    let panic = pool.threads[0].take().unwrap().join().unwrap_err();
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"worker failure before drain")
    );
    assert_eq!(pool.cell_counts[0].load(Ordering::Relaxed), 0);
    let snapshot = pool.metrics().snapshot();
    assert_eq!(snapshot.completed, 1);
    assert_eq!(snapshot.cancelled, 1);
    assert_eq!(snapshot.occupied, 0);
}

fn publish_late_admission(permit: mpsc::Permit<'_, AdmittedSpawn>, pool: &ExecutorPool) {
    permit.send(AdmittedSpawn {
        request: SpawnRequest {
            name: "late".into(),
            factory: Box::new(|_| panic!("worker must discard late admission")),
            result_tx: None,
        },
        count_guard: CellCountGuard::reserve(&pool.cell_counts, 0),
        metrics_guard: pool.metrics.admit(),
    });
}
