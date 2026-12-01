//! Host-only inspection of one explicitly selected Executor child.
use std::{
    collections::BTreeMap,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use cell::fuel_inspector::{FuelInspector, LateFuelInspector};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::watch,
};

use crate::{launcher::LifecycleReader, services::Service};

pub const MAX_RESPONSE_BYTES: usize = 32 * 1024;

// Keep diagnosis bounded even if new children start while older children clean up.
// This ceiling only limits observation. Registration never claims a Cell work receipt.
const MAX_LIVE_CELLS: usize = 4096;
const MAX_REQUEST_BYTES: usize = 21; // 20 decimal u64 digits plus newline
const REQUEST_TIMEOUT: Duration = Duration::from_millis(250);

/// Host-local read handles indexed until their launcher's lifecycle settles.
#[derive(Clone, Default)]
pub struct CellDiagnostics {
    index: Arc<Mutex<Index>>,
}

#[derive(Default)]
struct Index {
    live: BTreeMap<u64, Observation>,
    omitted_registrations: u64,
}

#[derive(Clone)]
struct Observation {
    lifecycle: LifecycleReader,
    fuel: LateFuelInspector,
}

struct Selection {
    id: u64,
    lifecycle: LifecycleReader,
    fuel: Option<FuelInspector>,
}

/// Owned by the launcher task, never by a diagnostic query.
pub(crate) struct Registration {
    index: CellDiagnostics,
    id: u64,
    lifecycle: LifecycleReader,
}

impl Registration {
    pub(crate) fn store_dropped(&self, code: i32) {
        self.lifecycle.store_dropped(code);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.index.index.lock().unwrap().live.remove(&self.id);
    }
}

impl CellDiagnostics {
    pub(crate) fn register(
        &self,
        id: u64,
        observe: impl FnOnce() -> (LifecycleReader, LateFuelInspector),
    ) -> Option<Registration> {
        let mut index = self.index.lock().unwrap();
        if index.live.len() >= MAX_LIVE_CELLS {
            index.omitted_registrations = index.omitted_registrations.saturating_add(1);
            return None;
        }
        let (lifecycle, fuel) = observe();
        index.live.insert(
            id,
            Observation {
                lifecycle: lifecycle.clone(),
                fuel,
            },
        );
        Some(Registration {
            index: self.clone(),
            id,
            lifecycle,
        })
    }

    async fn snapshot(&self, id: u64, selected: &mut Option<Selection>) -> Value {
        // Only the most recently selected child survives removal from the live index.
        // Unknown IDs never discard the previously selected child's evidence.
        if selected.as_ref().is_none_or(|selection| selection.id != id) {
            let observation = {
                let Ok(index) = self.index.try_lock() else {
                    return json!({"version":1,"cell_id":id,"status":"busy"});
                };
                let Some(observation) = index.live.get(&id) else {
                    return json!({"version":1,"cell_id":id,"status":"unavailable","reason":"cell_unavailable",
                        "omitted_registrations":index.omitted_registrations});
                };
                observation.clone()
            };
            // Release the prior selection before contacting the next Store. Neither
            // enrollment nor any owner read holds the live-index mutex.
            *selected = None;
            *selected = Some(Selection {
                id,
                lifecycle: observation.lifecycle,
                fuel: observation.fuel.select(),
            });
        }
        let selection = selected.as_ref().expect("the requested ID was selected");
        let fuel = match &selection.fuel {
            Some(fuel) => fuel.diagnostic().await,
            None => json!({"status":"owner_stopped","history_before_selection":"unavailable"}),
        };
        json!({"version":1,"cell_id":id,"status":"observed",
               "lifecycle":selection.lifecycle.snapshot(),"fuel":fuel})
    }
}

// Read exactly one bounded line per connection. Never interpret a partial or overflowing ID.
async fn read_cell_id(stream: &mut UnixStream) -> Option<u64> {
    let mut buffer = [0; MAX_REQUEST_BYTES];
    let mut len = 0;
    while len < buffer.len() {
        let n = stream.read(&mut buffer[len..]).await.ok()?;
        if n == 0 {
            return None;
        }
        if let Some(end) = buffer[len..len + n].iter().position(|byte| *byte == b'\n') {
            let digits = &buffer[..len + end];
            if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                return None;
            }
            return std::str::from_utf8(digits)
                .ok()?
                .parse()
                .ok()
                .filter(|id| *id != 0);
        }
        len += n;
    }
    None
}

pub struct CellDiagnosticService {
    listener: UnixListener,
    socket: SocketFile,
    diagnostics: CellDiagnostics,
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
    pub fn bind(path: &Path, diagnostics: CellDiagnostics) -> Result<Self> {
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
            diagnostics,
        })
    }

    pub async fn serve(self, shutdown: watch::Receiver<()>) -> Result<()> {
        self.serve_for_uid(shutdown, effective_uid()).await
    }

    async fn serve_for_uid(self, mut shutdown: watch::Receiver<()>, uid: u32) -> Result<()> {
        let Self {
            listener,
            socket: _socket,
            diagnostics,
        } = self;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        let mut selected = None;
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
                let result =
                    match tokio::time::timeout(REQUEST_TIMEOUT, read_cell_id(&mut stream)).await {
                        Ok(Some(id)) => diagnostics.snapshot(id, &mut selected).await,
                        _ => json!({"version":1,"status":"invalid_request"}),
                    };
                let mut bytes = serde_json::to_vec(&result)?;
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
        pub(crate) fn new(diagnostics: CellDiagnostics) -> Self {
            Self::for_uid(diagnostics, effective_uid())
        }

        pub(super) fn for_uid(diagnostics: CellDiagnostics, uid: u32) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.path().join("cell.sock");
            let service = CellDiagnosticService::bind(&path, diagnostics).unwrap();
            let (stop, rx) = watch::channel(());
            tokio::spawn(service.serve_for_uid(rx, uid));
            Self {
                _dir: dir,
                path,
                _stop: stop,
            }
        }

        pub(crate) async fn request(&self, request: &[u8]) -> Vec<u8> {
            use tokio::io::{AsyncBufReadExt, BufReader};
            tokio::time::timeout(Duration::from_secs(2), async {
                let mut stream = UnixStream::connect(&self.path).await.unwrap();
                // Unauthorized peers can be closed before their request is written.
                let _ = stream.write_all(request).await;
                let mut bytes = Vec::new();
                let mut reader = BufReader::new(stream.take((MAX_RESPONSE_BYTES + 1) as u64));
                if let Err(error) = reader.read_until(b'\n', &mut bytes).await {
                    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
                }
                assert!(bytes.len() <= MAX_RESPONSE_BYTES);
                bytes
            })
            .await
            .unwrap()
        }

        pub(crate) async fn query(&self, id: u64) -> Value {
            serde_json::from_slice(&self.request(format!("{id}\n").as_bytes()).await).unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::Endpoint;
    use super::*;

    #[tokio::test]
    async fn inspector_requires_the_host_uid_before_replying() {
        let selection = CellDiagnostics::default();
        let denied = Endpoint::for_uid(selection.clone(), effective_uid() ^ 1);
        assert!(denied.request(b"73\n").await.is_empty());

        let allowed = Endpoint::new(selection);
        assert_eq!(
            allowed.query(73).await,
            json!({"version":1,"cell_id":73,"status":"unavailable","reason":"cell_unavailable","omitted_registrations":0})
        );
    }

    #[tokio::test]
    async fn rejects_invalid_and_incomplete_selection_frames() {
        let endpoint = Endpoint::new(CellDiagnostics::default());
        for request in [
            &b"0\n"[..],
            b"18446744073709551616\n",
            b"012345678901234567890\n",
            b"-1\n",
            b"+1\n",
            b" 1\n",
            b"\n",
            b"1",
        ] {
            let bytes = endpoint.request(request).await;
            let response: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(response["status"], "invalid_request", "request {request:?}");
        }
        let max = endpoint.query(u64::MAX).await;
        assert_eq!(max["cell_id"], u64::MAX);
    }

    async fn dormant_store() -> (cell::Proc, Observation) {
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
        let observation = Observation {
            lifecycle: LifecycleReader::new(observer, completion),
            fuel: proc.late_fuel_inspector().unwrap(),
        };
        (proc, observation)
    }

    #[tokio::test]
    async fn full_index_omits_registration_and_can_reuse_a_vacancy() {
        let selection = CellDiagnostics::default();
        let (_proc, observation) = dormant_store().await;
        let register = |id| {
            selection.register(id, || {
                (observation.lifecycle.clone(), observation.fuel.clone())
            })
        };
        let mut registrations: Vec<_> = (1..=MAX_LIVE_CELLS as u64)
            .map(|id| register(id).unwrap())
            .collect();
        let extra = MAX_LIVE_CELLS as u64 + 1;
        assert!(selection
            .register(extra, || panic!("a full index must not enroll a Store"))
            .is_none());
        let endpoint = Endpoint::new(selection.clone());
        let missing = endpoint.query(extra).await;
        assert_eq!(missing["reason"], "cell_unavailable");
        assert_eq!(missing["omitted_registrations"], 1);
        registrations.pop();
        let _reused = register(extra).unwrap();
        assert_eq!(selection.index.lock().unwrap().live.len(), MAX_LIVE_CELLS);
    }

    #[tokio::test]
    async fn switching_pending_stores_keeps_only_the_selected_child_after_teardown() {
        let diagnostics = CellDiagnostics::default();
        let endpoint = Endpoint::new(diagnostics.clone());
        let (first, a) = dormant_store().await;
        let (second, b) = dormant_store().await;
        let registration_a = diagnostics.register(7, || (a.lifecycle, a.fuel)).unwrap();
        let registration_b = diagnostics.register(9, || (b.lifecycle, b.fuel)).unwrap();
        let mut identities = Vec::new();
        // Both Stores exist, but neither executes a safe fuel boundary.
        for id in [7, 9, 7] {
            let report = endpoint.query(id).await;
            assert_eq!(report["cell_id"], id);
            assert_eq!(report["fuel"]["status"], "pending");
            assert_eq!(report["fuel"]["history_before_selection"], "unavailable");
            identities.push(report["fuel"]["store_identity"].as_u64().unwrap());
        }
        assert_eq!(identities[0], identities[2]);
        assert_ne!(identities[0], identities[1]);
        assert_eq!(endpoint.query(7).await["fuel"]["status"], "pending");
        drop((first, second, registration_a, registration_b));
        assert_eq!(endpoint.query(9).await["status"], "unavailable");
        assert_eq!(endpoint.query(7).await["fuel"]["status"], "owner_stopped");
    }

    #[tokio::test]
    async fn concurrent_reader_gets_busy_and_store_teardown_releases_the_first_reader() {
        let selection = CellDiagnostics::default();
        let (proc, observation) = dormant_store().await;
        let _registration = selection
            .register(73, || (observation.lifecycle, observation.fuel))
            .unwrap();
        let endpoint = Endpoint::new(selection);

        // No execution poll can answer the Store mailbox. One client must
        // receive Busy while the accepted query is still waiting for its owner.
        let left = endpoint.query(73);
        let right = endpoint.query(73);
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
        assert!(CellDiagnosticService::bind(&path, CellDiagnostics::default()).is_err());
        assert!(!path.exists());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&path, b"existing").unwrap();
        assert!(CellDiagnosticService::bind(&path, CellDiagnostics::default()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"existing");
    }
}
