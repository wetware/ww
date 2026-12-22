//! End-to-end integration test: Runtime/Executor + echo cell.
//!
//! Validates the full pipeline:
//!   1. Load echo WASM binary
//!   2. Set up Cap'n Proto RPC (in-memory, no network)
//!   3. Get Runtime from membrane graft
//!   4. Runtime.load(Executable.bytecode) → Executor and LoadOutcome
//!   5. Executor.spawn(args, env) → Process
//!   6. Write to Process.stdin, read from Process.stdout
//!   7. Verify echo round-trip
//!
//! Run: cargo run --example echo_handler_e2e

use ww::launcher::create_runtime_client;
use ww::rpc::CachePolicy;
use ww::system_capnp;

fn filesystem_resources() -> std::sync::Arc<cache::HostResources> {
    static RESOURCES: std::sync::OnceLock<std::sync::Arc<cache::HostResources>> =
        std::sync::OnceLock::new();
    std::sync::Arc::clone(RESOURCES.get_or_init(|| {
        let (owner, resources) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(128, 65, 64).unwrap(),
        )
        .expect("example filesystem authority");
        Box::leak(Box::new(owner));
        resources
    }))
}

/// Create a Runtime client for testing with a fixed epoch-zero guard.
fn setup_runtime() -> system_capnp::runtime::Client {
    let (runtime_engine, mut publisher) =
        ww::cell::engine::runtime_engine().expect("example runtime engine");
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(
            ww::cell::sched::EPOCH_TICK_MS,
        ));
        interval.tick().await;
        loop {
            interval.tick().await;
            publisher.tick();
        }
    });
    create_runtime_client(
        false,
        authority::EpochGuard::fixed(authority::Epoch::zero()),
        runtime_engine,
        None,
        CachePolicy::Shared,
        filesystem_resources(),
    )
}

fn minimal_membrane() -> system_capnp::membrane::Client {
    let (_sender, receiver) = tokio::sync::watch::channel(authority::Epoch::zero());
    authority::membrane_client(receiver, b"test-peer")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Initialize tracing for visibility
    tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_target(false)
        .init();

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let echo_wasm = std::fs::read("examples/echo/bin/echo.wasm")
                .expect("build the echo example with `make -C examples/echo`");
            println!("Echo Cell E2E Test");
            println!("=====================\n");

            let runtime = setup_runtime();
            let membrane = minimal_membrane();

            // Load echo WASM via runtime.load() → Executor
            let mut load_req = runtime.load_request();
            load_req.get().init_executable().set_bytecode(&echo_wasm);
            let load_resp = load_req.send().promise.await.unwrap();
            let executor =
                cell::executable::loaded_bytecode(&echo_wasm, load_resp.get().unwrap()).unwrap();

            // ─── Test 1: Executor.spawn() ───
            println!("--- Test 1: Executor.spawn() ---");
            {
                let mut request = executor.spawn_request();
                request.get().set_membrane(membrane.clone());
                let spawn_resp = request.send().promise.await.unwrap();
                let process = spawn_resp.get().unwrap().get_process().unwrap();

                // Write to stdin
                let stdin_resp = process.stdin_request().send().promise.await.unwrap();
                let stdin = stdin_resp.get().unwrap().get_stream().unwrap();
                let mut write_req = stdin.write_request();
                write_req.get().set_data(b"hello from spawn");
                write_req.send().promise.await.unwrap();
                stdin.close_request().send().promise.await.unwrap();

                // Read from stdout
                let stdout_resp = process.stdout_request().send().promise.await.unwrap();
                let stdout = stdout_resp.get().unwrap().get_stream().unwrap();
                let mut read_req = stdout.read_request();
                read_req.get().set_max_bytes(65536);
                let read_resp = read_req.send().promise.await.unwrap();
                let data = read_resp.get().unwrap().get_data().unwrap();

                assert_eq!(data, b"hello from spawn", "spawn echo failed");
                println!("  [OK] Echo round-trip: 'hello from spawn'");

                // Wait for exit
                let wait_resp = process.wait_request().send().promise.await.unwrap();
                let exit_code = wait_resp.get().unwrap().get_exit_code();
                assert_eq!(exit_code, 0, "expected exit code 0");
                println!("  [OK] Exit code: {exit_code}");
            }

            // ─── Test 2: Executor is reusable (multiple spawns) ───
            println!("\n--- Test 2: Executor (multiple spawns) ---");
            {
                // Spawn first instance
                let mut request = executor.spawn_request();
                request.get().set_membrane(membrane.clone());
                let spawn_resp = request.send().promise.await.unwrap();
                let process = spawn_resp.get().unwrap().get_process().unwrap();

                let stdin_resp = process.stdin_request().send().promise.await.unwrap();
                let stdin = stdin_resp.get().unwrap().get_stream().unwrap();
                let mut write_req = stdin.write_request();
                write_req.get().set_data(b"hello from Executor");
                write_req.send().promise.await.unwrap();
                stdin.close_request().send().promise.await.unwrap();

                let stdout_resp = process.stdout_request().send().promise.await.unwrap();
                let stdout = stdout_resp.get().unwrap().get_stream().unwrap();
                let mut read_req = stdout.read_request();
                read_req.get().set_max_bytes(65536);
                let read_resp = read_req.send().promise.await.unwrap();
                let data = read_resp.get().unwrap().get_data().unwrap();

                assert_eq!(data, b"hello from Executor");
                println!("  [OK] Echo round-trip: 'hello from Executor'");

                let wait_resp = process.wait_request().send().promise.await.unwrap();
                assert_eq!(wait_resp.get().unwrap().get_exit_code(), 0);
                println!("  [OK] Exit code: 0");

                // Spawn second instance (verifies Executor is reusable)
                let mut request = executor.spawn_request();
                request.get().set_membrane(membrane.clone());
                let spawn_resp2 = request.send().promise.await.unwrap();
                let process2 = spawn_resp2.get().unwrap().get_process().unwrap();

                let stdin_resp2 = process2.stdin_request().send().promise.await.unwrap();
                let stdin2 = stdin_resp2.get().unwrap().get_stream().unwrap();
                let mut write_req2 = stdin2.write_request();
                write_req2.get().set_data(b"second spawn");
                write_req2.send().promise.await.unwrap();
                stdin2.close_request().send().promise.await.unwrap();

                let stdout_resp2 = process2.stdout_request().send().promise.await.unwrap();
                let stdout2 = stdout_resp2.get().unwrap().get_stream().unwrap();
                let mut read_req2 = stdout2.read_request();
                read_req2.get().set_max_bytes(65536);
                let read_resp2 = read_req2.send().promise.await.unwrap();
                let data2 = read_resp2.get().unwrap().get_data().unwrap();

                assert_eq!(data2, b"second spawn");
                println!("  [OK] Second spawn echo: 'second spawn'");

                let wait_resp2 = process2.wait_request().send().promise.await.unwrap();
                assert_eq!(wait_resp2.get().unwrap().get_exit_code(), 0);
                println!("  [OK] Second spawn exit code: 0");
            }

            println!("\n=====================");
            println!("ALL TESTS PASSED");
        })
        .await;
}
