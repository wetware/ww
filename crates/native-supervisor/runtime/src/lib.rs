//! Private Host-to-supervisor bindings.
macro_rules! bindings {
    ($($name:ident),*) => {$(
        pub mod $name {
            include!(concat!(env!("OUT_DIR"), "/", stringify!($name), ".rs"));
        }
    )*};
}
bindings!(native_capnp, system_capnp, routing_capnp, http_capnp);

// Scope the generated-code exceptions to the auth schema, as in authority.
#[allow(clippy::extra_unused_type_parameters, clippy::match_single_binding)]
pub mod auth_capnp {
    include!(concat!(env!("OUT_DIR"), "/auth_capnp.rs"));
}
