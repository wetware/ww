//! Finite compiler command. The provisioner supplies the selected sibling
//! Executors and retains lifecycle supervision and final artifact acceptance.
use glia_driver::{build_command, Failure, DIAGNOSTIC_LIMIT, STAGE_LIMIT};
use glia_stdio::{failed, read_bounded, write};
use system::{
    system_capnp::{executor, membrane},
    CompletionGuard, Guest,
};

#[cfg(all(feature = "measure", target_arch = "wasm32"))]
use glia_stdio::meter;

// Match glia_frontend::SOURCE_BYTES without linking a compiler into the driver.
const SOURCE_LIMIT: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Source,
    Core,
    Component,
}

struct Empty;
impl membrane::Server for Empty {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(b"glia-driver");
        Ok(())
    }
}

struct Tools {
    frontend: Option<executor::Client>,
    assembler: executor::Client,
}

async fn tools(grants: membrane::Client, mode: Mode) -> capnp::Result<Tools> {
    let reply = grants.graft_request().send().promise.await?;
    let graft = reply.get()?;
    let extras = graft.get_extras()?;
    let source = mode == Mode::Source;
    if graft.get_peer_id()?.is_empty()
        || graft.has_runtime()
        || graft.has_stat()
        || graft.has_identity()
        || graft.has_authority()
        || graft.has_network()
        || graft.has_routing()
        || extras.len() != if source { 2 } else { 1 }
    {
        return Err(failed("unexpected driver grants"));
    }
    // Exact cardinality plus both distinct names excludes duplicate grants.
    Ok(Tools {
        assembler: system::get_extra(&extras, "glia.assembler")?,
        frontend: source
            .then(|| system::get_extra(&extras, "glia.frontend"))
            .transpose()?,
    })
}

async fn stage(name: &str, tool: executor::Client, input: Vec<u8>) -> capnp::Result<Vec<u8>> {
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    let start = std::time::Instant::now();
    // External cancellation belongs to the provisioner. There is no guest
    // cancellation channel or kill grant. Run through the child's wait.
    let result = glia_driver::run(
        tool,
        capnp_rpc::new_client(Empty),
        &[name],
        &input,
        std::future::pending(),
    )
    .await;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    let sample = (start.elapsed().as_micros(), input.len());
    drop(input);
    if !result.diagnostics.is_empty() {
        write(result.diagnostics, true).await?;
    }
    if result.truncated {
        write(b"[truncated]\n".to_vec(), true).await?;
    }
    let bytes = result.output.map_err(|e| {
        // Do not copy arbitrary RPC error text into a stage diagnostic.
        let reason = match e {
            Failure::Spawn(_) => "Spawn".to_owned(),
            Failure::Transport(_) => "Transport".to_owned(),
            Failure::Cleanup(_) => "Cleanup".to_owned(),
            other => format!("{other:?}"),
        };
        failed(&format!("{name} stage: {reason}"))
    })?;
    if bytes.is_empty() {
        return Err(failed(&format!("{name} stage: empty output")));
    }
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    write(
        format!("stage,{name},{},{},{}\n", sample.1, bytes.len(), sample.0).into_bytes(),
        true,
    )
    .await?;
    Ok(bytes)
}

async fn compile(grants: membrane::Client) -> capnp::Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = match (args.next().as_deref(), args.next()) {
        (Some("source"), None) => Mode::Source,
        (Some("core"), None) => Mode::Core,
        (Some("component"), None) => Mode::Component,
        _ => return Err(failed("expected source, core or component")),
    };
    let tools = tools(grants, mode).await?;
    let limit = if mode == Mode::Source {
        SOURCE_LIMIT
    } else {
        STAGE_LIMIT
    };
    let input = read_bounded(limit)
        .await
        .map_err(|e| failed(&format!("input: {e:?}")))?;
    let wat = if mode == Mode::Component {
        input
    } else {
        let core = match tools.frontend {
            Some(front) => stage("frontend", front, input).await?,
            None => input,
        };
        build_command(&core).map_err(|e| failed(&format!("builder: {e}")))?
    };
    // Only the provisioned assembler validates and returns the final binary.
    let binary = stage("assembler", tools.assembler, wat).await?;
    write(binary, false)
        .await
        .map_err(|_| failed("final output transfer"))?;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    write(meter::report("driver"), true).await?;
    Ok(())
}

struct Driver;
impl Guest for Driver {
    async fn run() -> Result<(), ()> {
        let guard = CompletionGuard::new();
        let done = guard.clone();
        let result = system::run(move |grants| async move {
            compile(grants).await?;
            done.complete();
            Ok(())
        })
        .await
        .and_then(|_| guard.require("driver"));
        if let Err(error) = result {
            let mut message = format!("driver: {error}");
            message.truncate(message.floor_char_boundary(DIAGNOSTIC_LIMIT - 1));
            message.push('\n');
            let _ = write(message.into_bytes(), true).await;
            return Err(());
        }
        Ok(())
    }
}
system::export!(Driver);
