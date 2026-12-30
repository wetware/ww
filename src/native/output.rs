//! Own both private reads inside the lifecycle future. A caller can retain
//! buffered bytes after reap, but cannot retain a supervisor via a blocked read.
use super::failed;
use crate::system_capnp::byte_stream;
use futures::future::{try_join_all, LocalBoxFuture};
use std::{cell::Cell, future::Future, rc::Rc, time::Duration};
use tokio::io::AsyncWriteExt;

type Drain = LocalBoxFuture<'static, capnp::Result<bool>>;
const BUFFER: usize = 64 << 10;

struct Output {
    stream: byte_stream::Client,
    eof: Rc<Cell<bool>>,
}

impl byte_stream::Server for Output {
    async fn read(
        self: Rc<Self>,
        params: byte_stream::ReadParams,
        mut results: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        let n = params.get()?.get_max_bytes();
        let mut read = self.stream.read_request();
        read.get().set_max_bytes(n);
        let response = read.send().promise.await?;
        let data = response.get()?.get_data()?;
        if n > 0 && data.is_empty() && !self.eof.get() {
            return Err(failed("native output incomplete"));
        }
        results.get().set_data(data);
        Ok(())
    }

    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        self.eof.set(true);
        self.stream.close_request().send().promise.await?;
        Ok(())
    }
}

pub(super) fn buffer(remote: byte_stream::Client, drains: &mut Vec<Drain>) -> byte_stream::Client {
    let (reader, mut writer) = tokio::io::duplex(BUFFER);
    let eof = Rc::new(Cell::new(false));
    let output = Output {
        stream: capnp_rpc::new_client(rpc::ByteStreamImpl::new(reader, rpc::StreamMode::ReadOnly)),
        eof: eof.clone(),
    };
    drains.push(Box::pin(async move {
        loop {
            let mut read = remote.read_request();
            read.get().set_max_bytes(BUFFER as u32);
            let reply = read.send().promise.await?;
            let data = reply.get()?.get_data()?;
            if data.is_empty() {
                eof.set(true);
                return Ok(true);
            }
            if writer.write_all(data).await.is_err() {
                // The public stream was closed or its last owner disappeared.
                // Keep draining the sibling independently.
                return Ok(false);
            }
        }
    }));
    capnp_rpc::new_client(output)
}

// Delivery and teardown have distinct outcomes. On timeout, error or
// cancellation, dropping the aggregate future drops both private reads.
pub(super) async fn observe<T>(
    wait: impl Future<Output = capnp::Result<T>>,
    drains: Vec<Drain>,
    grace: Duration,
) -> (capnp::Result<T>, bool) {
    tokio::pin!(wait);
    // A failed handoff can leave no drains even when private wait succeeds.
    let both_eof =
        |result: capnp::Result<Vec<bool>>| result.is_ok_and(|streams| streams == [true, true]);
    let mut output = try_join_all(drains);
    tokio::select! {
        result = &mut wait => {
            let complete = result.is_ok() && tokio::time::timeout(grace, output).await.is_ok_and(both_eof);
            (result, complete)
        }
        delivered = &mut output => (wait.await, both_eof(delivered)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Source(Rc<Cell<bool>>, RefCell<Option<Vec<u8>>>);
    impl Drop for Source {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    impl byte_stream::Server for Source {
        async fn read(
            self: Rc<Self>,
            _: byte_stream::ReadParams,
            mut results: byte_stream::ReadResults,
        ) -> capnp::Result<()> {
            let mut bytes = self.1.borrow_mut();
            let remaining = bytes.as_mut().ok_or_else(|| failed("read failure"))?;
            let n = remaining.len().min(BUFFER);
            results.get().set_data(&remaining[..n]);
            remaining.drain(..n);
            Ok(())
        }
    }

    #[tokio::test]
    async fn private_wait_requires_both_streams_to_report_complete_output() {
        for count in 0..=2 {
            let drains: Vec<Drain> = (0..count)
                .map(|_| Box::pin(async { Ok(true) }) as Drain)
                .collect();
            let (result, complete) =
                observe(async { Ok(137) }, drains, Duration::from_secs(1)).await;
            assert_eq!(result.unwrap(), 137);
            assert_eq!(complete, count == 2);
        }
    }

    #[tokio::test]
    async fn early_close_does_not_claim_eof_or_cancel_the_sibling() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut drains = Vec::new();
                let make =
                    |bytes| capnp_rpc::new_client(Source(Rc::default(), RefCell::new(Some(bytes))));
                let abandoned = buffer(make(vec![1; BUFFER + 1]), &mut drains);
                let sibling = buffer(make(vec![2]), &mut drains);
                let wait = async {
                    abandoned.close_request().send().promise.await?;
                    Ok(23)
                };
                let (result, complete) = observe(wait, drains, Duration::from_secs(1)).await;
                assert_eq!(result.unwrap(), 23);
                assert!(!complete);
                for expected in [vec![2u8], vec![]] {
                    let mut read = sibling.read_request();
                    read.get().set_max_bytes(16);
                    let reply = read.send().promise.await.unwrap();
                    assert_eq!(reply.get().unwrap().get_data().unwrap(), expected);
                }
            })
            .await;
    }

    #[tokio::test]
    async fn stalled_output_and_sibling_errors_preserve_wait_and_drop_readers() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for fail in [false, true] {
                    let mut drains = Vec::new();
                    let mut sources = Vec::new();
                    let mut streams = Vec::new();
                    for data in [Some(vec![7; BUFFER + 1]), (!fail).then(Vec::new)] {
                        let dropped = Rc::new(Cell::new(false));
                        let source =
                            capnp_rpc::new_client(Source(dropped.clone(), RefCell::new(data)));
                        streams.push(buffer(source, &mut drains));
                        sources.push(dropped);
                    }
                    let (result, complete) =
                        observe(async { Ok(23) }, drains, Duration::from_millis(50)).await;
                    assert_eq!(result.unwrap(), 23);
                    assert!(!complete);
                    tokio::task::yield_now().await;
                    assert!(sources.iter().all(|d| d.get()));
                    let mut incomplete = false;
                    for _ in 0..2 {
                        let mut read = streams[0].read_request();
                        read.get().set_max_bytes(BUFFER as u32);
                        match read.send().promise.await {
                            Ok(reply) => {
                                assert_eq!(reply.get().unwrap().get_data().unwrap().len(), BUFFER)
                            }
                            Err(error) => {
                                assert!(error.to_string().contains("native output incomplete"));
                                incomplete = true;
                                break;
                            }
                        }
                    }
                    assert!(incomplete);
                }
            })
            .await;
    }
}
