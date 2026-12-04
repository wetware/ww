use super::*;
use axum::http::{StatusCode, Uri};
use axum::routing::post;
use std::sync::Mutex;

struct BlockReplacement {
    requested_cid: String,
    previous_bytes: Vec<u8>,
}

/// Relay the stat and block reads to isolated Kubo. For one selected block,
/// return the corresponding block from a different, valid fixture version.
async fn block_fixture(
    kubo: &isolated_kubo::Kubo,
    mismatch: Arc<Mutex<Option<BlockReplacement>>>,
    changed: Arc<AtomicUsize>,
) -> ww::ipfs::HttpClient {
    let backend = kubo.url.clone();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let router = axum::Router::new().fallback(post(move |uri: Uri| {
        let client = client.clone();
        let backend = backend.clone();
        let mismatch = mismatch.clone();
        let changed = changed.clone();
        async move {
            let response = client.post(format!("{backend}{uri}")).send().await.unwrap();
            let status = response.status();
            let mut bytes = response.bytes().await.unwrap().to_vec();
            if status == StatusCode::OK && uri.path() == "/api/v0/block/get" {
                let key = mismatch.lock().unwrap();
                if let Some(replacement) = key.as_ref().filter(|replacement| {
                    uri.query().and_then(|query| query.strip_prefix("arg="))
                        == Some(replacement.requested_cid.as_str())
                }) {
                    assert_eq!(bytes.len(), replacement.previous_bytes.len());
                    bytes.clone_from(&replacement.previous_bytes);
                    changed.fetch_add(1, Ordering::SeqCst);
                }
            }
            (status, bytes)
        }
    }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    ww::ipfs::HttpClient::new(format!("http://{addr}"))
}

#[test]
fn explicit_guest_reads_verify_chunked_files_and_retry() {
    let Some(kubo) = isolated_kubo::Kubo::start() else {
        return;
    };
    let wasm = probe_bytes();
    const CONTENT: &str = "first chunk and last chunk";
    let tree = tempfile::tempdir().unwrap();
    std::fs::create_dir(tree.path().join("nested")).unwrap();
    std::fs::write(tree.path().join("nested/file"), CONTENT).unwrap();
    std::fs::create_dir(tree.path().join("previous")).unwrap();
    std::fs::write(
        tree.path().join("previous/file"),
        CONTENT.to_ascii_uppercase(),
    )
    .unwrap();
    let cli = |args: &[&str]| {
        String::from_utf8(kubo.bytes(args))
            .unwrap()
            .trim()
            .to_owned()
    };
    let root = cli(&[
        "add",
        "-Qr",
        "--cid-version=1",
        "--pin=false",
        "--chunker=size-8",
        "--raw-leaves=true",
        tree.path().to_str().unwrap(),
    ]);
    let nested_path = format!("/ipfs/{root}/nested");
    let file_path = format!("{nested_path}/file");
    let directory = cli(&["resolve", &nested_path]);
    let file = cli(&["resolve", &file_path]);
    let links = cli(&["refs", &file]);
    let chunks = links.lines().collect::<Vec<_>>();
    assert!(chunks.len() > 1, "fixture must have linked chunks");

    let previous_dir = cli(&["resolve", &format!("/ipfs/{root}/previous")]);
    let previous_file = cli(&["resolve", &format!("/ipfs/{root}/previous/file")]);
    let previous_chunks = cli(&["refs", &previous_file]);
    let previous_chunk = previous_chunks.lines().last().unwrap();

    let local = tokio::task::LocalSet::new();
    local.block_on(&tokio::runtime::Runtime::new().unwrap(), async {
        let mismatch = Arc::new(Mutex::new(None));
        let changed = Arc::new(AtomicUsize::new(0));
        let client = block_fixture(&kubo, mismatch.clone(), changed.clone()).await;
        let host = support::filesystem_resources();
        let cache = Arc::new(
            cache::PinsetCache::new(
                Arc::new(ww::deployment::RetainedPinner::new(client)),
                1024,
                host.clone(),
            )
            .await
            .unwrap(),
        );
        let ticked = TickedExecutor::new();
        let runtime = create_runtime_client_with_pinset(
            false,
            fixed_epoch_zero_guard(),
            ticked.runtime_engine(),
            None,
            CachePolicy::Shared,
            Some(cache.clone()),
            host,
        );
        let executor = load_executor(&runtime, &wasm).await;
        let read = async |path: &str| {
            probe_report(
                &executor,
                "cid-open",
                &[("WW_PROBE_KNOWN_CID_PATH", path)],
                &[],
            )
            .await
        };
        // Nested lookups must verify each directory, and a direct file open
        // must verify the final chunk even after earlier chunks have passed.
        for (path, bad_block, previous) in [
            (
                &file_path,
                directory.trim_start_matches("/ipfs/"),
                previous_dir.as_str(),
            ),
            (&file, *chunks.last().unwrap(), previous_chunk),
        ] {
            *mismatch.lock().unwrap() = Some(BlockReplacement {
                requested_cid: bad_block.to_owned(),
                previous_bytes: kubo.bytes(&["block", "get", previous]),
            });
            let before = changed.load(Ordering::SeqCst);
            let report = read(path).await;
            assert!(
                changed.load(Ordering::SeqCst) > before,
                "fixture did not substitute {bad_block}"
            );
            assert_eq!(
                report["opened"], false,
                "guest received descriptor: {report}"
            );
            for entry in walkdir::WalkDir::new(cache.staging_dir()) {
                let entry = entry.unwrap();
                assert!(
                    !entry.file_type().is_file(),
                    "failed open left {}",
                    entry.path().display()
                );
            }
            *mismatch.lock().unwrap() = None;
            let report = read(path).await;
            assert_eq!(
                report,
                serde_json::json!({"opened": true, "content": CONTENT})
            );
        }
    });
}
