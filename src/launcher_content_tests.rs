//! Exercise the real launcher against a disposable Kubo block endpoint.
use super::issuance::{ExecutionCeiling, ExecutionFactory};
use super::ownership_tests::{observe_next, read_handoff};
use super::*;
use crate::services::{CompilationService, Service};
use axum::{extract::Query, http::StatusCode, routing::post, Router};
use cell::executable::{Executable, LoadOutcome};
use cid::{multihash::Multihash, Cid};
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use system_capnp::{executor, runtime};

#[derive(Default)]
pub(super) struct Store {
    pub(super) backing: HashMap<Cid, Vec<u8>>,
    local: HashMap<Cid, Vec<u8>>,
    hits: usize,
    pub(super) reads: usize,
}

impl Store {
    pub(super) fn insert(&mut self, codec: u64, bytes: Vec<u8>) -> Cid {
        let hash = Multihash::wrap(0x12, &Sha256::digest(&bytes)).unwrap();
        let cid = Cid::new_v1(codec, hash);
        self.backing.insert(cid, bytes);
        cid
    }

    // DAG-PB directory with a single "app" link and its varint-encoded Tsize.
    pub(super) fn directory(&mut self, target: Cid, mut size: usize) -> Cid {
        let mut directory = vec![18, 0, 10, 36];
        directory.extend(target.to_bytes());
        directory.extend([18, 3, b'a', b'p', b'p', 24]);
        while size >= 128 {
            directory.push((size as u8 & 0x7f) | 0x80);
            size >>= 7;
        }
        directory.push(size as u8);
        directory[1] = (directory.len() - 2).try_into().unwrap();
        directory.extend([10, 2, 8, 1]);
        self.insert(0x70, directory)
    }

    fn fetch(&mut self, cid: Cid) -> Result<Vec<u8>, StatusCode> {
        self.reads += 1;
        if let Some(bytes) = self.local.get(&cid) {
            self.hits += 1;
            return Ok(bytes.clone());
        }
        let bytes = self.backing.get(&cid).ok_or(StatusCode::NOT_FOUND)?;
        self.local.insert(cid, bytes.clone());
        Ok(bytes.clone())
    }
}

fn write_input(mut wire: system_capnp::executable::Builder<'_>, input: &Executable<'_>) {
    match input {
        Executable::Bytecode(bytes) => wire.set_bytecode(bytes),
        Executable::Cid(cid) => wire.set_cid(&cid.to_bytes()),
        Executable::Unixfs { root, components } => {
            let mut path = wire.init_unixfs();
            path.reborrow().set_root(&root.to_bytes());
            path.set_path(components.join("/").as_str());
        }
    }
}

pub(super) async fn pull(
    runtime: &runtime::Client,
    input: &Executable<'_>,
) -> capnp::Result<(Cid, Cid)> {
    let mut request = runtime.pull_request();
    write_input(request.get().init_source().init_wasm(), input);
    let response = request.send().promise.await?;
    let system_capnp::acquisition::Wasm(file) = response.get()?.get_acquisition()?.which()? else {
        panic!("wrong acquisition type")
    };
    let file = file?;
    Ok((
        Cid::try_from(file.get_executable_cid()?).unwrap(),
        Cid::try_from(file.get_source_file()?).unwrap(),
    ))
}

#[tokio::test]
async fn runtime_pull_verifies_bytes_without_compiling_or_granting_traversal() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = b"content without a Wasm header";
            let expected = cell::routing_key::derive(bytes);
            let mut blocks = Store::default();
            let raw = blocks.insert(0x55, bytes.to_vec());
            let root = blocks.directory(raw, bytes.len());
            blocks.backing.insert(expected, bytes.to_vec());
            let corrupt = blocks.insert(0x55, b"wrong".to_vec());
            blocks.backing.insert(corrupt, b"other".to_vec());
            let store = Arc::new(Mutex::new(blocks));
            let (client, server) = serve(store.clone()).await;
            let (runtime, _publisher, shutdown, compiler) = provider(client).await;
            let file = Executable::Unixfs {
                root,
                components: vec!["app".into()],
            };
            assert_eq!(pull(&runtime, &file).await.unwrap(), (expected, raw));
            assert!(load(&runtime, file).await.is_err());
            assert!(pull(&runtime, &Executable::Cid(corrupt)).await.is_err());
            assert!(pull(&runtime, &Executable::Cid(root)).await.is_err());
            assert!(pull(&runtime, &Executable::Bytecode(bytes)).await.is_err());
            let mut restrict = runtime.with_limits_request();
            let mut scope = restrict.get().init_scope();
            scope.set_acquire_wasm(true);
            scope.init_wasm().init_only(1).set(0, &expected.to_bytes());
            let exact = restrict
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_runtime()
                .unwrap();
            assert_eq!(
                pull(&exact, &Executable::Cid(expected)).await.unwrap(),
                (expected, expected)
            );
            let reads = store.lock().unwrap().reads;
            assert!(pull(&exact, &Executable::Cid(raw)).await.is_err());
            assert!(pull(&exact, &Executable::Cid(root)).await.is_err());
            let mut restrict = exact.with_limits_request();
            restrict.get().init_scope().init_wasm().set_any(());
            let dropped = restrict
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_runtime()
                .unwrap();
            assert!(pull(&dropped, &Executable::Cid(expected)).await.is_err());
            assert_eq!(store.lock().unwrap().reads, reads);
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
            server.abort();
        })
        .await;
}

pub(super) async fn load(
    runtime: &runtime::Client,
    input: Executable<'_>,
) -> capnp::Result<LoadOutcome> {
    let mut request = runtime.load_request();
    write_input(request.get().init_executable(), &input);
    let call = request.send();
    let dependent = call.pipeline.get_executor().executable_cid_request().send();
    let response = call.promise.await;
    let identity = dependent.promise.await;
    if response.is_err() {
        assert!(identity.is_err());
    }
    let outcome = input.read_outcome(response?.get()?).unwrap();
    if let LoadOutcome::Loaded { bytecode_cid, .. } = &outcome {
        assert_eq!(identity.unwrap().get()?.get_cid()?, bytecode_cid.to_bytes());
    } else {
        assert!(identity.is_err());
    }
    Ok(outcome)
}

impl ExecutionFactory {
    pub(super) async fn issue_runtime(
        &self,
        owner: UserId,
        limits: FuelLimits,
        client: ipfs::HttpClient,
    ) -> capnp::Result<runtime::Client> {
        use authority::ExecutionIssuer;
        let attempt = self.clone().with_content_client(client).begin()?;
        let mut request = attempt.issuer.runtime_request();
        let mut scope = request.get().init_scope();
        scope.reborrow().init_wasm().set_any(());
        scope.set_acquire_wasm(true);
        if let Some(fuel) = limits.lifetime {
            request
                .get()
                .get_limits()
                .unwrap()
                .get_wasm()
                .unwrap()
                .init_lifetime()
                .set_restrict_to(fuel);
        }
        if let Some(fuel) = limits.per_epoch {
            request
                .get()
                .get_limits()
                .unwrap()
                .get_wasm()
                .unwrap()
                .init_per_interval()
                .set_restrict_to(fuel.get());
        }
        let grant = request.send().promise.await?.get()?.get_runtime()?;
        attempt.seal().commit_for_test(owner, || Ok(()))?;
        Ok(grant)
    }
}

async fn provider(
    client: ipfs::HttpClient,
) -> (
    runtime::Client,
    cell::engine::EpochPublisher,
    tokio::sync::watch::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let (engine, publisher) = cell::engine::runtime_engine().unwrap();
    let (tx, request_rx) = mpsc::channel(4);
    let (shutdown, shutdown_rx) = tokio::sync::watch::channel(());
    let compiler =
        tokio::task::spawn_blocking(move || CompilationService { request_rx }.run(shutdown_rx));
    let factory = ExecutionFactory::new(
        false,
        EpochGuard::fixed(authority::Epoch::zero()),
        engine,
        Some(tx),
        CachePolicy::Shared,
        crate::services::test_filesystem_resources(),
        None,
        OutboundRegistry::default(),
        ExecutionCeiling::general(FuelLimits::default()),
    );
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let owner = UserId::from_public_key(&key.verifying_key()).unwrap();
    let grant = factory
        .issue_runtime(owner, FuelLimits::default(), client)
        .await
        .unwrap();
    let runtime: runtime::Client = compat_tests::connect(grant.client);
    (runtime, publisher, shutdown, compiler)
}

pub(super) async fn serve(
    store: Arc<Mutex<Store>>,
) -> (ipfs::HttpClient, tokio::task::JoinHandle<()>) {
    let route = post(
        move |Query(query): Query<HashMap<String, String>>| async move {
            let cid = query["arg"].parse().unwrap();
            store.lock().unwrap().fetch(cid)
        },
    );
    let app = Router::new().route("/api/v0/block/get", route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    (client, server)
}

#[tokio::test]
async fn verified_content_preserves_identity_and_pipeline_outcomes() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut blocks = Store::default();
            let bytes = wat::parse_str("(component)").unwrap();
            let expected = cell::routing_key::derive(&bytes);
            let raw = blocks.insert(0x55, bytes.clone());

            // DAG-PB File with eight inline bytes, then a directory containing "app".
            assert_eq!(bytes.len(), 8);
            let mut inline = vec![10, 14, 8, 2, 18, 8];
            inline.extend_from_slice(&bytes);
            inline.extend([24, 8]);
            let file = blocks.insert(0x70, inline);
            let root = blocks.directory(file, 16);
            let malformed = blocks.insert(0x70, vec![0xff]);
            let invalid_component = blocks.insert(0x55, b"invalid".to_vec());

            let store = Arc::new(Mutex::new(blocks));
            let (client, server) = serve(store.clone()).await;
            let (runtime, _publisher, shutdown, compiler) = provider(client).await;
            let path = |name: &str| Executable::Unixfs {
                root,
                components: vec![name.into()],
            };

            for (input, source) in [
                (Executable::Bytecode(&bytes), None),
                (Executable::Cid(raw), Some(raw)),
                (Executable::Cid(file), Some(file)),
                (path("app"), Some(file)),
            ] {
                let LoadOutcome::Loaded {
                    bytecode_cid,
                    source_file,
                    ..
                } = load(&runtime, input).await.unwrap()
                else {
                    panic!("expected successful load")
                };
                assert_eq!(bytecode_cid, expected);
                assert_eq!(source_file, source);
            }
            let hits = store.lock().unwrap().hits;
            assert!(matches!(
                load(&runtime, path("app")).await.unwrap(),
                LoadOutcome::Loaded { .. }
            ));
            assert!(store.lock().unwrap().hits >= hits + 2);
            let directory = load(&runtime, Executable::Cid(root)).await.unwrap();
            assert!(matches!(directory, LoadOutcome::Directory(cid) if cid == root));
            assert!(matches!(
                load(&runtime, path("missing")).await.unwrap(),
                LoadOutcome::Missing
            ));
            for cid in [malformed, invalid_component] {
                assert!(load(&runtime, Executable::Cid(cid)).await.is_err());
            }

            // A warm compilation must never bypass verification of the selected file.
            let other = wat::parse_str("(component (type (list u8)))").unwrap();
            store.lock().unwrap().local.insert(raw, other);
            assert!(load(&runtime, Executable::Cid(raw)).await.is_err());
            store.lock().unwrap().local.get_mut(&file).unwrap()[6] ^= 1;
            assert!(load(&runtime, path("app")).await.is_err());
            {
                let mut store = store.lock().unwrap();
                store.local.remove(&file);
                store.backing.remove(&file);
            }
            assert!(load(&runtime, path("app")).await.is_err());
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
            server.abort();
        })
        .await;
}

async fn load_executor(
    runtime: &runtime::Client,
    input: Executable<'_>,
    expected: &[u8],
) -> capnp::Result<executor::Client> {
    let mut request = runtime.load_request();
    let mut wire = request.get().init_executable();
    match &input {
        Executable::Bytecode(bytes) => wire.set_bytecode(bytes),
        Executable::Cid(cid) => wire.set_cid(&cid.to_bytes()),
        Executable::Unixfs { root, components } => {
            let mut path = wire.init_unixfs();
            path.reborrow().set_root(&root.to_bytes());
            path.set_path(components.join("/").as_str());
        }
    }
    let response = request.send().promise.await?;
    let reply = response.get()?;
    let LoadOutcome::Loaded {
        executor,
        bytecode_cid,
        ..
    } = input
        .read_outcome(reply)
        .map_err(|error| capnp::Error::failed(error.to_string()))?
    else {
        return Err(capnp::Error::failed(
            "expected a loaded content executable".into(),
        ));
    };
    assert_eq!(bytecode_cid, cell::routing_key::derive(expected));
    Ok(executor)
}

#[tokio::test]
async fn content_loaded_executor_preserves_ownership_and_instance_id() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = wat::parse_str(fuel_tests::COMMAND).unwrap();
            let mut blocks = Store::default();
            let raw = blocks.insert(0x55, bytes.clone());
            let root = blocks.directory(raw, bytes.len());
            let store = Arc::new(Mutex::new(blocks));
            let (client, server) = serve(store.clone()).await;
            let (runtime, _publisher, shutdown, compiler) = provider(client).await;
            let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
            let owner = UserId::from_public_key(&key.verifying_key()).unwrap();
            let (_epoch, receiver) = tokio::sync::watch::channel(authority::Epoch::zero());
            let child = authority::membrane_client(receiver, b"child");
            for input in [
                Executable::Cid(raw),
                Executable::Unixfs {
                    root,
                    components: vec!["app".into()],
                },
            ] {
                let executor = load_executor(&runtime, input, &bytes).await.unwrap();
                let observed = observe_next();
                let mut request = executor.spawn_request();
                request.get().set_membrane(child.clone());
                let response = request.send().promise.await.unwrap();
                let (process, id) = read_handoff(response.get().unwrap());
                let launch = observed.await.unwrap();
                assert_eq!(launch.instance_id, id);
                assert_eq!(launch.owner, Some(owner));
                assert_eq!(fuel_tests::exit_code(process).await, 0);
                assert_eq!(launch.at_cleanup.await.unwrap(), (id, Some(owner), None));
            }
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
            server.abort();
        })
        .await;
}

#[path = "../tests/support/isolated_kubo.rs"]
mod isolated_kubo;

use isolated_kubo::Kubo;

fn output(node: &Kubo, args: &[&str]) -> String {
    String::from_utf8(node.bytes(args))
        .unwrap()
        .trim()
        .to_owned()
}

fn local(node: &Kubo, cid: Cid) -> bool {
    // Kubo indexes local blocks by multihash and can print another codec.
    output(node, &["refs", "local"])
        .lines()
        .any(|line| line.parse::<Cid>().unwrap().hash() == cid.hash())
}

#[tokio::test]
#[ignore = "requires two loopback peers and an offline Kubo 0.33.0 repository"]
async fn kubo_peer_cold_warm_and_unavailable() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let start = || Kubo::start_with_swarm(true).expect("set WW_TEST_REQUIRE_KUBO=1");
            let source = start();
            let receiver = start();
            let package = tempfile::tempdir().unwrap();
            let bin = package.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let app = bin.join("app");
            let bytes = wat::parse_str(fuel_tests::COMMAND).unwrap();
            let expected = cell::routing_key::derive(&bytes);
            std::fs::write(&app, &bytes).unwrap();
            let add = |node: &Kubo, flags: &[&str], path: &std::path::Path| -> Cid {
                let mut args = vec!["add", "-Q", "--pin=false", "--cid-version=1"];
                args.extend_from_slice(flags);
                args.push(path.to_str().unwrap());
                output(node, &args).parse().unwrap()
            };
            let raw = add(&source, &["--raw-leaves=true"], &app);
            let inline = add(&source, &["--raw-leaves=false"], &app);
            let chunked = add(&source, &["--raw-leaves=true", "--chunker=size-64"], &app);
            let tree = |node: &Kubo| add(node, &["-r", "--raw-leaves=false"], package.path());
            let root = tree(&source);
            assert_eq!(raw.codec(), 0x55);
            assert_eq!(inline.codec(), 0x70);
            assert!(output(&source, &["refs", &inline.to_string()]).is_empty());
            assert!(!output(&source, &["refs", &chunked.to_string()]).is_empty());
            let path = |name: &str| Executable::Unixfs {
                root,
                components: vec!["bin".into(), name.into()],
            };
            for cid in [root, raw, inline, chunked] {
                assert!(!local(&receiver, cid));
            }
            let addr = output(&source, &["id", "-f", "<addrs>"])
                .lines()
                .find(|a| a.starts_with("/ip4/127.0.0.1/tcp/"))
                .unwrap()
                .to_owned();
            receiver.bytes(&["swarm", "connect", &addr]);
            let (runtime, _publisher, shutdown, compiler) =
                provider(ipfs::HttpClient::new(receiver.url.clone())).await;
            let check = || async {
                for (input, file) in [
                    (path("app"), inline),
                    (Executable::Cid(raw), raw),
                    (Executable::Cid(inline), inline),
                    (Executable::Cid(chunked), chunked),
                ] {
                    assert_eq!(pull(&runtime, &input).await.unwrap(), (expected, file));
                    let LoadOutcome::Loaded {
                        bytecode_cid,
                        source_file,
                        ..
                    } = load(&runtime, input).await.unwrap()
                    else {
                        panic!("expected executable")
                    };
                    assert_eq!(bytecode_cid, expected);
                    assert_eq!(source_file, Some(file));
                    assert_ne!(file, expected);
                    assert_ne!(root, expected);
                }
            };
            check().await;
            drop(source);
            for cid in [root, raw, inline, chunked] {
                assert!(local(&receiver, cid));
            }
            check().await;
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();

            // Offline mode makes a missing target fail immediately. The parent
            // directory still authenticates both the link and its absent sibling.
            let offline = Kubo::start().unwrap();
            assert_eq!(tree(&offline), root);
            offline.bytes(&["block", "rm", &inline.to_string()]);
            assert!(!local(&offline, inline));
            let (runtime, _publisher, shutdown, compiler) =
                provider(ipfs::HttpClient::new(offline.url.clone())).await;
            assert!(matches!(
                load(&runtime, path("absent")).await.unwrap(),
                LoadOutcome::Missing
            ));
            assert!(load(&runtime, path("app")).await.is_err());
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
        })
        .await;
}
