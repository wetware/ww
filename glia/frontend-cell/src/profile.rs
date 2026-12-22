//! Initial command allowances. The native parity harness uses this exact profile.
use glia_frontend::command::{Limits, SpecializationLimits, STAGE_LIMIT};

pub const WORK: u32 = 10_000_000;
pub const PLAN: SpecializationLimits = SpecializationLimits {
    bodies: 4096,
    pending: 16384,
    operations: 65536,
    calls: 32768,
    bytes: 8 << 20,
};
pub const EMIT: Limits = Limits {
    functions: PLAN.bodies + 1,
    locals: 8192,
    operations: PLAN.operations,
    scratch_bytes: 1 << 20,
    output_bytes: STAGE_LIMIT,
};
