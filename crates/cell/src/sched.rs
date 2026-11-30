//! Constants for Cell grants, executor handoffs and the paired epoch publisher.
//! See `doc/designs/fuel-scheduling.md`.

/// Default fixed desired quantum in fuel units.
pub const INITIAL_FUEL: u64 = 1_000_000;

/// Maximum native quantum and ceiling for legacy epoch authority.
pub const MAX_FUEL: u64 = 10_000_000;

/// Default lower bound when clamping the legacy one-shot desired quantum.
pub const MIN_FUEL: u64 = 10_000;

/// Maximum metered work before requesting a Store-retaining executor handoff.
/// A sparse checkpoint may cross this distance by at most K - 1 units.
pub const YIELD_INTERVAL: u64 = 10_000;

/// Admission limit on the encoded executable supplied to a Cell.
pub const MAX_COMPONENT_BYTES: usize = 8 * 1024 * 1024;

/// The sparse profile bounds excess over a positive grant to K - 1 units.
/// Reserving K leaves a positive physical balance for Wasmtime's resumable
/// refill. Only the logical grant authorizes guest execution.
pub const YIELD_RESERVE: u64 = crate::engine::FUEL_CHECKPOINT_INTERVAL as u64;

/// Epoch tick interval in milliseconds.  The epoch tick task calls
/// `Engine::increment_epoch()` at this rate and publishes the paired sequence.
pub const EPOCH_TICK_MS: u64 = 10;
