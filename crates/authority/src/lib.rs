//! Epoch-scoped capability primitives over Cap'n Proto RPC.
//!
//! - **Epoch** -- a host-local monotonic generation identifying the currently authoritative deployment state
//! - **EpochGuard** -- checks whether a capability's epoch is still current
//! - **MembraneServer** -- server that exposes epoch-scoped authority through `graft()`
//! - **GraftBuilder** -- trait for populating domain-specific graft fields

#[allow(unused_parens, clippy::match_single_binding)]
pub mod system_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/system_capnp.rs"));
}

#[allow(unused_parens, clippy::match_single_binding)]
pub mod routing_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/routing_capnp.rs"));
}

#[allow(
    unused_parens,
    clippy::extra_unused_type_parameters,
    clippy::match_single_binding
)]
pub mod auth_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/auth_capnp.rs"));
}

#[allow(unused_parens, clippy::match_single_binding)]
pub mod http_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/http_capnp.rs"));
}

#[allow(unused_parens, clippy::match_single_binding)]
pub mod discovery_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/discovery_capnp.rs"));
}

// Apply the same validation to both independently generated bindings.
#[path = "../../../capnp/discovery_types.rs"]
pub mod discovery_types;

#[path = "../../../capnp/socket_address.rs"]
mod socket_address;

#[path = "../../../capnp/command_path.rs"]
mod command_path_wire;
pub use command_path_wire::{command_path, set_command_path, MAX_COMMAND_PATH_ENTRIES};

#[allow(
    unused_parens,
    clippy::extra_unused_type_parameters,
    clippy::match_single_binding
)]
pub mod topic_capnp {
    include!(concat!(env!("OUT_DIR"), "/capnp/topic_capnp.rs"));
}

/// ABI declaration expected inside authenticated execution components.
pub const EXECUTION_GENERATION: [u8; 8] =
    <system_capnp::executor::Client as capnp::traits::HasTypeId>::TYPE_ID.to_le_bytes();

/// Implement Cap'n Proto promise-pipeline conversion for a generated capability client.
///
/// `capnpc` 0.25 declares capability interfaces as pipelined but does not emit the
/// corresponding `FromTypelessPipeline` implementation for their generated clients.
/// Terminal session interfaces need that implementation for
/// `login_request().send().pipeline.get_session()` to be callable. Invoke this macro in
/// the crate that owns a generated session client until the upstream generator emits it.
#[macro_export]
macro_rules! impl_terminal_session_pipeline {
    ($client:path) => {
        impl ::capnp::capability::FromTypelessPipeline for $client {
            fn new(typeless: ::capnp::any_pointer::Pipeline) -> Self {
                <Self as ::capnp::capability::FromClientHook>::new(typeless.as_cap())
            }
        }
    };
}

impl_terminal_session_pipeline!(system_capnp::membrane::Client);
impl_terminal_session_pipeline!(auth_capnp::opaque_session::Client);

#[cfg(test)]
#[allow(clippy::all, dead_code, unreachable_pub)]
mod test_session_capnp {
    include!(concat!(
        env!("OUT_DIR"),
        "/crates/authority/test_session_capnp.rs"
    ));
}

#[cfg(test)]
impl_terminal_session_pipeline!(test_session_capnp::structured_session::Client);

#[cfg(test)]
mod wire_type_id_tests {
    use capnp::traits::HasTypeId;

    #[test]
    fn candidate_sink_carries_bounded_transport_list() -> capnp::Result<()> {
        use crate::discovery_capnp::{candidate_sink, Transport};
        use capnp::message::Builder;

        assert_eq!(
            <crate::discovery_capnp::candidate::Reader as HasTypeId>::TYPE_ID,
            0xf1a4_f4ed_2b45_afb4
        );
        let mut msg = Builder::new_default();
        {
            let mut params = msg.init_root::<candidate_sink::submit_params::Builder>();
            params.set_peer_id(b"peer");
            let mut candidates = params.init_candidates(2);
            {
                let mut candidate = candidates.reborrow().get(0);
                candidate.set_transport(Transport::Tcp);
                let mut destination = candidate.init_destination();
                destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
                destination.set_port(2025);
            }
            {
                let mut candidate = candidates.reborrow().get(1);
                candidate.set_transport(Transport::QuicV1);
                let mut destination = candidate.init_destination();
                destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
                destination.set_port(2026);
            }
        }
        let current = msg.get_root_as_reader::<candidate_sink::submit_params::Reader>()?;
        assert_eq!(current.get_peer_id()?, b"peer");
        let candidates = current.get_candidates()?;
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates.get(0).require_transport()?, Transport::Tcp);
        assert_eq!(candidates.get(0).get_destination()?.get_port(), 2025);
        assert_eq!(candidates.get(1).require_transport()?, Transport::QuicV1);
        assert_eq!(candidates.get(1).get_destination()?.get_port(), 2026);

        // The Cap'n Proto enum default still reads an omitted field as TCP.
        let mut omitted = Builder::new_default();
        {
            let mut params = omitted.init_root::<candidate_sink::submit_params::Builder>();
            params.set_peer_id(b"peer");
            let mut candidates = params.init_candidates(1);
            let candidate = candidates.reborrow().get(0);
            let mut destination = candidate.init_destination();
            destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
            destination.set_port(2025);
        }
        let omitted = omitted.get_root_as_reader::<candidate_sink::submit_params::Reader>()?;
        assert_eq!(
            omitted.get_candidates()?.get(0).require_transport()?,
            Transport::Tcp
        );
        Ok(())
    }

    #[tokio::test]
    async fn candidate_sink_interface_id_rejects_cross_version_dispatch() {
        use crate::discovery_capnp::{candidate_sink, Transport};
        use crate::test_session_capnp::{legacy_candidate_sink, single_transport_candidate_sink};
        use call_guard::{
            call_failure_code, membrane_with_guarded_handoff, CallFailureCode, MethodProfile,
        };
        use capnp::capability::FromClientHook;
        use std::cell::Cell;
        use std::rc::Rc;

        assert_eq!(
            <candidate_sink::Client as HasTypeId>::TYPE_ID,
            0xfefa_1b3e_2056_ea3b
        );
        assert_eq!(
            <legacy_candidate_sink::Client as HasTypeId>::TYPE_ID,
            0x9036_4404_6d2a_e01c
        );
        assert_eq!(
            <single_transport_candidate_sink::Client as HasTypeId>::TYPE_ID,
            0xb95c_cb7e_0f6c_a6f5
        );

        struct NewSink(Rc<Cell<usize>>);
        impl candidate_sink::Server for NewSink {
            async fn submit(
                self: Rc<Self>,
                params: candidate_sink::SubmitParams,
                _: candidate_sink::SubmitResults,
            ) -> capnp::Result<()> {
                let candidates = params.get()?.get_candidates()?;
                assert_eq!(candidates.len(), 1);
                assert!(matches!(
                    candidates.get(0).require_transport()?,
                    Transport::Tcp | Transport::QuicV1
                ));
                self.0.set(self.0.get() + 1);
                Ok(())
            }
        }
        struct SingleTransportSink(Rc<Cell<usize>>);
        impl single_transport_candidate_sink::Server for SingleTransportSink {
            async fn submit(
                self: Rc<Self>,
                params: single_transport_candidate_sink::SubmitParams,
                _: single_transport_candidate_sink::SubmitResults,
            ) -> capnp::Result<()> {
                let params = params.get()?;
                assert_eq!(params.get_peer_id()?, b"peer");
                assert_eq!(params.get_destination()?.get_port(), 2025);
                assert_eq!(params.get_transport(), 1);
                self.0.set(self.0.get() + 1);
                Ok(())
            }
        }
        struct LegacySink(Rc<Cell<usize>>);
        impl legacy_candidate_sink::Server for LegacySink {
            async fn submit(
                self: Rc<Self>,
                params: legacy_candidate_sink::SubmitParams,
                _: legacy_candidate_sink::SubmitResults,
            ) -> capnp::Result<()> {
                assert_eq!(params.get()?.get_peer_id()?, b"peer");
                self.0.set(self.0.get() + 1);
                Ok(())
            }
        }

        async fn new_submit(
            client: &candidate_sink::Client,
            transport: Transport,
        ) -> capnp::Result<()> {
            let mut request = client.submit_request();
            {
                let mut params = request.get();
                params.set_peer_id(b"peer");
                let mut candidates = params.init_candidates(1);
                let mut candidate = candidates.reborrow().get(0);
                candidate.set_transport(transport);
                let mut destination = candidate.init_destination();
                destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
                destination.set_port(2025);
            }
            request.send().promise.await?;
            Ok(())
        }
        async fn legacy_submit(client: &legacy_candidate_sink::Client) -> capnp::Result<()> {
            let mut request = client.submit_request();
            {
                let mut params = request.get();
                params.set_peer_id(b"peer");
                let mut destination = params.init_destination();
                destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
                destination.set_port(2025);
            }
            request.send().promise.await?;
            Ok(())
        }
        async fn single_transport_submit(
            client: &single_transport_candidate_sink::Client,
        ) -> capnp::Result<()> {
            let mut request = client.submit_request();
            {
                let mut params = request.get();
                params.set_peer_id(b"peer");
                let mut destination = params.reborrow().init_destination();
                destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
                destination.set_port(2025);
                params.set_transport(1);
            }
            request.send().promise.await?;
            Ok(())
        }

        let new_admitted = Rc::new(Cell::new(0));
        let raw_new: candidate_sink::Client =
            capnp_rpc::new_client_from_rc(Rc::new(NewSink(new_admitted.clone())));
        new_submit(&raw_new, Transport::QuicV1).await.unwrap();
        assert_eq!(new_admitted.get(), 1);
        // An old caller reaches the new server dispatch and rejects before admission.
        let old_caller: legacy_candidate_sink::Client = raw_new.clone().cast_to();
        let error = legacy_submit(&old_caller).await.unwrap_err();
        assert_eq!(error.kind, capnp::ErrorKind::Unimplemented, "{error}");
        assert_eq!(new_admitted.get(), 1);
        // The retired single-transport caller also rejects before admission.
        let single_caller: single_transport_candidate_sink::Client = raw_new.clone().cast_to();
        let error = single_transport_submit(&single_caller).await.unwrap_err();
        assert_eq!(error.kind, capnp::ErrorKind::Unimplemented, "{error}");
        assert_eq!(new_admitted.get(), 1);

        let profile = MethodProfile::new()
            .allow_method(candidate_sink::Client::submit_request)
            .unwrap()
            .build();
        let guarded_new: candidate_sink::Client =
            membrane_with_guarded_handoff(raw_new.clone(), Rc::new(profile));
        new_submit(&guarded_new, Transport::Tcp).await.unwrap();
        assert_eq!(new_admitted.get(), 2);
        let guarded_old_caller: legacy_candidate_sink::Client = guarded_new.clone().cast_to();
        let error = legacy_submit(&guarded_old_caller).await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(new_admitted.get(), 2);
        let guarded_single: single_transport_candidate_sink::Client = guarded_new.clone().cast_to();
        let error = single_transport_submit(&guarded_single).await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(new_admitted.get(), 2);

        let old_admitted = Rc::new(Cell::new(0));
        let raw_old: legacy_candidate_sink::Client =
            capnp_rpc::new_client_from_rc(Rc::new(LegacySink(old_admitted.clone())));
        legacy_submit(&raw_old).await.unwrap();
        assert_eq!(old_admitted.get(), 1);
        // A new caller reaches the old server dispatch and rejects before admission.
        let new_caller: candidate_sink::Client = raw_old.clone().cast_to();
        let error = new_submit(&new_caller, Transport::QuicV1)
            .await
            .unwrap_err();
        assert_eq!(error.kind, capnp::ErrorKind::Unimplemented, "{error}");
        assert_eq!(old_admitted.get(), 1);

        let old_profile = MethodProfile::new()
            .allow_method(legacy_candidate_sink::Client::submit_request)
            .unwrap()
            .build();
        let guarded_old: legacy_candidate_sink::Client =
            membrane_with_guarded_handoff(raw_old.clone(), Rc::new(old_profile));
        legacy_submit(&guarded_old).await.unwrap();
        assert_eq!(old_admitted.get(), 2);
        let guarded_new_caller: candidate_sink::Client = guarded_old.clone().cast_to();
        let error = new_submit(&guarded_new_caller, Transport::QuicV1)
            .await
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(old_admitted.get(), 2);

        // The retired single-transport server also rejects current callers.
        let single_admitted = Rc::new(Cell::new(0));
        let raw_single: single_transport_candidate_sink::Client =
            capnp_rpc::new_client_from_rc(Rc::new(SingleTransportSink(single_admitted.clone())));
        single_transport_submit(&raw_single).await.unwrap();
        assert_eq!(single_admitted.get(), 1);
        let new_caller: candidate_sink::Client = raw_single.clone().cast_to();
        let error = new_submit(&new_caller, Transport::QuicV1)
            .await
            .unwrap_err();
        assert_eq!(error.kind, capnp::ErrorKind::Unimplemented, "{error}");
        assert_eq!(single_admitted.get(), 1);
        let single_profile = MethodProfile::new()
            .allow_method(single_transport_candidate_sink::Client::submit_request)
            .unwrap()
            .build();
        let guarded_single_server: single_transport_candidate_sink::Client =
            membrane_with_guarded_handoff(raw_single.clone(), Rc::new(single_profile));
        single_transport_submit(&guarded_single_server)
            .await
            .unwrap();
        assert_eq!(single_admitted.get(), 2);
        let guarded_new_caller: candidate_sink::Client = guarded_single_server.clone().cast_to();
        let error = new_submit(&guarded_new_caller, Transport::QuicV1)
            .await
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(single_admitted.get(), 2);
    }

    #[test]
    fn schema_type_ids_are_pinned() {
        assert_eq!(
            <crate::auth_capnp::signer::Client as HasTypeId>::TYPE_ID,
            0xafaf_af94_68b6_a274
        );
        assert_eq!(
            <crate::auth_capnp::identity::Client as HasTypeId>::TYPE_ID,
            0xa7c2_00e5_b472_6d89
        );
        assert_eq!(
            <crate::auth_capnp::terminal::Client<capnp::any_pointer::Owned> as HasTypeId>::TYPE_ID,
            0xeae8_840b_2a89_8ba9
        );
        assert_eq!(
            <crate::auth_capnp::opaque_session::Client as HasTypeId>::TYPE_ID,
            0xc11f_8355_d7fc_e6bb
        );
        assert_eq!(
            <crate::auth_capnp::authority::Client as HasTypeId>::TYPE_ID,
            0xd119_09df_3e52_3d41
        );
        assert_eq!(
            <crate::system_capnp::export::Reader<'static> as HasTypeId>::TYPE_ID,
            0xbb8d_5590_cb2f_3d2e
        );
        assert_eq!(
            <crate::system_capnp::membrane::Client as HasTypeId>::TYPE_ID,
            0xdb52_c251_06bc_2c5e
        );
        assert_eq!(
            <crate::system_capnp::user_id::Reader<'static> as HasTypeId>::TYPE_ID,
            0xbb3b_119b_4827_a34e
        );
        assert_eq!(
            <crate::system_capnp::execution_issuer::Client as HasTypeId>::TYPE_ID,
            0xba8c_70e5_a81a_0c7e
        );
        assert_eq!(
            <crate::system_capnp::auth_policy::Client as HasTypeId>::TYPE_ID,
            0xdbca_f24c_23d2_26b9
        );
        assert_eq!(
            <crate::system_capnp::node_stat::Reader<'static> as HasTypeId>::TYPE_ID,
            0xa003_44c4_66fb_1f93
        );
        assert_eq!(
            <crate::system_capnp::stat::Client as HasTypeId>::TYPE_ID,
            0xa7b9_b759_cc17_f8ca
        );
        assert_eq!(
            <crate::system_capnp::network::Reader<'static> as HasTypeId>::TYPE_ID,
            0xebd3_804c_6353_4aaf
        );
        assert_eq!(
            <crate::system_capnp::routing::Reader<'static> as HasTypeId>::TYPE_ID,
            0xbd90_34a6_f00b_9064
        );
        assert_eq!(
            <crate::routing_capnp::finder::Client as HasTypeId>::TYPE_ID,
            0xebb8_ace9_d47a_e6a8
        );
        assert_eq!(
            <crate::routing_capnp::announcer::Client as HasTypeId>::TYPE_ID,
            0xf526_74c7_8f63_1b2f
        );
        assert_ne!(
            <crate::routing_capnp::finder::Client as HasTypeId>::TYPE_ID,
            0xa7c3_e8f1_d4b2_9065
        );
        assert_ne!(
            <crate::routing_capnp::announcer::Client as HasTypeId>::TYPE_ID,
            0xa7c3_e8f1_d4b2_9065
        );
    }
}

pub mod epoch;
mod execution;
pub mod issuer;
mod kernel_ready;
pub mod membrane;
pub mod terminal;
mod user_login;
mod user_policy;

pub use call_guard::{call_failure_code, stale_epoch_error, CallFailureCode};
pub use epoch::{Epoch, EpochGuard};
pub use execution::{ExecutionAttempt, ExecutionCommitment, ExecutionIssuer, PendingExecution};
pub use issuer::{AuthorityServer, KeyMethodAuthorization, PolicyCompileError};
pub use kernel_ready::{KernelReadyError, KernelReadyGate, RegisteredPolicy};
pub use membrane::{get_extra, membrane_client, GraftBuilder, MembraneServer, NoExtension};
pub use terminal::{
    AllowAllPolicy, AuthPolicy, AuthenticatedIdentity, AuthorizationError, FixedSessionPolicy,
    LocalPolicyFuture, SessionGrant, SessionTemplate, TerminalServer, DEFAULT_POLICY_TIMEOUT,
};
pub use user_id::{InvalidUserId, UserId};
pub use user_login::{user_terminal_domain, user_terminal_signer, USER_TERMINAL_PROTOCOL};
pub use user_policy::{InMemoryUsers, UserGrant};
