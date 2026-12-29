use super::{
    p3_types, resolution_error, CidDirectoryContext, IpfsDirectoryContext, IpfsFilesystem,
};
use wasmtime::component::{Access, FutureReader, StreamReader};

// The preopen anchors virtual paths. Its native staging directory is private.
struct RootListing {
    listing: futures::future::BoxFuture<
        'static,
        Result<Vec<p3_types::DirectoryEntry>, p3_types::ErrorCode>,
    >,
    status: Option<tokio::sync::oneshot::Sender<Result<(), p3_types::ErrorCode>>>,
}

impl<D> wasmtime::component::StreamProducer<D> for RootListing {
    type Item = p3_types::DirectoryEntry;
    type Buffer = wasmtime::component::VecBuffer<Self::Item>;

    fn poll_produce<'a>(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        mut store: wasmtime::StoreContextMut<'a, D>,
        mut destination: wasmtime::component::Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        use std::task::Poll;
        use wasmtime::component::StreamResult;
        if self.status.is_none() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        if destination.remaining(&mut store) == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let result = match self.listing.as_mut().poll(cx) {
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
            Poll::Ready(result) => result,
        };
        let status = result.map(|entries| destination.set_buffer(entries.into()));
        if let Some(tx) = self.status.take() {
            let _ = tx.send(status);
        }
        Poll::Ready(Ok(StreamResult::Dropped))
    }
}

type DirectoryStream = (
    StreamReader<p3_types::DirectoryEntry>,
    FutureReader<Result<(), p3_types::ErrorCode>>,
);

pub(super) fn read<T: 'static>(
    mut store: Access<'_, T, IpfsFilesystem>,
    context: CidDirectoryContext,
) -> wasmtime::Result<DirectoryStream> {
    let scope = store.get().filesystem_scope.clone();
    let logical = store.get().filesystem_resources.try_logical_io();
    let listing = Box::pin(async move {
        let logical = logical.map_err(|_| p3_types::ErrorCode::Busy)?;
        let mut traversal = context
            .tree
            .traversal_in(&scope, logical)
            .map_err(|_| p3_types::ErrorCode::Io)?;
        let entries = context
            .tree
            .ls_dir_in(&mut traversal, &context.root)
            .await
            .map_err(|err| p3_types::ErrorCode::from(resolution_error(err)))?;
        if scope.cancellation().is_cancelled() {
            return Err(p3_types::ErrorCode::Interrupted);
        }
        Ok(entries
            .into_iter()
            .map(|entry| p3_types::DirectoryEntry {
                name: entry.name,
                type_: match entry.entry_type {
                    crate::vfs::EntryType::Dir => p3_types::DescriptorType::Directory,
                    crate::vfs::EntryType::File => p3_types::DescriptorType::RegularFile,
                    crate::vfs::EntryType::Symlink { .. } => p3_types::DescriptorType::SymbolicLink,
                },
            })
            .collect())
    });
    stream(store, listing)
}

pub(super) fn read_ipfs<T: 'static>(
    mut store: Access<'_, T, IpfsFilesystem>,
    context: IpfsDirectoryContext,
) -> wasmtime::Result<DirectoryStream> {
    let cancellation = store.get().filesystem_scope.cancellation();
    let logical = store.get().filesystem_resources.try_logical_io();
    // Unread streams retain only a shared listing. Charge each read and
    // defer copying the verified names until the consumer polls.
    stream(
        store,
        Box::pin(async move {
            let _logical = logical.map_err(|_| p3_types::ErrorCode::Busy)?;
            if cancellation.is_cancelled() {
                return Err(p3_types::ErrorCode::Interrupted);
            }
            Ok(context
                .entries
                .iter()
                .map(|entry| p3_types::DirectoryEntry {
                    name: entry.name.clone(),
                    type_: match entry.kind {
                        cache::DirectoryEntryKind::File => p3_types::DescriptorType::RegularFile,
                        cache::DirectoryEntryKind::Directory => p3_types::DescriptorType::Directory,
                        cache::DirectoryEntryKind::Symlink => {
                            p3_types::DescriptorType::SymbolicLink
                        }
                    },
                })
                .collect())
        }),
    )
}

fn stream<T: 'static>(
    mut store: Access<'_, T, IpfsFilesystem>,
    listing: futures::future::BoxFuture<
        'static,
        Result<Vec<p3_types::DirectoryEntry>, p3_types::ErrorCode>,
    >,
) -> wasmtime::Result<DirectoryStream> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut status = FutureReader::new(&mut store, async move {
        wasmtime::error::Ok(rx.await.unwrap_or(Err(p3_types::ErrorCode::Interrupted)))
    })?;
    match StreamReader::new(
        &mut store,
        RootListing {
            listing,
            status: Some(tx),
        },
    ) {
        Ok(stream) => Ok((stream, status)),
        Err(err) => {
            status.close(&mut store)?;
            Err(err)
        }
    }
}
