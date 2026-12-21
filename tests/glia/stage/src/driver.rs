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
    if let Some(kind) = mode.strip_prefix("delegated-") {
        return delegated(grants, kind).await;
    }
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
    finish(output(name, stage).await?).await
}

async fn finish(bytes: Vec<u8>) -> capnp::Result<()> {
    write(bytes, false)
        .await
        .map_err(|error| capnp::Error::failed(format!("final output transfer: {error}")))
}

async fn output(name: &str, stage: glia_driver::Stage) -> capnp::Result<Vec<u8>> {
    if !stage.diagnostics.is_empty() {
        write(stage.diagnostics, true).await?;
    }
    if stage.truncated {
        write(b"[truncated]\n".to_vec(), true).await?;
    }
    match stage.output {
        Ok(bytes) => Ok(bytes),
        Err(error) => Err(capnp::Error::failed(format!("{name} stage: {error:?}"))),
    }
}

// Successful child grafts are separate from the deliberately blocked Gate.
struct Empty;
impl membrane::Server for Empty {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(b"glia-test");
        Ok(())
    }
}

// Qualification adapter only. Source transport echoes prepared component WAT.
// It neither compiles Glia nor decides whether the result may run.
async fn delegated(grants: membrane::Client, kind: &str) -> capnp::Result<()> {
    let response = restricted(&grants, if kind == "source" { 2 } else { 1 }).await?;
    let extras = response.get()?.get_extras()?;
    let assembler = system::get_extra(&extras, "glia.assembler")?;
    let input = glia_stdio::read_input().await?;
    let wat = match kind {
        "source" => {
            let probe = system::get_extra(&extras, "glia.frontend")?;
            let stage = glia_driver::run(
                probe,
                capnp_rpc::new_client(Empty),
                &["frontend", "probe"],
                &input,
                pending(),
            )
            .await;
            output("frontend", stage).await?
        }
        "core" => glia_driver::build_command(&input)
            .map_err(|error| capnp::Error::failed(format!("builder: {error}")))?,
        "component" => input,
        _ => return Err(failed("unknown delegated mode")),
    };
    let stage = glia_driver::run(
        assembler,
        capnp_rpc::new_client(Empty),
        &["assembler"],
        &wat,
        pending(),
    )
    .await;
    finish(output("assembler", stage).await?).await
}
