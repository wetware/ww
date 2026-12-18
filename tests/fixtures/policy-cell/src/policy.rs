//! An ordinary Cell. Only PID0 and the native test harness receive its export.
use crate::registration_capnp::policy_service;
use crate::{
    failed,
    fixture_capnp::{barrier, leaf, service},
};
use ::membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{cell::OnceCell, io::Write, rc::Rc};
use system::system_capnp::{auth_policy, membrane, stat};

struct Grants {
    peer: Vec<u8>,
    stat: Option<stat::Client>,
    service: service::Client,
}

impl membrane::Server for Grants {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer);
        if let Some(stat) = &self.stat {
            grant.set_stat(stat.clone());
        }
        let mut extra = grant.init_extras(1).get(0);
        extra.set_name("service");
        extra
            .init_cap()
            .set_as_capability(self.service.client.clone().hook);
        Ok(())
    }
}

fn read_only(service: service::Client) -> capnp::Result<service::Client> {
    let open = MethodProfile::new()
        .allow_method(service::Client::open_request)
        .map_err(failed)?;
    let read = MethodProfile::new()
        .allow_method(leaf::Client::read_request)
        .map_err(failed)?;
    let allowed = read
        .method_keys()
        .into_iter()
        .fold(open.build(), |methods, key| {
            methods.allow(key.interface_id, key.method_id)
        });
    Ok(membrane_with_guarded_handoff(service, Rc::new(allowed)))
}

struct Policy {
    // Fixture data consists of two canonical IDs and four public login keys.
    users: [Vec<u8>; 6],
    mode: String,
    ready: Rc<OnceCell<(Grants, Option<barrier::Client>)>>,
}

impl policy_service::Server for Policy {
    async fn ready(
        self: capnp::capability::Rc<Self>,
        _: policy_service::ReadyParams,
        _: policy_service::ReadyResults,
    ) -> capnp::Result<()> {
        self.ready
            .get()
            .map(|_| ())
            .ok_or_else(|| failed("policy not ready"))
    }
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let (source, barrier) = self.ready.get().ok_or_else(|| failed("policy not ready"))?;
        let [alice, bob, first, second, third, replacement] = &self.users;
        let key = params.get()?.get_verifying_key()?;
        // Signal the harness through Alice's existing service, then keep
        // her second authorization in flight until Bob stops the policy.
        if self.mode == "exit" && key == second {
            let response = source.service.open_request().send().promise.await?;
            let mut write = response.get()?.get_leaf()?.write_request();
            write.get().set_value(42);
            write.send().promise.await?;
            return std::future::pending().await;
        }
        if self.mode == "exit" && key == third {
            std::process::exit(42);
        }
        let active = if self.mode == "rotated" {
            replacement
        } else {
            first
        };
        let (id, stat, service) = if key == active || key == second {
            (alice, source.stat.clone(), source.service.clone())
        } else if key == third {
            (bob, None, read_only(source.service.clone())?)
        } else {
            results.get().init_decision().set_denied(());
            return Ok(());
        };
        if let Some(barrier) = barrier {
            barrier.entered_request().send().promise.await?;
        }
        let mut grant = results.get().init_decision().init_granted();
        grant
            .reborrow()
            .init_user_id()
            .set_bytes(if self.mode == "malformed" { &[] } else { id });
        grant.set_session(capnp_rpc::new_client(Grants {
            peer: source.peer.clone(),
            stat,
            service,
        }));
        Ok(())
    }
}

pub(super) async fn run() -> capnp::Result<()> {
    let mut args = std::env::args().skip(1);
    let users = args
        .next()
        .ok_or_else(|| failed("missing fixture users"))?
        .split_whitespace()
        .map(hex::decode)
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed)?
        .try_into()
        .map_err(|_| failed("expected two IDs and four keys"))?;
    let mode = args.next().ok_or_else(|| failed("missing mode"))?;
    let ready = Rc::new(OnceCell::new());
    let policy: policy_service::Client = capnp_rpc::new_client(Policy {
        users,
        mode: mode.clone(),
        ready: ready.clone(),
    });
    system::serve(policy.client, |bootstrap: membrane::Client| async move {
        let response = bootstrap.graft_request().send().promise.await?;
        let grant = response.get()?;
        let extras = grant.get_extras()?;
        let pending = mode == "pending";
        if !grant.has_stat()
            || grant.has_runtime()
            || grant.has_identity()
            || grant.has_network()
            || grant.has_routing()
            || grant.has_authority()
            || extras.len() != 1 + u32::from(pending)
        {
            return Err(failed("unexpected policy authority"));
        }
        let source = Grants {
            peer: grant.get_peer_id()?.to_vec(),
            stat: Some(grant.get_stat()?),
            service: system::get_extra(&extras, "service")?,
        };
        let barrier = pending
            .then(|| system::get_extra(&extras, "barrier"))
            .transpose()?;
        if mode == "fail-start" {
            return Err(failed("fixture failed before readiness"));
        }
        ready
            .set((source, barrier))
            .map_err(|_| failed("already initialized"))?;
        println!("ready");
        std::io::stdout().flush()?;
        std::future::pending().await
    })
    .await
}
