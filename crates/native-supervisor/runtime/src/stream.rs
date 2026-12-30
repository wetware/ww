//! Async pipe transport and `system::ByteStream` server implementation.

use capnp::capability::Promise;
use native_runtime::system_capnp;
use std::cell::RefCell;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use tokio::io::unix::AsyncFd;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const MAX_READ_BYTES: usize = 64 * 1024;
const STREAM_CLOSED: &str = "stream closed";

pub struct AsyncPipe {
    inner: AsyncFd<OwnedFd>,
}

impl AsyncPipe {
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        set_nonblocking(fd.as_raw_fd())?;
        Ok(Self {
            // SAFETY: OwnedFd stays inside AsyncFd until deregistration.
            inner: unsafe { AsyncFd::register(fd)? },
        })
    }

    pub async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.inner.readable().await?;
            match guard.try_io(|inner| {
                let n = unsafe {
                    libc::read(
                        inner.get_ref().as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            }) {
                Ok(result) => return result,
                Err(_would_block) => continue,
            }
        }
    }

    pub async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut guard = self.inner.writable().await?;
            match guard.try_io(|inner| {
                let n = unsafe {
                    libc::write(
                        inner.get_ref().as_raw_fd(),
                        data.as_ptr() as *const libc::c_void,
                        data.len(),
                    )
                };
                if n < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            }) {
                Ok(Ok(0)) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(Ok(n)) => data = &data[n..],
                Ok(Err(err)) => return Err(err),
                Err(_would_block) => continue,
            }
        }
        Ok(())
    }
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn is_closed_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamMode {
    ReadOnly,
    WriteOnly,
}

struct ByteStreamState {
    pipe: RefCell<Option<Rc<AsyncPipe>>>,
    closed: CancellationToken,
    read_gate: Mutex<()>,
    write_gate: Mutex<()>,
}

pub struct ByteStreamImpl {
    state: Rc<ByteStreamState>,
    mode: StreamMode,
}

impl ByteStreamImpl {
    pub fn new(pipe: AsyncPipe, mode: StreamMode) -> Self {
        Self {
            state: Rc::new(ByteStreamState {
                pipe: RefCell::new(Some(Rc::new(pipe))),
                closed: CancellationToken::new(),
                read_gate: Mutex::new(()),
                write_gate: Mutex::new(()),
            }),
            mode,
        }
    }

    /// A read-only stream permanently at EOF, matching Wetware's closed
    /// stderr stream when pipeStderr is false.
    pub fn eof_read_only() -> Self {
        Self {
            state: Rc::new(ByteStreamState {
                pipe: RefCell::new(None),
                closed: CancellationToken::new(),
                read_gate: Mutex::new(()),
                write_gate: Mutex::new(()),
            }),
            mode: StreamMode::ReadOnly,
        }
    }
}

impl Drop for ByteStreamImpl {
    fn drop(&mut self) {
        self.state.closed.cancel();
    }
}

impl system_capnp::byte_stream::Server for ByteStreamImpl {
    fn read(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::byte_stream::ReadParams,
        mut results: system_capnp::byte_stream::ReadResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        if matches!(self.mode, StreamMode::WriteOnly) {
            return Promise::from_future(async {
                Err(capnp::Error::failed("stream is write-only".into()))
            });
        }
        let max_bytes = match params.get() {
            Ok(reader) => (reader.get_max_bytes() as usize).min(MAX_READ_BYTES),
            Err(err) => return Promise::err(err),
        };
        let state = self.state.clone();
        Promise::from_future(async move {
            if state.closed.is_cancelled() {
                results.get().set_data(&[]);
                return Ok(());
            }
            let _read_guard = tokio::select! {
                guard = state.read_gate.lock() => guard,
                _ = state.closed.cancelled() => {
                    results.get().set_data(&[]);
                    return Ok(());
                }
            };
            if max_bytes == 0 || state.closed.is_cancelled() {
                results.get().set_data(&[]);
                return Ok(());
            }
            let Some(pipe) = state.pipe.borrow().clone() else {
                results.get().set_data(&[]);
                return Ok(());
            };
            let mut buffer = vec![0u8; max_bytes];
            let outcome = tokio::select! {
                biased;
                _ = state.closed.cancelled() => None,
                result = pipe.read(&mut buffer) => Some(result),
            };
            match outcome {
                Some(Ok(n)) => {
                    buffer.truncate(n);
                    results.get().set_data(&buffer);
                    Ok(())
                }
                Some(Err(err)) if is_closed_error(&err) => {
                    results.get().set_data(&[]);
                    Ok(())
                }
                Some(Err(err)) => Err(capnp::Error::failed(err.to_string())),
                None => {
                    results.get().set_data(&[]);
                    Ok(())
                }
            }
        })
    }

    fn write(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::byte_stream::WriteParams,
        _results: system_capnp::byte_stream::WriteResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        if matches!(self.mode, StreamMode::ReadOnly) {
            return Promise::from_future(async {
                Err(capnp::Error::failed("stream is read-only".into()))
            });
        }
        let data = match params.get() {
            Ok(reader) => match reader.get_data() {
                Ok(data) => data.to_vec(),
                Err(err) => return Promise::err(err),
            },
            Err(err) => return Promise::err(err),
        };
        let state = self.state.clone();
        Promise::from_future(async move {
            if state.closed.is_cancelled() {
                return Err(capnp::Error::failed(STREAM_CLOSED.into()));
            }
            let _write_guard = tokio::select! {
                guard = state.write_gate.lock() => guard,
                _ = state.closed.cancelled() => {
                    return Err(capnp::Error::failed(STREAM_CLOSED.into()));
                }
            };
            if data.is_empty() {
                return if state.closed.is_cancelled() {
                    Err(capnp::Error::failed(STREAM_CLOSED.into()))
                } else {
                    Ok(())
                };
            }
            let Some(pipe) = state.pipe.borrow().clone() else {
                return Err(capnp::Error::failed(STREAM_CLOSED.into()));
            };
            let outcome = tokio::select! {
                biased;
                _ = state.closed.cancelled() => None,
                result = pipe.write_all(&data) => Some(result),
            };
            match outcome {
                Some(Ok(())) => Ok(()),
                Some(Err(err)) if is_closed_error(&err) => {
                    Err(capnp::Error::failed(STREAM_CLOSED.into()))
                }
                Some(Err(err)) => Err(capnp::Error::failed(err.to_string())),
                None => Err(capnp::Error::failed(STREAM_CLOSED.into())),
            }
        })
    }

    fn close(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::byte_stream::CloseParams,
        _results: system_capnp::byte_stream::CloseResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        self.state.closed.cancel();
        // Each in-flight operation holds its own reference and polls
        // cancellation before readiness. Never wait for either direction.
        self.state.pipe.borrow_mut().take();
        Promise::ok(())
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
