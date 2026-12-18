use std::{cell::Cell, rc::Rc};

use membrane::{membrane_with_guarded_handoff, Allowlist, MethodProfile};
use system::system_capnp::{executor, membrane as graft};

use super::{check_worker, failed, Membrane};
use crate::{result_capnp::result_sink, RESULT_SINK};

struct JobResult {
    token: Vec<u8>,
    calls: Rc<Cell<usize>>,
}

impl result_sink::Server for JobResult {
    async fn submit(
        self: Rc<Self>,
        params: result_sink::SubmitParams,
        _: result_sink::SubmitResults,
    ) -> capnp::Result<()> {
        self.calls.set(self.calls.get() + 1);
        let params = params.get()?;
        if self.calls.get() != 1 || params.get_token()? != self.token || params.get_value() != 78 {
            return Err(failed(format!(
                "unexpected result submission: count={}, token_matches={}, value={}",
                self.calls.get(),
                params.get_token()? == self.token,
                params.get_value()
            )));
        }
        Ok(())
    }

    async fn unrelated(
        self: Rc<Self>,
        _: result_sink::UnrelatedParams,
        _: result_sink::UnrelatedResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

struct JobGrant {
    peer: Vec<u8>,
    sink: Option<result_sink::Client>,
}

impl graft::Server for JobGrant {
    async fn graft(
        self: Rc<Self>,
        _: graft::GraftParams,
        mut results: graft::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer);
        if let Some(sink) = &self.sink {
            let mut extra = grant.init_extras(1).get(0);
            extra.set_name(RESULT_SINK);
            extra.init_cap().set_as_capability(sink.client.clone().hook);
        }
        Ok(())
    }
}

pub(super) async fn run(worker: &executor::Client, peer: &[u8], prefix: &str) -> capnp::Result<()> {
    let mut token = hex::decode(prefix).map_err(failed)?;
    if token.len() != 16 {
        return Err(failed("job token prefix must contain 16 bytes"));
    }
    token.push(0);
    let calls = Rc::new(Cell::new(0));
    let sink: result_sink::Client = capnp_rpc::new_client(JobResult {
        token: token.clone(),
        calls: calls.clone(),
    });
    let graft = MethodProfile::new()
        .allow_method(Membrane::graft_request)
        .map_err(failed)?;
    let submit = MethodProfile::new()
        .allow_method(result_sink::Client::submit_request)
        .map_err(failed)?;
    let policy = Rc::new(
        graft
            .method_keys()
            .into_iter()
            .chain(submit.method_keys())
            .fold(Allowlist::new(), |policy, method| {
                policy.allow(method.interface_id, method.method_id)
            }),
    );

    for (withheld, sink) in [(false, Some(sink)), (true, None)] {
        token[16] = u8::from(withheld);
        let bootstrap: Membrane = capnp_rpc::new_client(JobGrant {
            peer: peer.to_vec(),
            sink,
        });
        let mut spawn = worker.spawn_request();
        spawn
            .get()
            .set_membrane(membrane_with_guarded_handoff(bootstrap, policy.clone()));
        let mut args = spawn.get().init_args(2);
        args.set(0, "callback-worker");
        args.set(1, hex::encode(&token).as_str());
        let child = spawn
            .send()
            .promise
            .await
            .map_err(|error| failed(format!("Executor.spawn: {error}")))?
            .get()?
            .get_process()?;
        let (output, exit): (&[u8], _) = if withheld {
            (b"callback capability absent\n", 38)
        } else {
            (b"callback result=78\n", 37)
        };
        // B owns the Process across stdout, wait, and verification of the sink.
        check_worker(&child, output, exit).await?;
        if calls.get() != 1 {
            return Err(failed(format!(
                "expected exactly one callback after worker exit {exit}, got {}",
                calls.get()
            )));
        }
        drop(child);
    }
    println!("callback token and result 78 verified; unrelated method denied; stdout and exit 37 verified; withheld sink produced no callback and exit 38");
    Ok(())
}
