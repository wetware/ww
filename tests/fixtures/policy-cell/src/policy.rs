//! An ordinary Cell. Only PID0 and the native test harness receive its export.
use crate::registration_capnp::policy_service;
use crate::{
    failed,
    fixture_capnp::{barrier, leaf, service},
};
use ::membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{fs, io::Write, path::PathBuf, rc::Rc};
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
    source: Grants,
    barrier: Option<barrier::Client>,
}

impl policy_service::Server for Policy {
    async fn ready(
        self: capnp::capability::Rc<Self>,
        _: policy_service::ReadyParams,
        _: policy_service::ReadyResults,
    ) -> capnp::Result<()> {
        // The promised export resolves only after configuration and graft.
        Ok(())
    }
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let source = &self.source;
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
        if key == third {
            match self.mode.as_str() {
                "exit" => std::process::exit(42),
                "exit-zero" => std::process::exit(0),
                _ => {}
            }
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
        if let Some(barrier) = &self.barrier {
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

fn stock_service(
    grant: membrane::graft_results::Reader<'_>,
    mode: &str,
) -> capnp::Result<service::Client> {
    let network = grant.get_network()?;
    let stream = network.get_stream();
    let vat = network.get_vat();
    let routing = grant.get_routing()?;
    // Check the bootstrap itself before resolving the promised export.
    if grant.has_identity() || grant.get_peer_id()?.is_empty() {
        return Err(failed("expected peerId without node signing authority"));
    }
    // The normal case enables /status. The exit cases omit the HTTP listener.
    if !grant.has_authority()
        || !stream.has_listener()
        || !stream.has_dialer()
        || !vat.has_listener()
        || !vat.has_dialer()
        || network.get_http().has_listener() != (mode == "normal")
        || network.get_http().has_dialer()
        || !routing.has_finder()
        || !routing.has_announcer()
        || !grant.get_extras()?.is_empty()
    {
        return Err(failed("unexpected stock policy authority"));
    }
    Ok(crate::shared::service())
}

pub(super) async fn run() -> capnp::Result<()> {
    // Test PID0 supplies fixture data in argv. Stock PID0 only identifies
    // the effective FHS. File names and contents belong to this policy.
    let mut args = std::env::args().skip(1);
    let (users, mode, stock) = if let Some(users) = args.next() {
        (
            users,
            args.next().ok_or_else(|| failed("missing mode"))?,
            false,
        )
    } else {
        let root = PathBuf::from(std::env::var("WW_ROOT").map_err(failed)?);
        (
            fs::read_to_string(root.join("etc/users"))?,
            fs::read_to_string(root.join("etc/mode"))?,
            true,
        )
    };
    let users = users
        .split_whitespace()
        .map(hex::decode)
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed)?
        .try_into()
        .map_err(|_| failed("expected two IDs and four keys"))?;

    // Exceed the Process stdout pipe before exporting. A kernel that waits
    // for registration before draining output would time out here.
    if stock && mode == "normal" {
        std::io::stdout().write_all(&vec![b'.'; 96 * 1024])?;
        std::io::stdout().flush()?;
    }

    // A Host can send ready() while the policy is still awaiting its graft.
    // Queue calls behind the same initialization that supplies authorize().
    let (send, receive) = futures_channel::oneshot::channel::<Policy>();
    let export: policy_service::Client = capnp_rpc::new_future_client(async move {
        let policy = receive
            .await
            .map_err(|_| failed("policy initialization failed"))?;
        Ok(capnp_rpc::new_client(policy))
    });
    system::serve(export.client, |bootstrap: membrane::Client| async move {
        let response = bootstrap.graft_request().send().promise.await?;
        let grant = response.get()?;
        let extras = grant.get_extras()?;
        if !grant.has_stat() || grant.has_runtime() {
            return Err(failed("unexpected policy authority"));
        }
        let pending = mode == "pending";
        let service = if stock {
            stock_service(grant, &mode)?
        } else {
            if grant.has_identity()
                || grant.has_network()
                || grant.has_routing()
                || grant.has_authority()
                || extras.len() != 1 + u32::from(pending)
            {
                return Err(failed("unexpected test PID0 authority"));
            }
            system::get_extra(&extras, "service")?
        };
        let source = Grants {
            peer: grant.get_peer_id()?.to_vec(),
            stat: Some(grant.get_stat()?),
            service,
        };
        let barrier = pending
            .then(|| system::get_extra(&extras, "barrier"))
            .transpose()?;
        if mode == "fail-start" {
            return Err(failed("fixture failed before readiness"));
        }
        send.send(Policy {
            users,
            mode,
            source,
            barrier,
        })
        .map_err(|_| failed("policy export dropped"))?;
        if !stock {
            println!("ready");
            std::io::stdout().flush()?;
        }
        std::future::pending().await
    })
    .await
}
