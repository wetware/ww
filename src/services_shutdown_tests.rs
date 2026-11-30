use super::*;
use futures::FutureExt;
use tokio::sync::oneshot;

struct StopProbe(oneshot::Sender<()>);

impl Service for StopProbe {
    fn run(self, mut shutdown: watch::Receiver<()>) -> Result<()> {
        futures::executor::block_on(shutdown.changed()).unwrap_err();
        let _ = self.0.send(());
        Ok(())
    }
}

fn host_with_probe() -> (Host, oneshot::Receiver<()>) {
    let (owner, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(4, 3, 2).unwrap(),
    )
    .unwrap();
    let mut host = Host::new(resources, owner);
    let (tx, rx) = oneshot::channel();
    host.spawn("shutdown-probe", StopProbe(tx));
    (host, rx)
}

// The reaper enters native cleanup and cannot finish until the test releases it.
async fn hold_cleanup(host: &Host) -> (std::sync::mpsc::Sender<()>, cache::FsCompletion) {
    let resources = host.filesystem_resources();
    let (scope, owner, finalizer, completion) = resources.try_filesystem_scope().unwrap();
    let setup = resources
        .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    scope
        .own_cleanup_from_phase(
            setup.try_cleanup_phase().unwrap(),
            cache::FilesystemOperation::ProcessCleanup,
            move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                Err(std::io::Error::other("root cleanup marker"))
            },
        )
        .unwrap();
    drop((setup, scope, owner, finalizer));
    entered_rx.await.unwrap();
    (release_tx, completion)
}

#[tokio::test]
async fn cancelled_filesystem_shutdown_retries_the_native_join() {
    let (mut host, stopped) = host_with_probe();
    let (release, completion) = hold_cleanup(&host).await;
    assert!(host.shutdown_filesystem().now_or_never().is_none());
    let mut retry = Box::pin(host.shutdown_filesystem());
    assert!(retry.as_mut().now_or_never().is_none());
    assert!(completion.wait().now_or_never().is_none());
    release.send(()).unwrap();
    retry.await.unwrap();
    assert!(completion
        .wait()
        .await
        .unwrap_err()
        .to_string()
        .contains("root cleanup marker"));
    host.shutdown_filesystem().await.unwrap();
    host.close_filesystem_admission();
    host.shutdown().await;
    stopped.await.unwrap();
}

#[tokio::test]
async fn ordinary_service_shutdown_waits_for_native_cleanup() {
    let (host, stopped) = host_with_probe();
    let (release, _) = hold_cleanup(&host).await;
    let service_signal = host.shutdown_rx();
    let mut shutdown = Box::pin(host.shutdown_services());
    assert!(shutdown.as_mut().now_or_never().is_none());
    assert!(matches!(service_signal.has_changed(), Ok(false)));
    release.send(()).unwrap();
    shutdown.await;
    stopped.await.unwrap();
}

#[tokio::test]
async fn emergency_stop_returns_owner_while_native_cleanup_is_pending() {
    let (mut host, stopped) = host_with_probe();
    let (release, completion) = hold_cleanup(&host).await;
    assert!(host.shutdown_filesystem().now_or_never().is_none());
    let owner = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.emergency_stop_services(),
    )
    .await
    .expect("emergency service stop waited for filesystem cleanup");
    stopped.await.unwrap();
    let mut drain = Box::pin(owner.shutdown());
    assert!(drain.as_mut().now_or_never().is_none());
    assert!(completion.wait().now_or_never().is_none());
    release.send(()).unwrap();
    drain.await.unwrap();
    assert!(completion
        .wait()
        .await
        .unwrap_err()
        .to_string()
        .contains("root cleanup marker"));
}

#[tokio::test]
async fn reaper_crash_replays_join_failure_and_services_stop() {
    // Cleanup callbacks run inside catch_unwind. The reaper formats their
    // errors afterwards, so a panic in Display exercises the native join error.
    #[derive(Debug)]
    struct CrashOnDisplay;
    impl std::fmt::Display for CrashOnDisplay {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            panic!("injected reaper crash")
        }
    }
    impl std::error::Error for CrashOnDisplay {}

    let (mut host, stopped) = host_with_probe();
    let resources = host.filesystem_resources();
    let (stranded, _owner, _finalizer, _receipt) = resources.try_filesystem_scope().unwrap();
    let late_work = resources
        .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&stranded])
        .unwrap();
    let (scope, owner, finalizer, _completion) = resources.try_filesystem_scope().unwrap();
    let setup = resources
        .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    scope
        .own_cleanup_from_phase(
            setup.try_cleanup_phase().unwrap(),
            cache::FilesystemOperation::ProcessCleanup,
            || Err(std::io::Error::other(CrashOnDisplay)),
        )
        .unwrap();
    drop((setup, scope, owner, finalizer));
    let error = host.shutdown_filesystem().await.unwrap_err().to_string();
    assert_eq!(error, "filesystem cleanup thread panicked");

    // A transaction admitted before closure can publish another retained stage.
    let (release, wait) = oneshot::channel();
    let (terminal, receipt) = oneshot::channel();
    late_work.spawn_retained_terminal(
        cache::FilesystemOperation::ProcessSetup,
        async move {
            let _ = wait.await;
        },
        move |result| {
            let _ = terminal.send(result);
        },
    );
    let replay = host
        .shutdown_filesystem()
        .now_or_never()
        .expect("settled drain result");
    assert_eq!(replay.unwrap_err().to_string(), error);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.shutdown_with_result(),
    )
    .await
    .expect("service shutdown waited for work published after reaper crash");
    assert_eq!(result.unwrap_err().to_string(), error);
    release.send(()).unwrap();
    receipt.await.unwrap().unwrap();
    stopped.await.unwrap();
}

#[tokio::test]
async fn cancelled_filesystem_shutdown_retries_retained_driver_work() {
    let (mut host, stopped) = host_with_probe();
    let resources = host.filesystem_resources();
    let (scope, owner, finalizer, completion) = resources.try_filesystem_scope().unwrap();
    let setup = resources
        .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    let (release, wait) = oneshot::channel();
    let (terminal, receipt) = oneshot::channel();
    setup.spawn_retained_terminal(
        cache::FilesystemOperation::ProcessSetup,
        async move {
            wait.await.unwrap();
        },
        move |result| {
            let _ = terminal.send(result);
        },
    );
    drop((scope, owner, finalizer));
    assert!(host.shutdown_filesystem().now_or_never().is_none());
    let mut retry = Box::pin(host.shutdown_filesystem());
    assert!(retry.as_mut().now_or_never().is_none());
    assert!(completion.wait().now_or_never().is_none());
    release.send(()).unwrap();
    retry.await.unwrap();
    receipt.await.unwrap().unwrap();
    completion.wait().await.unwrap();
    host.shutdown().await;
    stopped.await.unwrap();
}
