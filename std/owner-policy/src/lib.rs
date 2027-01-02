//! Personal Host policy. Only Terminal supplies the verified login key.
//! The Host peer ID comes from PID0, never from the login connection.

use ed25519_dalek::VerifyingKey;
use libp2p_identity::{ed25519, PeerId, PublicKey};
use system::system_capnp::{auth_policy, membrane};
use system::{auth_capnp, http_capnp, routing_capnp, system_capnp as sys};
use user_id::UserId;

#[allow(dead_code)]
mod registration_capnp {
    include!(concat!(env!("OUT_DIR"), "/registration_capnp.rs"));
}
use registration_capnp::policy_service;

struct Policy {
    #[cfg(not(feature = "glia-source"))]
    native: Option<String>,
    host: PeerId,
    base: OwnerSession,
}

impl policy_service::Server for Policy {
    async fn ready(
        self: capnp::capability::Rc<Self>,
        _: policy_service::ReadyParams,
        _: policy_service::ReadyResults,
    ) -> capnp::Result<()> {
        // The promised export resolves only after the bootstrap graft succeeds.
        Ok(())
    }
}

fn owner(host: PeerId, verified: &[u8]) -> Option<UserId> {
    let key = ed25519::PublicKey::try_from_bytes(verified).ok()?;
    if PublicKey::from(key).to_peer_id() != host {
        return None;
    }
    let identity = VerifyingKey::from_bytes(verified.try_into().ok()?).ok()?;
    UserId::from_public_key(&identity).ok()
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let Some(id) = owner(self.host, params.get_verifying_key()?) else {
            results.get().init_decision().set_denied(());
            return Ok(());
        };

        // Only this login can activate the staged Runtime. Never cache it on
        // Policy or substitute a bootstrap capability if issuance fails.
        let mut session = self.base.clone();
        // The paired development wrapper keeps the ExecutionIssuer and the
        // Runtime template private. On a stock Host this build grants only Stat.
        let paired = !params.has_execution() && !params.has_available_runtime();
        if !cfg!(feature = "glia-source") || paired {
            for entry in params.get_applications()? {
                let name = match entry.get_name()?.to_str()? {
                    "glia.source" => "glia.source",
                    "glia.wat" => "glia.wat",
                    "glia.shell" => "glia.shell",
                    #[cfg(feature = "glia-source")]
                    "command.executor" => "command.executor",
                    _ => continue,
                };
                if session.applications.iter().any(|(key, _)| *key == name) {
                    return Err(capnp::Error::failed("duplicate application".into()));
                }
                session
                    .applications
                    .push((name, entry.get_cap().get_as_capability()?));
            }
        }
        #[cfg(not(feature = "glia-source"))]
        self.select_execution(params, &mut session).await?;
        let mut grant = results.get().init_decision().init_granted();
        grant.reborrow().init_user_id().set_bytes(&id.to_bytes());
        grant.set_session(capnp_rpc::new_client(session));
        Ok(())
    }
}

// Read the bootstrap once. Retain only the individual capabilities selected
// for the owner, independently of any future additions to PID0's grant.
#[derive(Clone)]
struct OwnerSession {
    applications: Vec<(&'static str, sys::executor::Client)>,
    runtime: Option<sys::runtime::Client>,
    peer_id: Vec<u8>,
    command_path: Vec<Vec<u8>>,
    stat: sys::stat::Client,
    stream_listener: Option<sys::stream_listener::Client>,
    stream_dialer: Option<sys::stream_dialer::Client>,
    vat_listener: Option<sys::vat_listener::Client>,
    vat_dialer: Option<sys::vat_client::Client>,
    http_listener: Option<sys::http_listener::Client>,
    http_dialer: Option<http_capnp::http_client::Client>,
    finder: Option<routing_capnp::finder::Client>,
    announcer: Option<routing_capnp::announcer::Client>,
    authority: Option<auth_capnp::authority::Client>,
}

impl Policy {
    // The operator explicitly pairs PID0 and this policy with one route.
    // The availableRuntime template alone never authorizes a container.
    #[cfg(not(feature = "glia-source"))]
    async fn select_execution(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        session: &mut OwnerSession,
    ) -> capnp::Result<()> {
        let invalid = || capnp::Error::failed("invalid native selection".into());
        let mut runtime_image = None;
        if let Some(selection) = &self.native {
            let (route, cid) = selection.split_once(':').ok_or_else(invalid)?;
            let manifest = hex::decode(cid).map_err(|_| invalid())?;
            match route {
                "direct" | "once" => {
                    // command.executor and Runtime are mutually exclusive.
                    let mut request = params.get_execution()?.executor_request();
                    request.get().set_single_use(route == "once");
                    let mut image = request.get().init_executable().init_container();
                    image.set_manifest(&manifest);
                    image.set_platform("linux/arm64");
                    let reply = request.send().promise.await?;
                    session
                        .applications
                        .push(("command.executor", reply.get()?.get_executor()?));
                    return Ok(());
                }
                "runtime" => runtime_image = Some(manifest),
                _ => return Err(invalid()),
            }
        }
        if params.has_available_runtime() {
            let available = params.get_available_runtime()?;
            let wasm = !matches!(
                available.get_wasm()?.which()?,
                sys::wasm_selection::None(())
            );
            let native = runtime_image.filter(|_| available.has_containers());
            let pull = available.get_acquire_containers()
                && matches!(
                    available.get_containers()?.which()?,
                    sys::container_selection::Any(())
                );
            if !wasm && native.is_none() && !pull {
                return Ok(());
            }
            let mut request = params.get_execution()?.runtime_request();
            let mut scope = request.get().init_scope();
            if wasm {
                scope.reborrow().set_wasm(available.get_wasm()?)?;
                scope.set_acquire_wasm(available.get_acquire_wasm());
            }
            if pull {
                // PID0 checked the profile pin at registration. Any retains
                // only that prepared allocation plus authorized sources.
                scope.set_acquire_containers(true);
                scope.init_containers().set_any(());
            } else if let Some(cid) = native {
                let mut image = scope.init_containers().init_only(1).get(0);
                image.set_manifest(&cid);
                image.set_platform("linux/arm64");
            }
            let reply = request.send().promise.await?;
            session.runtime = Some(reply.get()?.get_runtime()?);
        }
        Ok(())
    }

    fn from_graft(grant: membrane::graft_results::Reader<'_>) -> capnp::Result<Self> {
        let host = PeerId::from_bytes(grant.get_peer_id()?)
            .map_err(|_| capnp::Error::failed("invalid Host peer ID".into()))?;
        if !grant.has_stat() {
            return Err(capnp::Error::failed("owner policy requires Stat".into()));
        }
        let network = grant.get_network()?;
        let stream = network.get_stream();
        let vat = network.get_vat();
        let http = network.get_http();
        let routing = grant.get_routing()?;
        let base = OwnerSession {
            applications: Vec::new(),
            runtime: None,
            peer_id: host.to_bytes(),
            command_path: system::command_path(grant)?,
            stat: grant.get_stat()?,
            stream_listener: stream
                .has_listener()
                .then(|| stream.get_listener())
                .transpose()?,
            stream_dialer: stream
                .has_dialer()
                .then(|| stream.get_dialer())
                .transpose()?,
            vat_listener: vat.has_listener().then(|| vat.get_listener()).transpose()?,
            vat_dialer: vat.has_dialer().then(|| vat.get_dialer()).transpose()?,
            http_listener: http
                .has_listener()
                .then(|| http.get_listener())
                .transpose()?,
            http_dialer: http.has_dialer().then(|| http.get_dialer()).transpose()?,
            finder: routing
                .has_finder()
                .then(|| routing.get_finder())
                .transpose()?,
            announcer: routing
                .has_announcer()
                .then(|| routing.get_announcer())
                .transpose()?,
            authority: grant
                .has_authority()
                .then(|| grant.get_authority())
                .transpose()?,
        };
        Ok(Self {
            #[cfg(not(feature = "glia-source"))]
            native: std::env::var("WW_NATIVE_PROFILE").ok(),
            host,
            base,
        })
    }
}

impl membrane::Server for OwnerSession {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        grant.set_stat(self.stat.clone());
        if !self.applications.is_empty() {
            let mut extras = grant.reborrow().init_extras(self.applications.len() as u32);
            for (index, (name, client)) in self.applications.iter().enumerate() {
                let mut entry = extras.reborrow().get(index as u32);
                entry.set_name(*name);
                entry
                    .init_cap()
                    .set_as_capability(client.client.clone().hook);
            }
        }
        if cfg!(feature = "glia-source") {
            return Ok(());
        }
        system::set_command_path(grant.reborrow(), &self.command_path)?;
        if let Some(runtime) = &self.runtime {
            grant.set_runtime(runtime.clone());
        }
        let mut network = grant.reborrow().init_network();
        let mut stream = network.reborrow().init_stream();
        if let Some(listener) = &self.stream_listener {
            stream.set_listener(listener.clone());
        }
        if let Some(dialer) = &self.stream_dialer {
            stream.set_dialer(dialer.clone());
        }
        let mut vat = network.reborrow().init_vat();
        if let Some(listener) = &self.vat_listener {
            vat.set_listener(listener.clone());
        }
        if let Some(dialer) = &self.vat_dialer {
            vat.set_dialer(dialer.clone());
        }
        let mut http = network.init_http();
        if let Some(listener) = &self.http_listener {
            http.set_listener(listener.clone());
        }
        if let Some(dialer) = &self.http_dialer {
            http.set_dialer(dialer.clone());
        }
        let mut routing = grant.reborrow().init_routing();
        if let Some(finder) = &self.finder {
            routing.set_finder(finder.clone());
        }
        if let Some(announcer) = &self.announcer {
            routing.set_announcer(announcer.clone());
        }
        if let Some(authority) = &self.authority {
            grant.set_authority(authority.clone());
        }
        Ok(())
    }
}

async fn serve() -> capnp::Result<()> {
    let (send, receive) = futures::channel::oneshot::channel::<Policy>();
    let export: policy_service::Client = capnp_rpc::new_future_client(async move {
        let policy = receive
            .await
            .map_err(|_| capnp::Error::failed("owner policy initialization failed".into()))?;
        Ok(capnp_rpc::new_client(policy))
    });
    system::serve(export.client, |bootstrap: membrane::Client| async move {
        let policy = {
            let response = bootstrap.graft_request().send().promise.await?;
            Policy::from_graft(response.get()?)?
        };
        send.send(policy)
            .map_err(|_| capnp::Error::failed("owner policy export dropped".into()))?;
        std::future::pending().await
    })
    .await
}

struct OwnerPolicy;

impl system::Guest for OwnerPolicy {
    async fn run() -> Result<(), ()> {
        serve().await.map_err(|e| eprintln!("owner policy: {e}"))
    }
}
system::export!(OwnerPolicy);

#[cfg(test)]
mod tests {
    use super::*;

    struct Stub;
    impl sys::stat::Server for Stub {}
    impl sys::runtime::Server for Stub {}
    impl sys::executor::Server for Stub {}
    impl auth_capnp::identity::Server for Stub {}
    impl registration_capnp::registrar::Server for Stub {}

    #[test]
    fn owner_requests_only_the_available_runtime_after_key_verification() -> capnp::Result<()> {
        use capnp::traits::ImbueMut;
        use std::{cell::Cell, rc::Rc};

        struct Issuer(Rc<Cell<usize>>);
        impl sys::execution_issuer::Server for Issuer {
            async fn runtime(
                self: capnp::capability::Rc<Self>,
                params: sys::execution_issuer::RuntimeParams,
                mut results: sys::execution_issuer::RuntimeResults,
            ) -> capnp::Result<()> {
                self.0.set(self.0.get() + 1);
                let scope = params.get()?.get_scope()?;
                assert!(matches!(
                    scope.get_wasm()?.which()?,
                    sys::wasm_selection::Any(())
                ));
                assert!(scope.get_acquire_wasm());
                assert!(!scope.has_containers() && !scope.get_acquire_containers());
                results.get().set_runtime(capnp_rpc::new_client(Stub));
                Ok(())
            }
        }

        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        let other = ed25519_dalek::SigningKey::from_bytes(&[2; 32]).verifying_key();
        let host = PublicKey::from(ed25519::PublicKey::try_from_bytes(key.as_bytes()).unwrap())
            .to_peer_id();
        let mut message = capnp::message::Builder::new_default();
        let mut caps = Vec::new();
        let mut source = message.init_root::<membrane::graft_results::Builder<'_>>();
        source.imbue_mut(&mut caps);
        source.set_peer_id(&host.to_bytes());
        source.set_stat(capnp_rpc::new_client(Stub));
        let policy: auth_policy::Client =
            capnp_rpc::new_client(Policy::from_graft(source.into_reader())?);
        for (verified, available) in [(other, true), (key, false), (key, true)] {
            let calls = Rc::new(Cell::new(0));
            let mut request = policy.authorize_request();
            request.get().set_verifying_key(verified.as_bytes());
            request
                .get()
                .set_execution(capnp_rpc::new_client(Issuer(calls.clone())));
            let application: sys::executor::Client = capnp_rpc::new_client(Stub);
            let mut entry = request.get().init_applications(1).get(0);
            entry.set_name("glia.source");
            entry.init_cap().set_as_capability(application.client.hook);
            if available {
                let mut scope = request.get().init_available_runtime();
                scope.reborrow().init_wasm().set_any(());
                scope.set_acquire_wasm(true);
                scope.init_containers().set_any(());
            }
            let reply = futures::executor::block_on(request.send().promise)?;
            let expected = verified == key && available && !cfg!(feature = "glia-source");
            assert_eq!(calls.get(), usize::from(expected));
            match reply.get()?.get_decision()?.which()? {
                auth_policy::decision::Denied(()) => assert_ne!(verified, key),
                auth_policy::decision::Granted(grant) => {
                    assert_eq!(verified, key);
                    let grant = futures::executor::block_on(
                        grant.get_session()?.graft_request().send().promise,
                    )?;
                    assert_eq!(grant.get()?.has_runtime(), expected);
                    let extras = grant.get()?.get_extras()?;
                    if cfg!(feature = "glia-source") {
                        assert!(extras.is_empty());
                    } else {
                        // Explicit tool selection is independent of Runtime.
                        assert_eq!(extras.len(), 1);
                        assert_eq!(extras.get(0).get_name()?.to_str()?, "glia.source");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn owner_keeps_only_selected_handles_across_grafts() -> capnp::Result<()> {
        use capnp::traits::{Imbue, ImbueMut};

        // Model a bootstrap with more authority than stock PID0 supplies.
        let mut message = capnp::message::Builder::new_default();
        let mut caps = Vec::new();
        let mut source = message.init_root::<membrane::graft_results::Builder<'_>>();
        source.imbue_mut(&mut caps);
        assert!(Policy::from_graft(source.reborrow_as_reader()).is_err());
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        let host = PublicKey::from(ed25519::PublicKey::try_from_bytes(key.as_bytes()).unwrap())
            .to_peer_id();
        source.set_peer_id(&host.to_bytes());
        assert!(Policy::from_graft(source.reborrow_as_reader()).is_err());
        source.set_stat(capnp_rpc::new_client(Stub));
        source.set_identity(capnp_rpc::new_client(Stub));
        source.set_runtime(capnp_rpc::new_client(Stub));
        let registrar: registration_capnp::registrar::Client = capnp_rpc::new_client(Stub);
        let mut entry = source.init_extras(1).get(0);
        entry.set_name("auth.register");
        entry.init_cap().set_as_capability(registrar.client.hook);
        let mut graft = message.get_root_as_reader::<membrane::graft_results::Reader<'_>>()?;
        graft.imbue(&caps);
        let policy: auth_policy::Client = capnp_rpc::new_client(Policy::from_graft(graft)?);
        drop(message);
        drop(caps);
        let mut request = policy.authorize_request();
        request.get().set_verifying_key(key.as_bytes());
        let reply = futures::executor::block_on(request.send().promise)?;
        let auth_policy::decision::Granted(grant) = reply.get()?.get_decision()?.which()? else {
            panic!("expected owner grant");
        };
        let session = grant.get_session()?;
        for _ in 0..2 {
            let response = futures::executor::block_on(session.graft_request().send().promise)?;
            let grant = response.get()?;
            assert_eq!(grant.get_peer_id()?, host.to_bytes());
            assert!(grant.has_stat());
            assert!(!grant.has_identity() && !grant.has_runtime() && !grant.has_authority());
            assert!(grant.get_extras()?.is_empty());
            assert!(!grant.get_network()?.get_stream().has_dialer());
            assert!(!grant.get_routing()?.has_finder());
        }
        // An offer is not an instruction to forward every entry. Only the
        // paired restricted profile accepts an independently offered command.
        for names in [
            &["glia.wat", "native.executor", "command.executor"][..],
            &["glia.wat", "glia.wat"][..],
        ] {
            let mut request = policy.authorize_request();
            request.get().set_verifying_key(key.as_bytes());
            let mut list = request.get().init_applications(names.len() as u32);
            for (index, name) in names.iter().enumerate() {
                let client: sys::executor::Client = capnp_rpc::new_client(Stub);
                let mut entry = list.reborrow().get(index as u32);
                entry.set_name(*name);
                entry.init_cap().set_as_capability(client.client.hook);
            }
            let reply = futures::executor::block_on(request.send().promise);
            if names.len() == 2 {
                assert!(reply.is_err_and(|e| e.to_string().contains("duplicate application")));
                continue;
            }
            let reply = reply?;
            let auth_policy::decision::Granted(grant) = reply.get()?.get_decision()?.which()?
            else {
                panic!("expected owner grant");
            };
            let response =
                futures::executor::block_on(grant.get_session()?.graft_request().send().promise)?;
            let extras = response.get()?.get_extras()?;
            assert_eq!(extras.len(), 1 + u32::from(cfg!(feature = "glia-source")));
            assert_eq!(extras.get(0).get_name()?.to_str()?, "glia.wat");
            #[cfg(feature = "glia-source")]
            assert_eq!(extras.get(1).get_name()?.to_str()?, "command.executor");
        }
        Ok(())
    }

    #[cfg(not(feature = "glia-source"))]
    #[test]
    fn owner_requests_container_pull_on_the_runtime() -> capnp::Result<()> {
        use capnp::traits::ImbueMut;
        use std::{cell::Cell, rc::Rc};

        struct PullIssuer(Rc<Cell<usize>>);
        impl sys::execution_issuer::Server for PullIssuer {
            async fn runtime(
                self: capnp::capability::Rc<Self>,
                params: sys::execution_issuer::RuntimeParams,
                mut results: sys::execution_issuer::RuntimeResults,
            ) -> capnp::Result<()> {
                self.0.set(self.0.get() + 1);
                let scope = params.get()?.get_scope()?;
                assert!(scope.get_acquire_containers());
                assert!(matches!(
                    scope.get_containers()?.which()?,
                    sys::container_selection::Any(())
                ));
                assert!(!scope.has_wasm() && !scope.get_acquire_wasm());
                results.get().set_runtime(capnp_rpc::new_client(Stub));
                Ok(())
            }
        }

        let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]).verifying_key();
        let host = PublicKey::from(ed25519::PublicKey::try_from_bytes(key.as_bytes()).unwrap())
            .to_peer_id();
        let mut message = capnp::message::Builder::new_default();
        let mut caps = Vec::new();
        let mut source = message.init_root::<membrane::graft_results::Builder<'_>>();
        source.imbue_mut(&mut caps);
        source.set_peer_id(&host.to_bytes());
        source.set_stat(capnp_rpc::new_client(Stub));
        let policy: auth_policy::Client =
            capnp_rpc::new_client(Policy::from_graft(source.into_reader())?);
        let calls = Rc::new(Cell::new(0));
        let mut request = policy.authorize_request();
        request.get().set_verifying_key(key.as_bytes());
        request
            .get()
            .set_execution(capnp_rpc::new_client(PullIssuer(calls.clone())));
        let mut scope = request.get().init_available_runtime();
        scope.set_acquire_containers(true);
        scope.init_containers().set_any(());
        let reply = futures::executor::block_on(request.send().promise)?;
        assert_eq!(calls.get(), 1);
        let auth_policy::decision::Granted(grant) = reply.get()?.get_decision()?.which()? else {
            panic!("expected owner grant");
        };
        let session =
            futures::executor::block_on(grant.get_session()?.graft_request().send().promise)?;
        let grant = session.get()?;
        assert!(grant.has_runtime());
        assert!(!grant.has_identity() && !grant.has_authority());
        Ok(())
    }

    #[test]
    fn only_the_matching_credential_resolves_to_its_canonical_user_id() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        let other = ed25519_dalek::SigningKey::from_bytes(&[2; 32]).verifying_key();
        let host = PublicKey::from(ed25519::PublicKey::try_from_bytes(key.as_bytes()).unwrap())
            .to_peer_id();
        assert_eq!(
            owner(host, key.as_bytes()),
            Some(UserId::from_public_key(&key).unwrap())
        );
        assert_eq!(owner(host, other.as_bytes()), None);
        assert_eq!(owner(host, &host.to_bytes()), None);
        assert_eq!(owner(host, &[]), None);
    }
}
