//! Native Glia client. Command registration waits for installed tool admission.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "pending the #867 accepted artifact handoff")
)]
mod output;

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "private until installed compile dispatch is available"
    )
)]
mod input;

#[cfg(unix)]
mod descriptor;
