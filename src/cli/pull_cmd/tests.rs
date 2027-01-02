use super::*;
use clap::Parser;
use ww::system_capnp::{executable, pull_source};

const ROOT: &str = "bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354";
const BYTES: &[u8] = b"ordinary file";

fn parse(args: &[&str]) -> PullArgs {
    let cli = crate::Cli::try_parse_from(args).unwrap();
    let crate::Commands::Pull(args) = cli.command else {
        panic!("expected pull");
    };
    args
}

#[test]
fn bare_pull_accepts_immutable_files_and_rejects_other_content_flags() {
    let args = parse(&[
        "ww",
        "pull",
        "--host",
        "mikel",
        &format!("/ipfs/{ROOT}/dir/app"),
    ]);
    assert_eq!(args.host.as_deref(), Some("mikel"));
    assert!(
        matches!(args.source().unwrap(), Source::File { root, components }
        if root.to_string() == ROOT && components == ["dir", "app"])
    );
    for input in [
        "rust:bookworm",
        "./a.wasm",
        "/ipfs/notacid",
        &format!("/ipfs/{ROOT}/../app"),
    ] {
        assert!(parse(&["ww", "pull", input]).source().is_err());
    }
    for flag in ["--wasm", "--glia"] {
        assert!(crate::Cli::try_parse_from(["ww", "pull", flag, ROOT]).is_err());
    }
    assert!(crate::Cli::try_parse_from(["ww", "pull", "--port", "2026", ROOT]).is_err());
}

#[cfg(not(native_pull))]
#[test]
fn container_requires_native_pull() {
    assert!(parse(&["ww", "pull", "--container", "rust:bookworm"])
        .source()
        .is_err());
}

#[tokio::test]
async fn local_pull_verifies_raw_bytes_without_compilation() {
    use axum::{routing::post, Router};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/api/v0/block/get", post(|| async { BYTES }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cid = routing_key::derive(BYTES);
    let source = parse(&["ww", "pull", &cid.to_string()]).source().unwrap();
    assert_eq!(
        source.local(endpoint.clone()).await.unwrap(),
        file_report(cid, cid)
    );
    let wrong = routing_key::derive(b"wrong");
    let source = parse(&["ww", "pull", &wrong.to_string()]).source().unwrap();
    assert!(source.local(endpoint).await.is_err());
    server.abort();
}

struct RuntimeStub;

impl runtime::Server for RuntimeStub {
    async fn pull(
        self: capnp::capability::Rc<Self>,
        params: runtime::PullParams,
        mut results: runtime::PullResults,
    ) -> capnp::Result<()> {
        let out = results.get().init_acquisition();
        match params.get()?.get_source()?.which()? {
            pull_source::Wasm(input) => {
                match input?.which()? {
                    executable::Cid(_) => {}
                    executable::Unixfs(path) => {
                        let path = path?;
                        assert_eq!(path.get_root()?, ROOT.parse::<Cid>().unwrap().to_bytes());
                        assert_eq!(path.get_path()?.to_str()?, "dir/app");
                    }
                    _ => panic!("expected cid or unixfs"),
                }
                let mut file = out.init_wasm();
                let cid = routing_key::derive(BYTES).to_bytes();
                file.set_executable_cid(&cid);
                file.set_source_file(&cid);
            }
            #[cfg(native_pull)]
            pull_source::Container(input) => {
                use ww::system_capnp::container_source;
                let input = input?;
                assert!(!input.has_platform());
                let mut bad_root = false;
                let repo = match input.which()? {
                    container_source::Registry(value) => {
                        let name = value?.to_str()?;
                        bad_root = name == "rust:bad-root";
                        assert!(
                            bad_root || name == "rust:bookworm" || name.starts_with("rust@sha256:")
                        );
                        "docker.io/library/rust".to_string()
                    }
                    container_source::Ipfs(cid) => {
                        let cid = cid?;
                        assert_eq!(cid, ROOT.parse::<Cid>().unwrap().to_bytes());
                        format!("ipfs/{}", hex::encode(cid))
                    }
                };
                let digest = format!("sha256:{}", "11".repeat(32));
                let image =
                    native_oci::ContainerImage::from_digest(&digest, "linux/arm64").unwrap();
                let mut report = out.init_container();
                let root = format!("sha256:{}", "33".repeat(32));
                report.set_root(
                    &native_oci::digest_cid(if bad_root { &digest } else { &root })
                        .unwrap()
                        .to_bytes(),
                );
                let mut wire = report.reborrow().init_image();
                wire.set_manifest(&image.manifest().to_bytes());
                wire.set_platform("linux/arm64");
                report.set_reference(format!("{repo}@{root}"));
                report.set_downloaded_bytes(123);
                report.set_reused_bytes(45);
            }
            #[cfg(not(native_pull))]
            pull_source::Container(_) => panic!("unexpected OCI request"),
        }
        Ok(())
    }
}

#[tokio::test]
async fn remote_file_pull_checks_identity_and_uses_runtime_pull() {
    let runtime: runtime::Client = capnp_rpc::new_client(RuntimeStub);
    let cid = routing_key::derive(BYTES);
    for input in [cid.to_string(), format!("/ipfs/{ROOT}/dir/app")] {
        let args = parse(&["ww", "pull", "--host", "mikel", &input]);
        assert_eq!(
            args.source().unwrap().remote(&runtime).await.unwrap(),
            file_report(cid, cid)
        );
    }
    let different = parse(&["ww", "pull", "--host", "mikel", ROOT]);
    assert!(different.source().unwrap().remote(&runtime).await.is_err());
}

#[cfg(native_pull)]
#[tokio::test]
async fn container_pull_preserves_short_names_and_layout_roots() {
    let runtime: runtime::Client = capnp_rpc::new_client(RuntimeStub);
    for input in ["rust:bookworm", &format!("/ipfs/{ROOT}")] {
        assert!(parse(&["ww", "pull", "--container", input])
            .source()
            .is_ok());
        let args = parse(&["ww", "pull", "--host", "mikel", "--container", input]);
        let report = args.source().unwrap().remote(&runtime).await.unwrap();
        let digest = format!("sha256:{}", "11".repeat(32));
        let repo = if input.starts_with("/ipfs/") {
            format!(
                "ipfs/{}",
                hex::encode(ROOT.parse::<Cid>().unwrap().to_bytes())
            )
        } else {
            "docker.io/library/rust".to_string()
        };
        let pin = format!("sha256:{}", "33".repeat(32));
        let root = native_oci::digest_cid(&pin).unwrap();
        let manifest = native_oci::digest_cid(&digest).unwrap();
        assert_eq!(report, format!(
            "Pulled: {repo}@{pin}\nRoot CID: {root}\nManifest CID: {manifest}\nManifest: {digest}\nPlatform: linux/arm64\nDownloaded: 123 bytes\nReused: 45 bytes"
        ));
    }

    let args = parse(&[
        "ww",
        "pull",
        "--host",
        "mikel",
        "--container",
        "rust:bad-root",
    ]);
    let error = args.source().unwrap().remote(&runtime).await.unwrap_err();
    assert!(error.to_string().contains("inconsistent OCI root"));

    let pinned = format!("rust@sha256:{}", "22".repeat(32));
    let args = parse(&["ww", "pull", "--host", "mikel", "--container", &pinned]);
    let error = args.source().unwrap().remote(&runtime).await.unwrap_err();
    assert!(error.to_string().contains("inconsistent registry pin"));
}
