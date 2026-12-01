//! One isolated Host process gives the two controlled spawns child IDs 1 and 2.
#![cfg(unix)]
mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use ww::cell_diagnostics::{CellDiagnosticService, CellDiagnostics, MAX_RESPONSE_BYTES};

async fn inspect(path: &Path, id: u64) -> Value {
    let mut bytes = Vec::new();
    let mut stream = UnixStream::connect(path).await.unwrap();
    stream
        .write_all(format!("{id}\n").as_bytes())
        .await
        .unwrap();
    stream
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
            for (id, lifetime) in [(1, None), (2, Some(13_837))] {
                let diagnostics = CellDiagnostics::default();
                let dir = tempfile::tempdir().unwrap();
                std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let path = dir.path().join("cell.sock");
                let service = CellDiagnosticService::bind(&path, diagnostics.clone()).unwrap();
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
                    Some(diagnostics),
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

                // No operator request until the real Store is already parked.
                while metrics.snapshot().oneshot.suspend == 0 {
                    tokio::task::yield_now().await;
                }
                assert!(futures::poll!(&mut wait).is_pending());
                let baseline = metrics.snapshot();
                let report = inspect(&path, id).await;
                println!("late epoch wait: {report}");
                assert_eq!(report["cell_id"], id);
                let fuel = &report["fuel"];
                assert_eq!(fuel["status"], "observed");
                assert_eq!(fuel["history_before_selection"], "unavailable");
                assert_eq!(fuel["state"], "epoch_wait");
                assert_eq!(fuel["epoch_remaining"], 0);
                assert_eq!(fuel["authority_grant"], 0);
                assert_eq!(fuel["desired_quantum"], cell::sched::INITIAL_FUEL);
                assert_eq!(fuel["yield_reserve"], cell::sched::YIELD_RESERVE);
                assert!(fuel["last_applied_grant"].is_null());
                assert!(fuel["last_settlement"].is_null());
                assert_eq!(
                    fuel["total_remaining"],
                    serde_json::json!(lifetime.map(|n| n - baseline.oneshot_settled_units))
                );
                assert_eq!(
                    metrics.snapshot(),
                    baseline,
                    "inspection changed fuel accounting"
                );
                assert!(
                    futures::poll!(&mut wait).is_pending(),
                    "inspection resumed the Cell"
                );

                assert_eq!(publisher.tick(), 1);
                let exit = wait.await.unwrap().get().unwrap().get_exit_code();
                if lifetime.is_some() {
                    assert_eq!(exit, 1);
                    let exhausted = inspect(&path, id).await;
                    println!("selected Store after exhaustion: {exhausted}");
                    assert_eq!(exhausted["fuel"]["state"], "exhausted");
                    assert_eq!(exhausted["fuel"]["total_remaining"], 0);
                    let grant = &exhausted["fuel"]["last_applied_grant"];
                    assert_eq!(grant["authority"], fuel["total_remaining"]);
                    assert_eq!(
                        grant["physical"],
                        fuel["total_remaining"].as_u64().unwrap() + cell::sched::YIELD_RESERVE
                    );
                    assert_eq!(metrics.snapshot().oneshot.exhausted, 1);
                    let grants = metrics.snapshot().oneshot.grant;
                    publisher.tick();
                    let later = inspect(&path, id).await;
                    assert_eq!(later["fuel"]["state"], "exhausted");
                    assert_eq!(metrics.snapshot().oneshot.grant, grants);
                } else {
                    assert_eq!(exit, 0);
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
