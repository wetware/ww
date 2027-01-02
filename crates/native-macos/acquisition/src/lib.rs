//! Optional transport for a signed, separately authorized native FHS subset.
//! The operator supplies current pins and keys independently of the payload.
//! The CID locates bytes. Neither IPNS nor an application can grant execution.
use anyhow::{ensure, Context, Result};
use cid::Cid;
use ipfs::HttpClient;
use release::auth::TrustedKeys;
use std::os::unix::fs::PermissionsExt;
use std::{io, path::Path, time::Duration};
use ww_native_macos_assets::{install_linux, install_mac, LinuxAssets, MacAssets, Platform};

#[derive(Clone, Copy)]
pub struct Approval<'a> {
    pub keys: &'a TrustedKeys,
    pub manifest: &'a [u8],
    pub signature: &'a [u8],
    pub inventory: [u8; 32],
    pub supervisor: [u8; 32],
    pub adapter: [u8; 32],
    pub archive: [u8; 32],
}

#[derive(Debug)]
pub enum Assets {
    Mac(MacAssets),
    Linux(LinuxAssets),
}

impl Approval<'_> {
    fn install(&self, platform: Platform, fhs: &Path, cache: &Path) -> io::Result<Assets> {
        match platform {
            Platform::Mac => install_mac(
                fhs,
                cache,
                self.inventory,
                self.supervisor,
                self.adapter,
                self.archive,
            )
            .map(Assets::Mac),
            Platform::Linux => {
                install_linux(fhs, cache, self.inventory, self.supervisor, self.adapter)
                    .map(Assets::Linux)
            }
        }
    }
}

/// No authorization means no platform check, cache mutation or network access.
/// Keep the returned lease through teardown. Supply the exact signed manifest
/// even offline. The caller owns release selection, freshness and revocation.
pub async fn acquire(
    approval: Option<&Approval<'_>>,
    cache: &Path,
    source: Option<(&HttpClient, Cid)>,
) -> Result<Option<Assets>> {
    let Some(approval) = approval else {
        return Ok(None);
    };
    let platform = Platform::current()?;
    let manifest = approval
        .keys
        .authenticate(approval.manifest, approval.signature)?;
    let index = format!("fhs/{}/inventory", platform.folder());
    ensure!(
        manifest.sha256_for(&index)? == &approval.inventory,
        "release does not match operator approval"
    );

    let payloads: &[&str] = match platform {
        Platform::Mac => &[
            "fhs/native/macos-arm64/vzlauncher",
            "fhs/native/linux-arm64/kernel.gz",
            "fhs/native/linux-arm64/initramfs.gz",
        ],
        Platform::Linux => &[
            "fhs/native/linux-arm64/ww-native-supervisor.gz",
            "fhs/native/linux-arm64/native-cell.gz",
        ],
    };
    for name in payloads {
        manifest.sha256_for(name)?;
    }

    // A private empty FHS allows an offline lookup using the same verifier.
    // The materializer never silently repairs a corrupt published generation.
    let scratch = tempfile::Builder::new()
        .prefix("ww-acquire-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let root = scratch.path().canonicalize()?;
    let fhs = root.join("fhs");
    match approval.install(platform, &fhs, cache) {
        Ok(set) => return Ok(Some(set)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let (client, cid) = source.context("native assets missing offline")?;
    tokio::time::timeout(Duration::from_secs(30), async {
        for name in std::iter::once(index.as_str()).chain(payloads.iter().copied()) {
            let max = if name == index { 4096 } else { 64 << 20 };
            let bytes = client
                .cat_bounded(&format!("/ipfs/{cid}/{name}"), max)
                .await?;
            manifest.verify_artifact(name, &bytes)?;
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().context("missing payload parent")?)?;
            std::fs::write(path, bytes)?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("native asset transfer deadline")??;
    Ok(Some(approval.install(platform, &fhs, cache)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    use flate2::{write::GzEncoder, Compression};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::str::FromStr;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    use std::thread::JoinHandle;

    const SPKI_PREFIX: &[u8] = &[
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];

    fn hash(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    fn keyring(seed: u8) -> (SigningKey, Vec<u8>) {
        let signing = SigningKey::from_bytes(&[seed; 32]);
        let mut der = SPKI_PREFIX.to_vec();
        der.extend_from_slice(signing.verifying_key().as_bytes());
        let mut keys = STANDARD.encode(der).into_bytes();
        keys.push(b'\n');
        (signing, keys)
    }

    fn signed_manifest(signing: &SigningKey, files: &[(String, Vec<u8>)]) -> (Vec<u8>, Vec<u8>) {
        let mut text = String::from("# sha256\n");
        for (path, bytes) in files {
            text.push_str(&format!("{}  {}\n", hex::encode(hash(bytes)), path));
        }
        let manifest = text.into_bytes();
        let signature = signing.sign(&manifest).to_bytes().to_vec();
        (manifest, signature)
    }

    #[allow(clippy::too_many_arguments)]
    fn member(
        out: &mut Vec<u8>,
        ino: u32,
        name: &str,
        mode: u32,
        links: u32,
        data: &[u8],
        device: (u32, u32),
    ) {
        out.extend_from_slice(b"070701");
        for value in [
            ino,
            mode,
            0,
            0,
            links,
            0,
            data.len() as u32,
            0,
            0,
            device.0,
            device.1,
            name.len() as u32 + 1,
            0,
        ] {
            out.extend_from_slice(format!("{value:08x}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    fn cpio(init: &[u8], supervisor: &[u8], adapter: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        member(&mut out, 1, "dev", 0o40755, 2, b"", (0, 0));
        member(&mut out, 2, "dev/console", 0o20600, 1, b"", (5, 1));
        member(&mut out, 3, "init", 0o100755, 1, init, (0, 0));
        member(&mut out, 4, "bin", 0o40755, 2, b"", (0, 0));
        member(
            &mut out,
            5,
            "bin/ww-native-supervisor",
            0o100755,
            1,
            supervisor,
            (0, 0),
        );
        member(&mut out, 6, "bin/native-cell", 0o100755, 1, adapter, (0, 0));
        member(&mut out, 7, "TRAILER!!!", 0, 1, b"", (0, 0));
        out
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }

    struct Fixture {
        files: BTreeMap<String, Vec<u8>>,
        inventory: [u8; 32],
        supervisor: [u8; 32],
        adapter: [u8; 32],
        archive: [u8; 32],
    }

    impl Fixture {
        fn new() -> Self {
            let supervisor_bytes = b"supervisor";
            let adapter_bytes = b"adapter";
            let supervisor = hash(supervisor_bytes);
            let adapter = hash(adapter_bytes);
            let archive = hash(b"archive");
            let launcher = b"launcher";
            let kernel = b"Image";
            let mut init = b"stage-zero --store-sha256 ".to_vec();
            init.extend_from_slice(hex::encode(archive).as_bytes());
            let raw = cpio(&init, supervisor_bytes, adapter_bytes);
            let kernel_gz = gzip(kernel);
            let initramfs_gz = gzip(&raw);
            let record = |name: &str, bytes: &[u8]| {
                format!("{name} {} {}\n", bytes.len(), hex::encode(hash(bytes)))
            };
            let mut inventory = "ww-native-v1 native/macos-arm64\n".to_string();
            inventory.push_str(&format!("supervisor {}\n", hex::encode(supervisor)));
            inventory.push_str(&format!("adapter {}\n", hex::encode(adapter)));
            inventory.push_str(&format!("store {}\n", hex::encode(archive)));
            inventory.push_str(&record("vzlauncher", launcher));
            inventory.push_str(&record("kernel", kernel));
            inventory.push_str(&record("kernel.gz", &kernel_gz));
            inventory.push_str(&record("initramfs", &raw));
            inventory.push_str(&record("initramfs.gz", &initramfs_gz));
            let inventory_bytes = inventory.into_bytes();
            let mut files = BTreeMap::new();
            files.insert(
                "fhs/native/macos-arm64/inventory".to_string(),
                inventory_bytes.clone(),
            );
            files.insert(
                "fhs/native/macos-arm64/vzlauncher".to_string(),
                launcher.to_vec(),
            );
            files.insert("fhs/native/linux-arm64/kernel.gz".to_string(), kernel_gz);
            files.insert(
                "fhs/native/linux-arm64/initramfs.gz".to_string(),
                initramfs_gz,
            );
            Self {
                files,
                inventory: hash(&inventory_bytes),
                supervisor,
                adapter,
                archive,
            }
        }

        fn entries(&self) -> Vec<(String, Vec<u8>)> {
            self.files
                .iter()
                .map(|(path, bytes)| (path.clone(), bytes.clone()))
                .collect()
        }
    }

    fn temp_cache() -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let cache = base.join("cache");
        std::fs::create_dir(&cache).unwrap();
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o700)).unwrap();
        (root, cache)
    }

    struct Mock {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl Mock {
        fn start(files: BTreeMap<String, Vec<u8>>, tamper: Option<(String, Vec<u8>)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let recorded = requests.clone();
            let stopped = stop.clone();
            let handle = std::thread::spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut data = Vec::new();
                            let mut buffer = [0u8; 1024];
                            let mut head = false;
                            while !head {
                                match stream.read(&mut buffer) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        data.extend_from_slice(&buffer[..n]);
                                        head = data.windows(4).any(|window| window == b"\r\n\r\n");
                                    }
                                }
                            }
                            let text = String::from_utf8_lossy(&data);
                            let target = text
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("");
                            let arg = target
                                .split_once('?')
                                .and_then(|(_, query)| {
                                    query.split('&').find_map(|part| part.strip_prefix("arg="))
                                })
                                .unwrap_or("");
                            recorded.lock().unwrap().push(arg.to_string());
                            let relative = arg
                                .strip_prefix("/ipfs/")
                                .and_then(|rest| rest.split_once('/').map(|(_, path)| path))
                                .unwrap_or("");
                            let body = if target.starts_with("/api/v0/cat?arg=") {
                                if let Some((_, bytes)) =
                                    tamper.as_ref().filter(|(path, _)| path == relative)
                                {
                                    Some(bytes.clone())
                                } else {
                                    files.get(relative).cloned()
                                }
                            } else {
                                None
                            };
                            let response = match body {
                                Some(body) => {
                                    let mut response = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    )
                                    .into_bytes();
                                    response.extend_from_slice(&body);
                                    response
                                }
                                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                            };
                            let _ = stream.write_all(&response);
                            let _ = stream.flush();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                url: format!("http://{address}"),
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn client_only_needs_no_transport_or_directory() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("unprovisioned");
        assert!(super::acquire(None, &cache, None).await.unwrap().is_none());
        assert!(!cache.exists());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test(flavor = "current_thread")]
    async fn signed_release_populates_cache_and_reuses_offline() {
        let fixture = Fixture::new();
        let (signing, keys_bytes) = keyring(7);
        let keys = TrustedKeys::from_bytes(&keys_bytes).unwrap();
        let entries = fixture.entries();
        let (manifest, signature) = signed_manifest(&signing, &entries);
        let approval = Approval {
            keys: &keys,
            manifest: &manifest,
            signature: &signature,
            inventory: fixture.inventory,
            supervisor: fixture.supervisor,
            adapter: fixture.adapter,
            archive: fixture.archive,
        };
        let server = Mock::start(fixture.files.clone(), None);
        let client = HttpClient::new(server.url.clone());
        let cid =
            Cid::from_str("bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi").unwrap();
        let (_root, cache) = temp_cache();
        let assets = super::acquire(Some(&approval), &cache, Some((&client, cid)))
            .await
            .unwrap()
            .unwrap();
        let Assets::Mac(set) = assets else {
            panic!("expected mac assets");
        };
        let root = set.boot.launcher.parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read(&set.boot.launcher).unwrap(), b"launcher");
        assert_eq!(std::fs::read(&set.boot.kernel).unwrap(), b"Image");
        assert!(std::fs::read(&set.boot.initramfs)
            .unwrap()
            .starts_with(b"070701"));
        for (path, mode) in [
            (&set.boot.launcher, 0o500),
            (&set.boot.kernel, 0o400),
            (&set.boot.initramfs, 0o400),
            (&root.join("inventory"), 0o400),
        ] {
            assert_eq!(path.metadata().unwrap().mode() & 0o7777, mode);
        }
        assert_eq!(server.requests().len(), 4);
        assert_eq!(
            server.requests()[0],
            format!("/ipfs/{cid}/fhs/native/macos-arm64/inventory")
        );
        drop(set);
        let again = super::acquire(Some(&approval), &cache, None)
            .await
            .unwrap()
            .unwrap();
        let Assets::Mac(second) = again else {
            panic!("expected mac cache hit");
        };
        assert_eq!(second.boot.launcher.parent().unwrap(), root);
        assert_eq!(std::fs::read(&second.boot.launcher).unwrap(), b"launcher");
        assert_eq!(server.requests().len(), 4);

        // A corrupt published entry fails closed without network repair.
        drop(second);
        let kernel = root.join("kernel");
        std::fs::set_permissions(&kernel, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&kernel, b"tampered").unwrap();
        std::fs::set_permissions(&kernel, std::fs::Permissions::from_mode(0o400)).unwrap();
        let error = super::acquire(Some(&approval), &cache, Some((&client, cid)))
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(server.requests().len(), 4);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[tokio::test(flavor = "current_thread")]
    async fn rejects_unapproved_metadata_and_tampered_served_bytes() {
        let fixture = Fixture::new();
        let (signing, keys_bytes) = keyring(9);
        let keys = TrustedKeys::from_bytes(&keys_bytes).unwrap();
        let entries = fixture.entries();
        let (manifest, signature) = signed_manifest(&signing, &entries);
        let cid =
            Cid::from_str("bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi").unwrap();
        let (_root, cache) = temp_cache();
        let base = Approval {
            keys: &keys,
            manifest: &manifest,
            signature: &signature,
            inventory: fixture.inventory,
            supervisor: fixture.supervisor,
            adapter: fixture.adapter,
            archive: fixture.archive,
        };

        let server = Mock::start(fixture.files.clone(), None);
        let client = HttpClient::new(server.url.clone());
        let mut bad_signature = signature.clone();
        bad_signature[0] ^= 1;
        let bad = Approval {
            signature: &bad_signature,
            ..base
        };
        assert!(super::acquire(Some(&bad), &cache, Some((&client, cid)))
            .await
            .is_err());
        assert!(server.requests().is_empty());

        let mut bad_inventory = fixture.inventory;
        bad_inventory[0] ^= 1;
        let bad = Approval {
            inventory: bad_inventory,
            ..base
        };
        assert!(super::acquire(Some(&bad), &cache, Some((&client, cid)))
            .await
            .is_err());
        assert!(server.requests().is_empty());

        let missing: Vec<_> = entries
            .iter()
            .filter(|(path, _)| path != "fhs/native/linux-arm64/initramfs.gz")
            .cloned()
            .collect();
        let (missing_manifest, missing_signature) = signed_manifest(&signing, &missing);
        let bad = Approval {
            manifest: &missing_manifest,
            signature: &missing_signature,
            ..base
        };
        assert!(super::acquire(Some(&bad), &cache, Some((&client, cid)))
            .await
            .is_err());
        assert!(server.requests().is_empty());

        let tampered = Mock::start(
            fixture.files.clone(),
            Some((
                "fhs/native/linux-arm64/kernel.gz".to_string(),
                b"bad".to_vec(),
            )),
        );
        let client = HttpClient::new(tampered.url.clone());
        let error = super::acquire(Some(&base), &cache, Some((&client, cid)))
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);

        let offline = super::acquire(Some(&base), &cache, None).await.unwrap_err();
        assert!(offline
            .to_string()
            .contains("native assets missing offline"));
    }
}
