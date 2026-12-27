use std::sync::{Arc, Mutex};

use axum::{body::Bytes, http::StatusCode, routing::get, Router};
use sha2::{Digest, Sha256};

use super::*;

#[allow(dead_code)] // This test uses the HTTP subset of the shared Atom fixture.
#[path = "../support/atom.rs"]
mod atom;

pub(super) fn materialize(home: &Path, api: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .args(["image", "materialize", "--ipfs-url", api])
        .env("HOME", home)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("WW_FHS_ROOT")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn materialize_rejects_implicit_base_and_mutable_inputs() {
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let installed = home.join(".ww/fhs");
    write(&installed, "etc/installed", b"implicit image");
    let path = installed.to_str().unwrap();
    let name = ww::ipns::canonical_name(
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id(),
    );
    let api = "http://127.0.0.1:0";
    let (descriptor, _) = cell::image::encode_whiteout_layer(None, &["/etc/old"]).unwrap();
    let descriptor = descriptor.to_string();
    for (args, expected) in [
        (vec![], "required arguments"),
        (
            vec!["--fhs-root", path, "--root-cid", &descriptor],
            "cannot be used with",
        ),
        (
            vec!["--root-cid", &descriptor],
            "requires a materialized UnixFS directory CID",
        ),
        (
            vec!["--stem", "0x1111111111111111111111111111111111111111"],
            "unexpected argument",
        ),
        (
            vec!["--fhs-root", path, &format!("/ipns/{name}")],
            "requires local or /ipfs/ overlays",
        ),
    ] {
        let output = run(materialize(&home, api).env("WW_FHS_ROOT", path).args(args)).await;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{stderr}");
    }
}

pub(super) fn whiteout(home: &Path, api: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .args(["image", "whiteout", "--ipfs-url", api])
        .env("HOME", home)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_IDENTITY")
        .env_remove("IPFS_API")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn whiteout_authoring_publishes_canonical_retained_descriptors() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);

    // Deletion-only authoring prints the canonical descriptor CID, stores the
    // exact canonical encoding, and retains the descriptor recursively.
    let (expected, bytes) =
        cell::image::encode_whiteout_layer(None, &["/boot/discovery.wasm"]).unwrap();
    let output = run(whiteout(&home, &kubo.url).arg("/boot/discovery.wasm")).await;
    success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        expected.to_string()
    );
    assert_eq!(
        kubo.bytes(&["block", "get", &expected.to_string()]),
        bytes,
        "stored block must be the exact canonical encoding"
    );
    kubo.bytes(&["pin", "ls", "--type=recursive", &expected.to_string()]);

    // Payload authoring references the payload and retains both DAGs.
    let payload = home.join("payload");
    write(&payload, "etc/service/new", b"replacement content");
    let payload_cid = kubo.add(&payload).await;
    let (descriptor, descriptor_bytes) =
        cell::image::encode_whiteout_layer(Some(payload_cid), &["/etc/service"]).unwrap();
    let output = run(whiteout(&home, &kubo.url).args([
        "--payload",
        &payload_cid.to_string(),
        "/etc/service",
    ]))
    .await;
    success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        descriptor.to_string()
    );
    assert_eq!(
        kubo.bytes(&["block", "get", &descriptor.to_string()]),
        descriptor_bytes
    );
    kubo.bytes(&["pin", "ls", "--type=recursive", &payload_cid.to_string()]);
    kubo.bytes(&["pin", "ls", "--type=recursive", &descriptor.to_string()]);
}

#[tokio::test]
async fn whiteout_authoring_fails_closed_without_publishing_a_cid() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);

    // Root removal is rejected before any backend effect.
    let output = run(whiteout(&home, &kubo.url).arg("/")).await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());

    // A format-valid but absent payload fails before the descriptor is
    // stored, so no orphan descriptor block remains.
    let missing = cid::Cid::new_v1(
        0x70,
        cid::multihash::Multihash::wrap(0x12, Sha256::digest(b"never-added").as_slice()).unwrap(),
    );
    let (orphan, _) = cell::image::encode_whiteout_layer(Some(missing), &["/etc/service"]).unwrap();
    let output =
        run(whiteout(&home, &kubo.url).args(["--payload", &missing.to_string(), "/etc/service"]))
            .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("not a retrievable directory"),
        "{diagnostic}"
    );
    // Kubo v0.33.0 reports an absent block with HTTP 500, not 404.
    let stored = reqwest::Client::new()
        .post(format!("{}/api/v0/block/get?arg={}", kubo.url, orphan))
        .send()
        .await
        .unwrap();
    assert!(
        !stored.status().is_success(),
        "a dangling payload stored the descriptor block"
    );
}

#[tokio::test]
async fn authored_descriptor_masks_a_selected_base_image() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    write(&baseline, "boot/kernel.wasm", &kernel());
    write(&baseline, "etc/service/old", b"inherited content");
    let base = kubo.add(&baseline).await;

    let output = run(whiteout(&home, &kubo.url).arg("/etc/service")).await;
    success(&output);
    let descriptor = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // The authored descriptor consumes like any other whole-root overlay.
    let checked = report(
        &run(command(&home, &kubo.url, None).args([
            "--root-cid",
            &base.to_string(),
            &format!("/ipfs/{descriptor}"),
        ]))
        .await,
    );
    let root = checked["effective_root"].as_str().unwrap();
    assert_ne!(root, base.to_string());
    let listing = String::from_utf8(kubo.bytes(&["ls", &format!("/ipfs/{root}/etc")])).unwrap();
    assert!(!listing.contains("service"), "{listing}");
    assert_eq!(
        kubo.bytes(&["cat", &format!("/ipfs/{root}/boot/kernel.wasm")]),
        kernel()
    );
}

struct PublishedImage {
    root: Cid,
    car: tempfile::NamedTempFile,
    excluded: [Cid; 3],
}

impl PublishedImage {
    async fn prepare(sender: &Kubo) -> Self {
        let home = tempfile::tempdir().unwrap();
        let home = real_path(&home);
        let base_path = home.join("base");
        write(&base_path, "boot/kernel.wasm", &kernel());
        write(&base_path, "etc/keep", b"retained sibling");
        write(&base_path, "etc/service/old", b"deleted payload");
        let base = sender.add(&base_path).await;
        let deleted = sender.bytes(&["resolve", &format!("/ipfs/{base}/etc/service/old")]);
        let deleted: Cid = std::str::from_utf8(&deleted)
            .unwrap()
            .trim()
            .strip_prefix("/ipfs/")
            .unwrap()
            .parse()
            .unwrap();
        let payload = home.join("payload");
        write(&payload, "etc/service/new", b"replacement");
        let payload = sender.add(&payload).await;
        let descriptor = put_whiteout(sender, Some(payload), &["/etc/service"]);
        let masking_kernel = put_whiteout(sender, None, &["/boot/kernel.wasm"]);
        let mut command = materialize(&home, &sender.url);
        command.args(["--root-cid", &base.to_string()]);

        let output = run(&mut command).await;
        success(&output);
        assert_eq!(output.stdout, format!("{base}\n").into_bytes());
        let local = run(materialize(&home, &sender.url)
            .arg("--fhs-root")
            .arg(base_path))
        .await;
        success(&local);
        assert_eq!(local.stdout, output.stdout);
        let rejected = run(materialize(&home, &sender.url).args([
            "--root-cid",
            &base.to_string(),
            &format!("/ipfs/{masking_kernel}"),
        ]))
        .await;
        assert!(!rejected.status.success());
        assert!(rejected.stdout.is_empty());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("MissingPath"));

        command.arg(format!("/ipfs/{descriptor}"));
        let output = run(&mut command).await;
        success(&output);
        let root: Cid = std::str::from_utf8(&output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_ne!(root, base);
        assert_eq!(output.stdout, format!("{root}\n").into_bytes());
        let replay = run(&mut command).await;
        success(&replay);
        assert_eq!(replay.stdout, output.stdout);
        let pin = sender.bytes(&["pin", "ls", "--type=recursive", &root.to_string()]);
        assert_eq!(pin, format!("{root} recursive\n").into_bytes());
        sender.bytes(&["repo", "gc"]);
        let car = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            car.path(),
            sender.bytes(&["dag", "export", "--progress=false", &root.to_string()]),
        )
        .unwrap();
        let excluded = [base, deleted, descriptor];
        for cid in &excluded {
            sender.bytes(&["block", "get", &cid.to_string()]);
        }
        Self {
            root,
            car,
            excluded,
        }
    }

    async fn retrieve(&self, receiver: &Kubo, stem_args: &[&str]) {
        let before = receiver.bytes(&["refs", "local"]);
        assert!(!String::from_utf8(before)
            .unwrap()
            .contains(&self.root.to_string()));
        receiver.bytes(&["dag", "import", self.car.path().to_str().unwrap()]);
        let home = tempfile::tempdir().unwrap();
        let home = real_path(&home);
        // A consumer may have a different installed FHS. The Stem selects the
        // complete published image and must preserve its root CID.
        write(
            &home.join(".ww/fhs"),
            "etc/consumer-only",
            b"different baseline",
        );
        let output = run(command(&home, &receiver.url, None).args(stem_args)).await;
        assert_eq!(report(&output)["effective_root"], self.root.to_string());
        let root = format!("/ipfs/{}", self.root);
        assert_eq!(
            receiver.bytes(&["cat", &format!("{root}/etc/keep")]),
            b"retained sibling"
        );
        assert_eq!(
            receiver.bytes(&["cat", &format!("{root}/etc/service/new")]),
            b"replacement"
        );
        let listing = receiver.bytes(&["ls", &format!("{root}/etc/service")]);
        let listing = std::str::from_utf8(&listing).unwrap();
        let names: Vec<_> = listing
            .lines()
            .filter_map(|line| line.split_whitespace().last())
            .collect();
        assert_eq!(names, ["new"]);
        let stored = receiver.bytes(&["refs", "local"]);
        let stored = std::str::from_utf8(&stored).unwrap();
        for excluded in &self.excluded {
            assert!(!stored
                .lines()
                .any(|cid| cid.parse::<Cid>().unwrap().hash() == excluded.hash()));
        }
    }
}

#[tokio::test]
async fn materialized_image_is_retrievable_through_signed_ipns() {
    let Some(sender) = Kubo::start() else { return };
    let image = PublishedImage::prepare(&sender).await;
    let receiver = Kubo::start().unwrap();
    let key = libp2p::identity::Keypair::generate_ed25519();
    let name = ww::ipns::canonical_name(key.public().to_peer_id());
    let record = Arc::new(Mutex::new(None::<Bytes>));
    let entry = get({
        let record = record.clone();
        move || async move {
            let record = record
                .lock()
                .unwrap()
                .clone()
                .ok_or(StatusCode::NOT_FOUND)?;
            Ok::<_, StatusCode>((
                [(
                    axum::http::header::CONTENT_TYPE,
                    ww::ipns::IPNS_RECORD_MEDIA_TYPE,
                )],
                record,
            ))
        }
    })
    .put(move |body: Bytes| async move {
        *record.lock().unwrap() = Some(body);
        StatusCode::OK
    });
    let app = Router::new()
        .route(
            "/routing/v1/ipns/not-an-ipns-name",
            get(|| async { StatusCode::BAD_REQUEST }),
        )
        .route(&format!("/routing/v1/ipns/{name}"), entry);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let routing = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let state = tempfile::tempdir().unwrap();
    let mut publisher = ww::ipns::Publisher::open(
        key,
        ww::ipns::RoutingClient::new(routing.clone()).unwrap(),
        state.path(),
    )
    .unwrap();
    publisher.publish(image.root).await.unwrap();
    image
        .retrieve(
            &receiver,
            &["--ipns-stem", &name, "--ipns-routing-url", &routing],
        )
        .await;
    server.abort();
}

#[tokio::test]
#[ignore = "requires local Anvil, Forge, and the isolated Kubo fixture"]
async fn materialized_image_is_retrievable_through_atom() {
    let sender = Kubo::start().expect("set WW_TEST_REQUIRE_KUBO=1 for the Atom publication test");
    let image = PublishedImage::prepare(&sender).await;
    let receiver = Kubo::start().unwrap();
    let atom = atom::AtomFixture::start(Path::new(env!("CARGO_MANIFEST_DIR"))).await;
    atom.set_head(&image.root).await;
    image
        .retrieve(
            &receiver,
            &[
                "--stem",
                &atom.contract_address,
                "--chain-id",
                &atom::ANVIL_CHAIN_ID.to_string(),
                "--rpc-url",
                &atom.rpc_url,
            ],
        )
        .await;
}
