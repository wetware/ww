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
            <crate::system_capnp::execution_offer::Client as HasTypeId>::TYPE_ID,
            0xe670_4a9f_ea0b_147e
        );
        assert_eq!(
            <crate::system_capnp::auth_policy::Client as HasTypeId>::TYPE_ID,
            0xb132_2fcb_32c1_3bc1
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
