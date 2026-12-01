//! Host-only inspection of one explicitly selected Executor child.
use std::{
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use cell::fuel_inspector::FuelInspector;
use serde_json::{json, Value};
use tokio::{io::AsyncWriteExt, net::UnixStream, sync::watch};

use crate::{launcher::LifecycleReader, services::Service};

pub const MAX_RESPONSE_BYTES: usize = 32 * 1024;

/// Selects a process-local child ID for the lifetime of this Host. The slot
/// retains observation handles only. No handle grants or owns execution.
#[derive(Clone)]
pub struct SelectedCell {
    id: u64,
    owners: Arc<OnceLock<(LifecycleReader, FuelInspector)>>,
}

impl SelectedCell {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            owners: Arc::new(OnceLock::new()),
        }
    }

    pub(crate) fn matches(&self, id: u64) -> bool {
        self.id == id
    }

    pub(crate) fn attach(&self, lifecycle: LifecycleReader, fuel: FuelInspector) {
        let _ = self.owners.set((lifecycle, fuel));
    }

    async fn snapshot(&self) -> Value {
        let Some((lifecycle, fuel)) = self.owners.get() else {
            return json!({"version":1,"cell_id":self.id,"status":"unavailable","reason":"cell_not_attached"});
        };
        // Ask the Store first because it may need to reach a fuel boundary.
        // Lifecycle reads have their own capture boundaries.
        let fuel = fuel.diagnostic().await;
        json!({"version":1,"cell_id":self.id,"status":"observed",
               "lifecycle":lifecycle.snapshot(),"fuel":fuel})
    }
}

pub struct CellDiagnosticService {
    listener: UnixListener,
    socket: SocketFile,
    selected: SelectedCell,
}

struct SocketFile {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if let Ok(metadata) = self.path.symlink_metadata() {
            if metadata.file_type().is_socket()
                && metadata.dev() == self.dev
                && metadata.ino() == self.ino
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments or preconditions.
    unsafe { libc::geteuid() }
}

fn authorized(stream: &UnixStream, uid: u32) -> bool {
    stream.peer_cred().is_ok_and(|peer| peer.uid() == uid)
}

impl CellDiagnosticService {
    pub fn bind(path: &Path, selected: SelectedCell) -> Result<Self> {
        let parent = path
            .parent()
            .context("missing diagnostic socket directory")?;
        let dir = parent
            .symlink_metadata()
            .context("inspect diagnostic socket directory")?;
        ensure!(
            dir.is_dir() && dir.uid() == effective_uid() && dir.mode() & 0o077 == 0,
            "diagnostic socket requires a private directory owned by the Host user"
        );
        let listener = UnixListener::bind(path).context("bind Cell diagnostic socket")?;
        let metadata = path.symlink_metadata()?;
        let socket = SocketFile {
            path: path.into(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            socket,
            selected,
        })
    }

    pub async fn serve(self, shutdown: watch::Receiver<()>) -> Result<()> {
        self.serve_for_uid(shutdown, effective_uid()).await
    }

    async fn serve_for_uid(self, mut shutdown: watch::Receiver<()>, uid: u32) -> Result<()> {
        let Self {
            listener,
            socket: _socket,
            selected,
        } = self;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        loop {
            let (mut stream, _) = tokio::select! {
                biased;
                _ = shutdown.changed() => return Ok(()),
                stream = listener.accept() => stream?,
            };
            if !authorized(&stream, uid) {
                continue;
            }

            // Serve at most one snapshot. A second authorized connection gets
            // an immediate small best-effort Busy reply, without an owner read.
            let reply = async {
                let mut bytes = serde_json::to_vec(&selected.snapshot().await)?;
                bytes.push(b'\n');
                ensure!(
                    bytes.len() <= MAX_RESPONSE_BYTES,
                    "Cell diagnostic response exceeds limit"
                );
                let _ = tokio::time::timeout(Duration::from_millis(100), stream.write_all(&bytes))
                    .await;
                anyhow::Ok(())
            };
            tokio::pin!(reply);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => return Ok(()),
                    result = &mut reply => { result?; break; }
                    other = listener.accept() => {
                        let (other, _) = other?;
                        if authorized(&other, uid) {
                            use std::io::Write;
                            let _ = other.into_std()?.write(b"{\"version\":1,\"status\":\"busy\"}\n");
                        }
                    }
                }
            }
        }
    }
}

impl Service for CellDiagnosticService {
    fn run(self, shutdown: watch::Receiver<()>) -> Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(self.serve(shutdown))
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncReadExt;

    pub(crate) struct Endpoint {
        _dir: tempfile::TempDir,
        path: PathBuf,
        _stop: watch::Sender<()>,
    }

    impl Endpoint {
        pub(crate) fn new(selected: SelectedCell) -> Self {
            Self::for_uid(selected, effective_uid())
        }

        pub(super) fn for_uid(selected: SelectedCell, uid: u32) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.path().join("cell.sock");
            let service = CellDiagnosticService::bind(&path, selected).unwrap();
            let (stop, rx) = watch::channel(());
            tokio::spawn(service.serve_for_uid(rx, uid));
            Self {
                _dir: dir,
                path,
                _stop: stop,
            }
        }

        pub(super) async fn bytes(&self) -> Vec<u8> {
            tokio::time::timeout(Duration::from_secs(2), async {
                let stream = UnixStream::connect(&self.path).await.unwrap();
                let mut bytes = Vec::new();
                stream
                    .take((MAX_RESPONSE_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .await
                    .unwrap();
                assert!(bytes.len() <= MAX_RESPONSE_BYTES);
                bytes
            })
            .await
            .unwrap()
        }

        pub(crate) async fn query(&self) -> Value {
            serde_json::from_slice(&self.bytes().await).unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::Endpoint;
    use super::*;

    #[tokio::test]
    async fn inspector_requires_the_host_uid_before_replying() {
        let selection = SelectedCell::new(73);
        let denied = Endpoint::for_uid(selection.clone(), effective_uid() ^ 1);
        assert!(denied.bytes().await.is_empty());

        let allowed = Endpoint::new(selection);
        assert_eq!(
            allowed.query().await,
            json!({"version":1,"cell_id":73,"status":"unavailable","reason":"cell_not_attached"})
        );
    }

    #[tokio::test]
    async fn concurrent_reader_gets_busy_and_store_teardown_releases_the_first_reader() {
        let selection = SelectedCell::new(73);
        let filesystem = cell::FilesystemOwnership::try_new(cache::CellResources::new(
            crate::services::test_filesystem_resources(),
            cache::CellLimits::default(),
        ))
        .unwrap();
        let completion = filesystem.completion();
        let wasm = wat::parse_str(include_str!(
            "../tests/fixtures/fuel-publication-component.wat"
        ))
        .unwrap();
        let (builder, _transport) = cell::Builder::ordinary(
            cell::Program::Bytes(wasm),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            filesystem,
        );
        let (engine, _epoch) = cell::engine::runtime_engine().unwrap();
        let mut proc = builder.with_runtime_engine(engine).build().await.unwrap();
        let (_publisher, observer) = rpc::cleanup_channel();
        selection.attach(
            LifecycleReader::new(observer, completion),
            proc.fuel_inspector().unwrap(),
        );
        let endpoint = Endpoint::new(selection);

        // No execution poll can answer the Store mailbox. One client must
        // receive Busy while the accepted query is still waiting for its owner.
        let left = endpoint.query();
        let right = endpoint.query();
        tokio::pin!(left, right);
        let (busy, pending) = tokio::select! {
            result = &mut left => (result, &mut right),
            result = &mut right => (result, &mut left),
        };
        assert_eq!(busy["status"], "busy");
        drop(proc);
        assert_eq!(pending.await["fuel"]["status"], "owner_stopped");
    }

    #[test]
    fn refuses_shared_socket_directories_and_existing_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cell.sock");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(CellDiagnosticService::bind(&path, SelectedCell::new(1)).is_err());
        assert!(!path.exists());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&path, b"existing").unwrap();
        assert!(CellDiagnosticService::bind(&path, SelectedCell::new(1)).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"existing");
    }
}
