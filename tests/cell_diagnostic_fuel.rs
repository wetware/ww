//! One isolated Host process gives the two controlled spawns child IDs 1 and 2.
#![cfg(unix)]
mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tokio::{io::AsyncReadExt, net::UnixStream};
use ww::cell_diagnostics::{CellDiagnosticService, SelectedCell, MAX_RESPONSE_BYTES};

async fn inspect(path: &Path) -> Value {
    let mut bytes = Vec::new();
    UnixStream::connect(path)
        .await
        .unwrap()
        .take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .unwrap();
    assert!(bytes.len() <= MAX_RESPONSE_BYTES);
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn operator_distinguishes_epoch_wait_from_lifetime_exhaustion() {
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::LocalSet::new().run_until(async {
            let bytes =
                wat::parse_str(include_str!("fixtures/counted-start-component.wat")).unwrap();
            for (id, lifetime) in [(1, None), (2, Some(1337))] {
                let selected = SelectedCell::new(id);
                let dir = tempfile::tempdir().unwrap();
                std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let path = dir.path().join("cell.sock");
                let service = CellDiagnosticService::bind(&path, selected.clone()).unwrap();
                let (stop, shutdown) = tokio::sync::watch::channel(());
                let server = tokio::spawn(service.serve(shutdown));
                let (engine, mut publisher) = cell::engine::runtime_engine().unwrap();
                let metrics = engine.fuel_metrics();
                let guard = authority::EpochGuard::fixed(authority::Epoch::zero());
                let membrane = authority::membrane_client(guard.receiver.clone(), b"fuel-probe");
                let runtime = ww::launcher::create_runtime_client_with_diagnostics(
                    false,
                    guard,
                    engine,
                    None,
                    rpc::CachePolicy::Isolated,
                    None,
                    support::filesystem_resources(),
                    Default::default(),
                    Some(selected),
                );
                let mut load = runtime.load_request();
                load.get().set_wasm(&bytes);
                let executor = load
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap();
                let mut request = executor.with_limits_request();
                request.get().init_per_epoch().set_restrict_to(12_500);
                if let Some(total) = lifetime {
                    request.get().init_lifetime().set_restrict_to(total);
                }
                let view = request
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap();
                let mut spawn = view.spawn_request();
                spawn.get().set_membrane(membrane);
                let child = spawn
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_process()
                    .unwrap();
                let mut wait = child.wait_request().send().promise;

                let expected_authority = lifetime.unwrap_or(12_500);
                if lifetime.is_some() {
                    assert_eq!(wait.await.unwrap().get().unwrap().get_exit_code(), 1);
                    assert_eq!(metrics.snapshot().oneshot.exhausted, 1);
                } else {
                    while metrics.snapshot().oneshot.suspend == 0 {
                        tokio::task::yield_now().await;
                    }
                    assert!(futures::poll!(&mut wait).is_pending());
                }
                let report = inspect(&path).await;
                println!("{report}");
                let fuel = &report["fuel"];
                assert_eq!(report["cell_id"], id);
                assert_eq!(fuel["status"], "observed");
                assert_eq!(fuel["desired_quantum"], cell::sched::INITIAL_FUEL);
                assert_eq!(fuel["authority_grant"], 0);
                let grant = &fuel["last_applied_grant"];
                assert_eq!(grant["authority"], expected_authority);
                assert_eq!(
                    grant["physical"],
                    expected_authority + cell::sched::YIELD_RESERVE
                );
                assert_eq!(fuel["yield_reserve"], cell::sched::YIELD_RESERVE);
                if lifetime.is_some() {
                    assert_eq!(fuel["state"], "exhausted");
                    assert_eq!(fuel["total_remaining"], 0);
                    assert_eq!(fuel["boundary"], "lifetime_exhaustion");
                    publisher.tick();
                    let later = inspect(&path).await;
                    assert_eq!(later["fuel"]["state"], "exhausted");
                    assert_eq!(metrics.snapshot().oneshot.grant, 1);
                } else {
                    assert_eq!(fuel["state"], "epoch_wait");
                    assert_eq!(fuel["epoch_remaining"], 0);
                    assert_eq!(fuel["opened_epoch"], 0);
                    assert_eq!(fuel["host_published_epoch"], 0);
                    assert!(fuel["total_remaining"].is_null());
                    assert_eq!(publisher.tick(), 1);
                    let resumed = child.wait_request().send().promise.await.unwrap();
                    assert_eq!(resumed.get().unwrap().get_exit_code(), 0);
                    assert!(metrics.snapshot().oneshot.grant > 1);
                }
                drop(stop);
                server.await.unwrap().unwrap();
            }
        }),
    )
    .await
    .expect("fuel fixture must reach both independent execution outcomes");
}
