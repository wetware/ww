use super::*;
use futures::channel::oneshot;
use std::cell::RefCell;
use std::future::{pending, Future};

// This membrane grants no capabilities. A graft proves the tool is executing.
struct Gate(RefCell<Option<oneshot::Sender<()>>>);
impl membrane::Server for Gate {
    fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        _: membrane::GraftResults,
    ) -> impl Future<Output = capnp::Result<()>> + 'static {
        self.0.borrow_mut().take().unwrap().send(()).unwrap();
        pending()
    }
}

pub async fn run(grants: membrane::Client, mode: String) -> capnp::Result<()> {
    let response = grants.graft_request().send().promise.await?;
    let tool = system::get_extra(&response.get()?.get_extras()?, "tool")?;
    let (signal, active) = oneshot::channel();
    let child = capnp_rpc::new_client(Gate(RefCell::new(Some(signal))));
    let input = glia_stdio::read_input().await?;
    let input = if matches!(mode.as_str(), "core" | "wrap") {
        let wat = glia_driver::build_command(&input)
            .map_err(|error| capnp::Error::failed(format!("builder: {error}")))?;
        // Harness-only replay to retain the WAT passed to the assembler.
        if mode == "wrap" {
            return write(wat, false).await;
        }
        wat
    } else {
        input
    };
    let name = if matches!(mode.as_str(), "assemble" | "core") {
        "assembler"
    } else {
        "tool"
    };
    let stage = glia_driver::run(tool, child, &[name, &mode], &input, async {
        if active.await.is_err() {
            pending::<()>().await;
        }
    })
    .await;
    if !stage.diagnostics.is_empty() {
        write(stage.diagnostics, true).await?;
    }
    if stage.truncated {
        write(b"[truncated]\n".to_vec(), true).await?;
    }
    match stage.output {
        Ok(bytes) => write(bytes, false)
            .await
            .map_err(|error| capnp::Error::failed(format!("final output transfer: {error}"))),
        Err(error) => Err(capnp::Error::failed(format!("{name} stage: {error:?}"))),
    }
}
