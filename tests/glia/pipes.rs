//! Shared Host-side I/O for the two real launch qualifications.
use ww::system_capnp::{byte_stream, process};

// Match the 8 MiB stage transport ceiling for each Host drain. The
// driver applies its smaller diagnostic retention limit before forwarding.
pub(super) const DRAIN_LIMIT: usize = 8 * 1024 * 1024;

pub(super) async fn collect(stream: byte_stream::Client) -> capnp::Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        let mut read = stream.read_request();
        read.get().set_max_bytes(64 * 1024);
        let reply = read.send().promise.await?;
        let data = reply.get()?.get_data()?;
        if data.is_empty() {
            return Ok(output);
        }
        if data.len() > DRAIN_LIMIT - output.len() {
            return Err(capnp::Error::failed("Glia drain exceeds limit".into()));
        }
        output.extend_from_slice(data);
    }
}

pub async fn transfer(
    process: process::Client,
    input: &[u8],
    close_stdout: bool,
) -> capnp::Result<(i32, Vec<u8>, Vec<u8>)> {
    let stdin = process.stdin_request().send().pipeline.get_stream();
    let stdout = process.stdout_request().send().pipeline.get_stream();
    if close_stdout {
        stdout.close_request().send().promise.await?;
    }
    let send = async {
        for chunk in input.chunks(16 * 1024) {
            let mut write = stdin.write_request();
            write.get().set_data(chunk);
            write.send().promise.await?;
        }
        stdin.close_request().send().promise.await
    };
    let (_, out, err, waited) = tokio::try_join!(
        send,
        collect(stdout),
        collect(process.stderr_request().send().pipeline.get_stream()),
        process.wait_request().send().promise
    )?;
    Ok((waited.get()?.get_exit_code(), out, err))
}
