//! Immutable input selection for the explicitly provisioned RuntimeImpl provider.
use super::{current_epoch, RuntimeImpl};
use crate::system_capnp::runtime;
use capnp::capability::Rc;
use cell::executable::Executable;
use cell::image::{select_executable, ExecutableSelection};
use cid::Cid;

impl RuntimeImpl {
    async fn select(&self, root: Cid, path: &[String]) -> capnp::Result<ExecutableSelection> {
        let host = &self.filesystem_resources;
        let busy = |_| capnp::Error::overloaded("executable retrieval unavailable".into());
        let logical = host.try_logical_io().map_err(busy)?;
        let _transaction = host
            .try_foreground_transaction(logical, &[])
            .map_err(busy)?;
        // Keep the entire traversal in the call future. Dropping the call drops
        // the HTTP body and the Host permits, including on epoch retirement.
        let client = self
            .content_client
            .as_ref()
            .ok_or_else(|| capnp::Error::failed("executable retrieval not provisioned".into()))?;
        select_executable(client, root, path)
            .await
            .map_err(|_| capnp::Error::failed("executable retrieval failed".into()))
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
                results
                    .get()
                    .init_outcome()
                    .init_directory()
                    .set_bytes(&cid.to_bytes());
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
        loaded
            .reborrow()
            .init_bytecode_cid()
            .set_bytes(&identity.to_bytes());
        if let Some(cid) = source {
            loaded.init_source_file().set_bytes(&cid.to_bytes());
        }
        reply.set_executor(executor);
        Ok(())
    }
}

impl runtime::Server for RuntimeImpl {
    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        self.check_epoch()?;
        let input = Executable::read(params.get()?.get_executable()?)
            .map_err(|error| capnp::Error::failed(error.to_string()))?;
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
