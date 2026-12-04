//! Deterministic accepted-stream child: EOF -> Membrane gate -> output ->
//! Membrane completion gate -> exit. Gates are RPC promises, never sleeps.

use system::{system_capnp::membrane, Guest};
use wit_bindgen::StreamResult;

mod stdio {
    wit_bindgen::generate!({
        inline: r#"
            package wasi:cli@0.3.0;
            interface types { enum error-code { io, illegal-byte-sequence, pipe } }
            interface stdin {
                use types.{error-code};
                read-via-stream: func() -> tuple<stream<u8>, future<result<_, error-code>>>;
            }
            interface stdout {
                use types.{error-code};
                write-via-stream: func(data: stream<u8>) -> future<result<_, error-code>>;
            }
            world lifecycle-stdio { import stdin; import stdout; }
        "#,
        world: "lifecycle-stdio",
        generate_all,
    });
}

fn failed(message: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(message.to_string())
}

async fn write_stdout(mut output: Vec<u8>) -> Result<(), capnp::Error> {
    let (mut writer, reader) = stdio::wit_stream::new();
    let completion = stdio::wasi::cli::stdout::write_via_stream(reader);
    let remaining = writer.write_all(output).await;
    output = remaining;
    drop(writer);
    if !output.is_empty() {
        return Err(failed("stdout dropped before all bytes were accepted"));
    }
    completion
        .await
        .map_err(|error| failed(format!("stdout: {error:?}")))
}

async fn read_stdin() -> Result<Vec<u8>, capnp::Error> {
    let (mut input, completion) = stdio::wasi::cli::stdin::read_via_stream();
    let mut request = Vec::new();
    loop {
        let (status, bytes) = input.read(Vec::with_capacity(16 * 1024)).await;
        request.extend_from_slice(&bytes);
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => break,
            StreamResult::Cancelled => return Err(failed("stdin cancelled")),
        }
    }
    drop(input);
    completion
        .await
        .map_err(|error| failed(format!("stdin: {error:?}")))?;
    Ok(request)
}

async fn run_prefix_probe(
    membrane: system::system_capnp::membrane::Client,
) -> Result<(), capnp::Error> {
    if std::env::var("CONTENT_LENGTH").is_ok() {
        return Err(failed("unknown-length probe received CONTENT_LENGTH"));
    }
    let (mut input, completion) = stdio::wasi::cli::stdin::read_via_stream();
    let mut observed = false;
    loop {
        let (status, bytes) = input.read(Vec::with_capacity(16 * 1024)).await;
        if !observed && !bytes.is_empty() {
            membrane.graft_request().send().promise.await?;
            observed = true;
        }
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => break,
            StreamResult::Cancelled => return Err(failed("stdin cancelled")),
        }
    }
    if !observed {
        return Err(failed("prefix probe received no request bytes"));
    }
    drop(input);
    completion
        .await
        .map_err(|error| failed(format!("stdin: {error:?}")))?;
    write_stdout(b"Status: 200 OK\r\nContent-Type: text/plain\r\n\r\nprefix-ok".to_vec()).await
}

async fn run_output_first_probe(
    membrane: system::system_capnp::membrane::Client,
) -> Result<(), capnp::Error> {
    const PRESSURE_BYTES: usize = 256 * 1024;
    if std::env::var("CONTENT_LENGTH").ok().as_deref() != Some("262144") {
        return Err(failed("output-first probe received wrong CONTENT_LENGTH"));
    }
    let mut response = b"Status: 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
    response.resize(response.len() + PRESSURE_BYTES, b'O');
    write_stdout(response).await?;

    let request = read_stdin().await?;
    if request.len() != PRESSURE_BYTES || request.iter().any(|byte| *byte != b'I') {
        return Err(failed("output-first probe received wrong request body"));
    }
    membrane.graft_request().send().promise.await?;
    Ok(())
}

struct StreamLifecycle;

impl Guest for StreamLifecycle {
    async fn run() -> Result<(), ()> {
        system::run(|membrane: membrane::Client| async move {
            match std::env::var("HTTP_X_WAGI_PROBE").as_deref() {
                Ok("prefix") => return run_prefix_probe(membrane).await,
                Ok("output-first") => return run_output_first_probe(membrane).await,
                _ => {}
            }
            let (mut input, completion) = stdio::wasi::cli::stdin::read_via_stream();
            let mut request = Vec::new();
            loop {
                let (status, bytes) = input.read(Vec::with_capacity(16 * 1024)).await;
                request.extend_from_slice(&bytes);
                match status {
                    StreamResult::Complete(_) => {}
                    StreamResult::Dropped => break,
                    StreamResult::Cancelled => return Err(failed("stdin cancelled")),
                }
            }
            drop(input);
            completion
                .await
                .map_err(|error| failed(format!("stdin: {error:?}")))?;

            // Calling the supplied Membrane proves input EOF reached the child.
            // The host controls when this RPC resolves and supplies output bytes.
            let response = membrane.graft_request().send().promise.await?;
            let mut output = response.get()?.get_peer_id()?.to_vec();
            output.extend_from_slice(&request);
            drop(response);

            let (mut writer, reader) = stdio::wit_stream::new();
            let completion = stdio::wasi::cli::stdout::write_via_stream(reader);
            let write = async move {
                let remaining = writer.write_all(output).await;
                drop(writer);
                if remaining.is_empty() {
                    Ok(())
                } else {
                    Err(failed("stdout dropped before all bytes were accepted"))
                }
            };
            let (written, flushed) = futures::join!(write, async { completion.await });
            written?;
            flushed.map_err(|error| failed(format!("stdout: {error:?}")))?;

            // Keep the child alive after output until the test authorizes exit.
            // A failed gateway must release it even while this RPC is pending.
            membrane.graft_request().send().promise.await?;
            Ok(())
        })
        .await
        .map_err(|error| eprintln!("stream lifecycle probe: {error}"))
    }
}

system::export!(StreamLifecycle);
