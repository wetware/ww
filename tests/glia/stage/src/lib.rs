//! Two distinct test Cells. Only the driver links the production stage runner.
use glia_stdio::write;
#[cfg(feature = "tool")]
use glia_stdio::{failed, stdio};
use system::{system_capnp::membrane, Guest};
#[cfg(feature = "tool")]
use wit_bindgen::StreamResult;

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
