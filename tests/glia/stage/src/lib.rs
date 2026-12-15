//! Two distinct test Cells. Only the driver links the production stage runner.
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

fn failed(message: &str) -> capnp::Error {
    capnp::Error::failed(message.into())
}

async fn write(bytes: Vec<u8>, stderr: bool) -> capnp::Result<()> {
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

#[cfg(not(feature = "tool"))]
mod driver;
#[cfg(feature = "tool")]
mod tool;

struct Fixture;
impl Guest for Fixture {
    async fn run() -> Result<(), ()> {
        #[cfg(not(feature = "tool"))]
        use driver::run;
        #[cfg(feature = "tool")]
        use tool::run;

        let guard = system::CompletionGuard::new();
        let done = guard.clone();
        let result = system::run(move |grants| async move {
            run(grants, std::env::args().nth(1).unwrap()).await?;
            done.complete();
            Ok(())
        })
        .await
        .and_then(|_| guard.require("fixture"));
        result.map_err(|error| eprintln!("{error}"))
    }
}
system::export!(Fixture);
