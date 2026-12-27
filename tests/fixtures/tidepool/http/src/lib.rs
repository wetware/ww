//! Operator-supplied qualification roles for the Tidepool HTTP fixture.
//!
//! The handler is the Tidepool application fixture. The compositor and test
//! PID0 are generic test-only composition roles. Nothing in this crate is
//! linked into production PID0 or the Host.

#[cfg(feature = "handler")]
mod handler;

#[cfg(feature = "compositor")]
mod compositor;

#[cfg(feature = "pid0")]
mod pid0;

#[cfg(not(any(feature = "handler", feature = "compositor", feature = "pid0")))]
compile_error!("select exactly one of the handler, compositor or pid0 features");

#[cfg(any(
    all(feature = "handler", feature = "compositor"),
    all(feature = "handler", feature = "pid0"),
    all(feature = "compositor", feature = "pid0")
))]
compile_error!("select exactly one of the handler, compositor or pid0 features");
