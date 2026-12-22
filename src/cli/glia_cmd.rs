//! Native Glia client. Command registration waits for installed tool admission.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "pending the #867 accepted artifact handoff")
)]
mod output;
