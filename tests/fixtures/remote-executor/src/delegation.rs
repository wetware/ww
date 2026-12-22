use capnp::capability::Rc;
use system::system_capnp::{executor, membrane, runtime};
use system::ExtraError;

use super::{callback_client::JobGrant, check_bytecode, check_output, failed};
use crate::{result_capnp::result_sink, RESULT_SINK};

struct AnchorGrant {
    peer: Vec<u8>,
    worker: Option<executor::Client>,
    sink: Option<result_sink::Client>,
}

impl membrane::Server for AnchorGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer);
        let caps = [
            (
                "worker",
                self.worker.as_ref().map(|worker| worker.client.clone()),
            ),
            (
                RESULT_SINK,
                self.sink.as_ref().map(|sink| sink.client.clone()),
            ),
        ];
        let caps = caps
            .into_iter()
            .filter_map(|(name, cap)| Some((name, cap?)));
        let mut extras = grant.init_extras(caps.clone().count() as u32);
        for (index, (name, cap)) in caps.enumerate() {
            let mut export = extras.reborrow().get(index as u32);
            export.set_name(name);
            export.init_cap().set_as_capability(cap.hook);
        }
        Ok(())
    }
}

async fn load(runtime: &runtime::Client, path: &str) -> capnp::Result<executor::Client> {
    let bytes = std::fs::read(path).map_err(failed)?;
    let mut load = runtime.load_request();
    load.get().set_wasm(&bytes);
    load.send().promise.await?.get()?.get_executor()
}

pub(super) async fn supervise(
    grant: &membrane::graft_results::Reader<'_>,
    root: &str,
    worker_cid: &str,
) -> capnp::Result<()> {
    let runtime = grant.get_runtime()?;
    let sink: result_sink::Client = system::get_extra(&grant.get_extras()?, RESULT_SINK)?;
    let worker = load(&runtime, &format!("/ipfs/{root}/worker.wasm")).await?;
    // The stand-in is a separate Cell running another role of main.wasm.
    let anchor = load(&runtime, &format!("/ipfs/{root}/main.wasm")).await?;
    for (worker, sink, report) in [
        (
            Some(worker.clone()),
            Some(sink.clone()),
            b"anchor verified worker exit 37\n".as_slice(),
        ),
        (
            Some(worker),
            None,
            b"anchor verified worker exit 38\n".as_slice(),
        ),
        (None, Some(sink), b"missing worker Executor\n".as_slice()),
    ] {
        let mut spawn = anchor.spawn_request();
        let mut params = spawn.get();
        params.set_membrane(capnp_rpc::new_client(AnchorGrant {
            peer: grant.get_peer_id()?.to_vec(),
            worker,
            sink,
        }));
        let mut args = params.init_args(3);
        args.set(0, "anchor");
        args.set(1, "anchor");
        args.set(2, worker_cid);
        let child = spawn.send().promise.await?.get()?.get_process()?;
        check_output(&child, report, 0).await?;
    }
    println!("delegation verified: worker exits 37 and 38; missing Executor denied");
    Ok(())
}

pub(super) async fn anchor(
    grant: &membrane::graft_results::Reader<'_>,
    worker_cid: &str,
) -> capnp::Result<()> {
    if grant.has_runtime() {
        return Err(failed("Anchor stand-in received Runtime"));
    }
    let extras = grant.get_extras()?;
    let sink = match system::get_extra(&extras, RESULT_SINK) {
        Ok(sink) => Some(sink),
        Err(ExtraError::NotFound { .. }) => None,
        Err(error) => return Err(error.into()),
    };
    let worker = match system::get_extra(&extras, "worker") {
        Ok(worker) => worker,
        Err(ExtraError::NotFound { .. }) if sink.is_some() => {
            println!("missing worker Executor");
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    check_bytecode(&worker, worker_cid).await?;

    let (output, exit): (&[u8], _) = if sink.is_some() {
        (b"callback result=78\n", 37)
    } else {
        (b"callback capability absent\n", 38)
    };
    let mut spawn = worker.spawn_request();
    let mut params = spawn.get();
    params.set_membrane(capnp_rpc::new_client(JobGrant {
        peer: grant.get_peer_id()?.to_vec(),
        sink,
    }));
    let mut args = params.init_args(2);
    args.set(0, "callback-worker");
    args.set(1, crate::job_result::JOB_TOKEN);
    let child = spawn.send().promise.await?.get()?.get_process()?;
    check_output(&child, output, exit).await?;
    println!("anchor verified worker exit {exit}");
    Ok(())
}
