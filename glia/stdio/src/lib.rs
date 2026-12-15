use wit_bindgen::StreamResult;

// Match cell::sched::MAX_COMPONENT_BYTES without linking the Host into the Cell.
pub const STAGE_LIMIT: usize = 8 * 1024 * 1024;

pub mod stdio {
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
            interface stderr {
                use types.{error-code};
                write-via-stream: func(data: stream<u8>) -> future<result<_, error-code>>;
            }
            world stage-stdio { import stdin; import stdout; import stderr; }
        "#,
        world: "stage-stdio",
        generate_all,
    });
}

pub fn failed(message: &str) -> capnp::Error {
    capnp::Error::failed(message.into())
}

pub async fn write(bytes: Vec<u8>, stderr: bool) -> capnp::Result<()> {
    use stdio::wasi::cli;
    let (mut writer, reader) = stdio::wit_stream::new();
    let done = if stderr {
        cli::stderr::write_via_stream(reader)
    } else {
        cli::stdout::write_via_stream(reader)
    };
    let remaining = writer.write_all(bytes).await;
    drop(writer);
    done.await.map_err(|_| failed("stdio completion"))?;
    if !remaining.is_empty() {
        return Err(failed("short write"));
    }
    Ok(())
}

pub async fn read_input() -> capnp::Result<Vec<u8>> {
    let (mut input, done) = stdio::wasi::cli::stdin::read_via_stream();
    let mut bytes = Vec::new();
    loop {
        let (status, chunk) = input.read(Vec::with_capacity(16 * 1024)).await;
        if bytes.len() + chunk.len() > STAGE_LIMIT {
            return Err(failed("oversize input"));
        }
        bytes.extend(chunk);
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => break,
            StreamResult::Cancelled => return Err(failed("stdin cancelled")),
        }
    }
    drop(input);
    done.await.map_err(|_| failed("stdin completion"))?;
    Ok(bytes)
}
