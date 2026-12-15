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

async fn read_input() -> capnp::Result<Vec<u8>> {
    let (mut input, done) = stdio::wasi::cli::stdin::read_via_stream();
    let mut bytes = Vec::new();
    loop {
        let (status, chunk) = input.read(Vec::with_capacity(16 * 1024)).await;
        if bytes.len() + chunk.len() > glia_driver::STAGE_LIMIT {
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

pub async fn run(grants: membrane::Client, mode: String) -> capnp::Result<()> {
    let response = grants.graft_request().send().promise.await?;
    let tool = system::get_extra(&response.get()?.get_extras()?, "tool")?;
    let (signal, active) = oneshot::channel();
    let child = capnp_rpc::new_client(Gate(RefCell::new(Some(signal))));
    let input = read_input().await?;
    let stage = glia_driver::run(tool, child, &["tool", &mode], &input, async {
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
        Ok(bytes) => write(bytes, false).await,
        Err(error) => Err(capnp::Error::failed(format!("stage: {error:?}"))),
    }
}
