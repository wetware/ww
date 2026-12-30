//! Immutable input selection for the explicitly provisioned RuntimeImpl provider.
use super::{current_epoch, RuntimeImpl};
use crate::system_capnp::runtime;
use capnp::capability::Rc;
use cell::executable::Executable;
use cell::image::{select_executable, ExecutableSelection};
use cid::Cid;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// Exactly one immutable image, shared by its derived Executors. Never retain
/// a Runtime client or a mutable path as a source of executable identity.
pub(super) struct Binding {
    pub identity: Cid,
    bytes: OnceCell<Arc<Vec<u8>>>,
    provider: Option<ipfs::HttpClient>,
}

impl Binding {
    pub fn supplied(identity: Cid, bytes: Arc<Vec<u8>>) -> Self {
        Self {
            identity,
            bytes: OnceCell::new_with(Some(bytes)),
            provider: None,
        }
    }

    pub fn raw(
        identity: Cid,
        access: &super::scope::WasmAccess,
        client: &ipfs::HttpClient,
    ) -> capnp::Result<Self> {
        access.execute(&identity)?;
        access.source(&identity)?;
        Ok(Self {
            identity,
            bytes: OnceCell::new(),
            provider: Some(client.clone()),
        })
    }

    pub async fn materialize(
        &self,
        host: &Arc<cache::HostResources>,
        guard: &authority::EpochGuard,
    ) -> capnp::Result<&Arc<Vec<u8>>> {
        guard.check()?;
        if let Some(bytes) = self.bytes.get() {
            return Ok(bytes);
        }
        let mut epoch = guard.receiver.clone();
        let init = self.bytes.get_or_try_init(|| async {
            guard.check()?;
            let client = self
                .provider
                .as_ref()
                .ok_or_else(|| capnp::Error::failed("unavailable image".into()))?;
            let selection = retrieve(host, client, self.identity, &[]).await?;
            guard.check()?;
            match selection {
                ExecutableSelection::File { source_file, bytes }
                    if source_file == self.identity
                        && cell::routing_key::derive(&bytes) == self.identity =>
                {
                    Ok(Arc::new(bytes))
                }
                _ => Err(capnp::Error::failed("direct image mismatch".into())),
            }
        });
        tokio::select! {
            biased;
            Ok(_) = epoch.wait_for(|e| e.seq != guard.issued_seq) =>
                Err(authority::stale_epoch_error("execution epoch expired")),
            result = tokio::time::timeout(ipfs::transfer::TOTAL_TIMEOUT, init) =>
                result.map_err(|_| capnp::Error::failed("image retrieval timed out".into()))?,
        }
    }
}

async fn retrieve(
    host: &Arc<cache::HostResources>,
    client: &ipfs::HttpClient,
    root: Cid,
    path: &[String],
) -> capnp::Result<ExecutableSelection> {
    let busy = |_| capnp::Error::overloaded("executable retrieval unavailable".into());
    let logical = host.try_logical_io().map_err(busy)?;
    let _transaction = host
        .try_foreground_transaction(logical, &[])
        .map_err(busy)?;
    // Keep the entire traversal in the call future. Dropping the call drops
    // the HTTP body and the Host permits, including on epoch retirement.
    select_executable(client, root, path)
        .await
        .map_err(|_| capnp::Error::failed("executable retrieval failed".into()))
}

impl RuntimeImpl {
    async fn select(&self, root: Cid, path: &[String]) -> capnp::Result<ExecutableSelection> {
        self.rights.wasm.source(&root)?;
        let host = &self.filesystem_resources;
        let client = self
            .content_client
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("executable retrieval not provisioned".into()))?;
        retrieve(host, client, root, path).await
    }

    async fn load_input(
        &self,
        input: Executable<'_>,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        let selection = match input {
            Executable::Bytecode(bytes) => {
                return self.compile(bytes.to_vec(), None, results).await
            }
            Executable::Cid(cid) => self.select(cid, &[]).await?,
            Executable::Unixfs { root, components } => self.select(root, &components).await?,
        };
        match selection {
            ExecutableSelection::File { source_file, bytes } => {
                self.compile(bytes, Some(source_file), results).await
            }
            ExecutableSelection::Missing => {
                let _current = current_epoch(&self.guard)?;
                results.get().init_outcome().set_missing(());
                Ok(())
            }
            ExecutableSelection::Directory(cid) => {
                let _current = current_epoch(&self.guard)?;
                results.get().init_outcome().set_directory(&cid.to_bytes());
                Ok(())
            }
        }
    }

    async fn compile(
        &self,
        bytes: Vec<u8>,
        source: Option<Cid>,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        let (identity, executor) = self.load_bytes(bytes).await?;
        let _current = current_epoch(&self.guard)?;
        let mut reply = results.get();
        let mut loaded = reply.reborrow().init_outcome().init_loaded();
        loaded.reborrow().set_executable_cid(&identity.to_bytes());
        if let Some(cid) = source {
            loaded.set_source_file(&cid.to_bytes());
        }
        reply.set_executor(executor);
        Ok(())
    }
}

impl runtime::Server for RuntimeImpl {
    async fn with_limits(
        self: Rc<Self>,
        params: runtime::WithLimitsParams,
        mut results: runtime::WithLimitsResults,
    ) -> capnp::Result<()> {
        self.check_epoch()?;
        let params = params.get()?;
        let scope = params
            .has_scope()
            .then(|| super::scope::read_scope(params.get_scope()?))
            .transpose()?;
        let rights = self.rights.restrict(
            scope.as_ref().map(|s| s.request()).as_ref(),
            super::scope::restrictions(params.get_limits()?)?,
        )?;
        // Never reuse cached capability clients across views.
        let derived = RuntimeImpl {
            rights,
            owner: self.owner,
            content_client: self.content_client.clone(),
            wasm_debug: self.wasm_debug,
            guard: self.guard.clone(),
            cache_policy: self.cache_policy,
            executor_cache: Default::default(),
            runtime_engine: self.runtime_engine.clone(),
            compile_tx: self.compile_tx.clone(),
            pinset_cache: self.pinset_cache.clone(),
            fuel_observer: self.fuel_observer.clone(),
            filesystem_resources: self.filesystem_resources.clone(),
            outbound_registry: self.outbound_registry.clone(),
        };
        let _current = current_epoch(&self.guard)?;
        results.get().set_runtime(capnp_rpc::new_client(derived));
        Ok(())
    }

    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        self.check_epoch()?;
        let wire = params.get()?.get_executable()?;
        #[cfg(native_cells)]
        if let crate::system_capnp::executable::Container(image) = wire.which()? {
            let (cid, platform) = super::scope::read_container(image?)?;
            let (profile, limits) = self.rights.prepared(cid, platform)?;
            let owner = self
                .owner
                .ok_or_else(|| capnp::Error::failed("missing native owner".into()))?;
            let grant = crate::native::Grant::new(
                profile,
                limits,
                self.guard.clone(),
                owner,
                self.outbound_registry.clone(),
            );
            let _current = current_epoch(&self.guard)?;
            let mut results = results;
            let mut reply = results.get();
            reply
                .reborrow()
                .init_outcome()
                .init_loaded()
                .set_executable_cid(&cid.to_bytes());
            reply.set_executor(capnp_rpc::new_client(grant));
            return Ok(());
        }
        let input =
            Executable::read(wire).map_err(|error| capnp::Error::failed(error.to_string()))?;
        let guard = &self.guard;
        let mut epoch = guard.receiver.clone();
        tokio::select! {
            biased;
            // Fixed guards have no sender. Only a sequence change retires a grant.
            Ok(_) = epoch.wait_for(|e| e.seq != guard.issued_seq) =>
                Err(authority::stale_epoch_error("execution epoch expired")),
            result = tokio::time::timeout(ipfs::transfer::TOTAL_TIMEOUT, self.load_input(input, results)) =>
                result.map_err(|_| capnp::Error::failed("executable load timed out".into()))?,
        }
    }
}
