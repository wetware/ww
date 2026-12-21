use wit_bindgen::StreamResult;

#[cfg(all(feature = "measure", target_arch = "wasm32"))]
pub mod meter;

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
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    let start = std::time::Instant::now();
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
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    if !stderr {
        meter::record_output(start);
    }
    Ok(())
}

pub async fn read_input() -> capnp::Result<Vec<u8>> {
    read_bounded(STAGE_LIMIT).await.map_err(|e| {
        failed(match e {
            InputError::Limit => "oversize input",
            InputError::Allocation => "input allocation",
            InputError::Cancelled => "stdin cancelled",
            InputError::Completion => "stdin completion",
        })
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    Limit,
    Allocation,
    Cancelled,
    Completion,
}

fn append(bytes: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<(), InputError> {
    let len = bytes
        .len()
        .checked_add(chunk.len())
        .ok_or(InputError::Limit)?;
    if len > limit {
        return Err(InputError::Limit);
    }
    if len > bytes.capacity() {
        let target = bytes.capacity().saturating_mul(2).max(len).min(limit);
        bytes
            .try_reserve_exact(target - bytes.len())
            .map_err(|_| InputError::Allocation)?;
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

/// Bound the retained input independently of the stage's output allowance.
/// A complete-looking prefix is unusable until the producer confirms EOF.
pub async fn read_bounded(limit: usize) -> Result<Vec<u8>, InputError> {
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    let start = std::time::Instant::now();
    let (mut input, done) = stdio::wasi::cli::stdin::read_via_stream();
    let mut bytes = Vec::new();
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(16 * 1024)
        .map_err(|_| InputError::Allocation)?;
    loop {
        let (status, mut chunk) = input.read(buffer).await;
        append(&mut bytes, &chunk, limit)?;
        match status {
            StreamResult::Complete(_) => {
                chunk.clear();
                buffer = chunk;
            }
            StreamResult::Dropped => break,
            StreamResult::Cancelled => return Err(InputError::Cancelled),
        }
    }
    drop(input);
    done.await.map_err(|_| InputError::Completion)?;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    meter::record_input(start);
    Ok(bytes)
}

#[cfg(test)]
#[path = "../../frontend/tests/fixtures/faults.rs"]
mod faults;

#[test]
fn bounded_input_growth_is_fallible_and_preserves_the_prefix() {
    let mut buffer = Vec::new();
    append(&mut buffer, b"ab", 4).unwrap();
    faults::TRIAL.set(Some((0, 1)));
    let result = append(&mut buffer, b"cd", 4);
    faults::TRIAL.set(None);
    assert_eq!(result, Err(InputError::Allocation));
    assert_eq!(buffer, b"ab");
    append(&mut buffer, b"cd", 4).unwrap();
    assert_eq!(append(&mut buffer, b"e", 4), Err(InputError::Limit));
    assert_eq!(buffer, b"abcd");
}
