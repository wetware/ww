use super::*;
use system_capnp::runtime;
use tokio::io::AsyncReadExt;

fn factory(
    guard: EpochGuard,
    tx: mpsc::Sender<CompileRequest>,
    filesystem: Arc<cache::HostResources>,
    ceiling: ExecutionCeiling,
) -> (ExecutionFactory, cell::engine::EpochPublisher) {
    let (engine, publisher) = runtime_engine().unwrap();
    (
        ExecutionFactory::new(
            false,
            guard,
            engine,
            Some(tx),
            CachePolicy::Shared,
            filesystem,
            None,
            OutboundRegistry::default(),
            ceiling,
        ),
        publisher,
    )
}

fn bytecode(
    runtime: &runtime::Client,
) -> capnp::capability::RemotePromise<runtime::load_results::Owned> {
    let mut request = runtime.load_request();
    request
        .get()
        .init_executable()
        .set_bytecode(&wat::parse_str(COMMAND).unwrap());
    request.send()
}

#[tokio::test]
async fn overlapping_cold_loads_publish_one_executor_per_shared_grant() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (tx, mut rx) = mpsc::channel(2);
            let (general, _publisher) = factory(
                EpochGuard::fixed(Epoch::zero()),
                tx,
                crate::services::test_filesystem_resources(),
                ExecutionCeiling::general(FuelLimits::default()),
            );
            let runtime = general
                .issue_runtime(
                    user(1),
                    FuelLimits::default(),
                    ipfs::HttpClient::new("http://127.0.0.1:0".into()),
                )
                .await
                .unwrap();
            let load = || async {
                bytecode(&runtime)
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap()
            };
            // Hold the first result until both calls have missed the grant cache.
            let compile = async {
                let first = rx.recv().await.unwrap();
                let second = rx.recv().await.unwrap();
                let code = cell::engine::compile_component(&first.engine, &first.bytecode).unwrap();
                assert!(first.result_tx.send(Ok(code.clone())).is_ok());
                assert!(second.result_tx.send(Ok(code)).is_ok());
            };
            tokio::time::timeout(Duration::from_secs(10), async {
                let (a, b, ()) = tokio::join!(load(), load(), compile);
                let cached = load().await;
                let id = |executor: &executor::Client| executor.client.hook.get_ptr();
                assert_eq!(id(&a), id(&b));
                assert_eq!(id(&a), id(&cached));
            })
            .await
            .unwrap();
        })
        .await;
}

#[tokio::test]
async fn concurrent_loads_share_code_but_keep_owner_and_fuel() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let (tx, request_rx) = mpsc::channel(4);
            let (shutdown, shutdown_rx) = tokio::sync::watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let route = axum::routing::post(|| async { wat::parse_str(COMMAND).unwrap() });
            let app = axum::Router::new().route("/api/v0/block/get", route);
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let (original, _publisher) = factory(
                guard.clone(),
                tx.clone(),
                crate::services::test_filesystem_resources(),
                ExecutionCeiling::general(FuelLimits::default()),
            );
            let limited = original
                .issue_runtime(
                    user(1),
                    FuelLimits {
                        lifetime: Some(0),
                        per_epoch: None,
                    },
                    client.clone(),
                )
                .await
                .unwrap();
            let full = original
                .issue_runtime(user(2), FuelLimits::default(), client.clone())
                .await
                .unwrap();
            let mut raw = full.load_request();
            let cid = cell::routing_key::derive(&wat::parse_str(COMMAND).unwrap());
            raw.get()
                .init_executable()
                .init_cid()
                .set_bytes(&cid.to_bytes());
            let (first, second) = tokio::join!(bytecode(&limited).promise, raw.send().promise);
            let a = first.unwrap().get().unwrap().get_executor().unwrap();
            let b = second.unwrap().get().unwrap().get_executor().unwrap();
            assert_ne!(a.client.hook.get_ptr(), b.client.hook.get_ptr());
            let (process, first) = launch(&a, &guard, user(2)).await;
            assert_eq!(exit_code(process).await, 1);
            assert_eq!(first.owner, Some(user(1)));
            let (process, second) = launch(&b, &guard, user(1)).await;
            assert_eq!(exit_code(process).await, 0);
            assert_eq!(second.owner, Some(user(2)));
            assert!(!first.compiled.as_ref().unwrap().is_empty());
            assert_eq!(first.compiled, second.compiled);
            epoch.send_modify(|e| e.seq += 1);
            let next = EpochGuard {
                issued_seq: 1,
                receiver: epoch.subscribe(),
            };
            let (replacement, _publisher) = factory(
                next.clone(),
                tx,
                crate::services::test_filesystem_resources(),
                ExecutionCeiling::general(FuelLimits::default()),
            );
            let current = replacement
                .issue_runtime(user(3), FuelLimits::default(), client)
                .await
                .unwrap();
            let live = bytecode(&current)
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let (process, new_launch) = launch(&live, &next, user(1)).await;
            assert_eq!(exit_code(process).await, 0);
            assert_eq!(new_launch.owner, Some(user(3)));
            assert!(bytecode(&full).promise.await.is_err());
            assert!(derive(&a, None, None).await.is_err());
            assert!(b.bytecode_cid_request().send().promise.await.is_err());
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
            server.abort();
        })
        .await;
}

#[tokio::test]
async fn retirement_cancels_compilation_wait_and_breaks_pipeline() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let (tx, mut rx) = mpsc::channel(1);
            let client = ipfs::HttpClient::new("http://127.0.0.1:0".into());
            let make = |ceiling| {
                factory(
                    guard.clone(),
                    tx.clone(),
                    crate::services::test_filesystem_resources(),
                    ceiling,
                )
            };
            let (restricted, _publisher) = make(ExecutionCeiling::images(
                [cell::routing_key::derive(&wat::parse_str(COMMAND).unwrap())],
                FuelLimits::default(),
            ));
            assert!(restricted
                .issue_runtime(user(1), FuelLimits::default(), client.clone())
                .await
                .is_err());
            let (general, _publisher) = make(ExecutionCeiling::general(FuelLimits::default()));
            let runtime = general
                .issue_runtime(user(1), FuelLimits::default(), client)
                .await
                .unwrap();
            let remote: runtime::Client = compat_tests::connect(runtime.client);
            let load = bytecode(&remote);
            let dependent = load.pipeline.get_executor().bytecode_cid_request().send();
            let mut job = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            epoch.send_modify(|e| e.seq += 1);
            tokio::time::timeout(Duration::from_secs(5), job.result_tx.closed())
                .await
                .unwrap();
            let error = load.promise.await.err().unwrap();
            assert_eq!(
                authority::call_failure_code(&error),
                Some(authority::CallFailureCode::StaleEpoch)
            );
            assert!(dependent.promise.await.is_err());
        })
        .await;
}

#[tokio::test]
async fn cancellation_and_retirement_release_retrieval_permits() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (owner, filesystem) = cache::HostFsOwner::start(
                tokio::runtime::Handle::current(),
                cache::HostLimits::new(1, 2, 1).unwrap(),
            )
            .unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let (tx, mut rx) = mpsc::channel(1);
            let (general, _publisher) = factory(
                guard,
                tx,
                filesystem.clone(),
                ExecutionCeiling::general(FuelLimits::default()),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let runtime = general
                .issue_runtime(user(1), FuelLimits::default(), client)
                .await
                .unwrap();
            let remote: runtime::Client = compat_tests::connect(runtime.client);
            let request = || {
                let mut req = remote.load_request();
                req.get()
                    .init_executable()
                    .init_cid()
                    .set_bytes(&cell::routing_key::derive(b"raw").to_bytes());
                req.send()
            };
            for retire in [false, true] {
                let load = request();
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                assert!(filesystem.try_logical_io().is_err());
                let error = request().promise.await.err().unwrap();
                assert_eq!(error.kind, capnp::ErrorKind::Overloaded);
                if retire {
                    epoch.send_modify(|e| e.seq += 1);
                    let error = load.promise.await.err().unwrap();
                    assert_eq!(
                        authority::call_failure_code(&error),
                        Some(authority::CallFailureCode::StaleEpoch)
                    );
                } else {
                    drop(load);
                }
                tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut Vec::new()))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(filesystem.try_logical_io().is_ok());
                assert!(filesystem.try_foreground().is_ok());
                assert!(rx.try_recv().is_err());
            }
            owner.shutdown().await.unwrap();
        })
        .await;
}
