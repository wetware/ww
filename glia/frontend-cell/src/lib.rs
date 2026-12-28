//! One UTF-8 command in, one complete ABI v2 core on success.
//! This entry has no RPC transport, image loader or tool grants.
use glia_frontend::{command, types::Planning, SOURCE_BYTES};
use glia_stdio::{read_bounded, write};
mod diagnostic;
mod library;
#[cfg(all(feature = "measure", target_arch = "wasm32"))]
mod meter;
mod prelude;
mod profile;

wit_bindgen::generate!({
    inline: r#"
        package wasi:cli@0.3.0;
        interface run { run: async func() -> result; }
        world frontend { export run; }
    "#,
    generate_all,
});

const REVISION: u32 = 1;

fn compile(
    input: &[u8],
    work: &mut u32,
    plan: command::SpecializationLimits,
    emit: command::Limits,
) -> Result<String, Vec<u8>> {
    let source = std::str::from_utf8(input).map_err(|e| diagnostic::encoding(e, input.len()))?;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    meter::input();
    if let Some(view) = glia_frontend::source::FhsLibrary::from_env().map_err(diagnostic::source)? {
        let compiled = library::compile(&view, source, REVISION, work, plan, emit)?;
        #[cfg(all(feature = "measure", target_arch = "wasm32"))]
        meter::checked(*work);
        return Ok(compiled);
    }
    let analysis =
        prelude::analyze(source, REVISION, work, Planning::Guarded).map_err(diagnostic::check)?;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    meter::checked(*work);
    command::core_wat(&analysis, work, plan, emit).map_err(diagnostic::lower)
}

struct Frontend;
impl exports::wasi::cli::run::Guest for Frontend {
    async fn run() -> Result<(), ()> {
        #[cfg(all(feature = "measure", target_arch = "wasm32"))]
        let start = meter::snapshot();
        let mut work = profile::WORK;
        let result = read_bounded(SOURCE_BYTES)
            .await
            .map_err(diagnostic::input)
            .and_then(|bytes| compile(&bytes, &mut work, profile::PLAN, profile::EMIT));
        // Source and all borrowed data have been released before transfer.
        match result {
            Ok(text) => {
                #[cfg(all(feature = "measure", target_arch = "wasm32"))]
                let output = meter::snapshot().1;
                write(text.into_bytes(), false).await.map_err(|_| ())?;
                #[cfg(all(feature = "measure", target_arch = "wasm32"))]
                write(meter::report(start, output, work), true)
                    .await
                    .map_err(|_| ())?;
                Ok(())
            }
            Err(message) => {
                let _ = write(message, true).await;
                Err(())
            }
        }
    }
}
export!(Frontend);

#[cfg(test)]
#[path = "../../frontend/tests/fixtures/faults.rs"]
mod faults;
#[cfg(test)]
mod tests;
