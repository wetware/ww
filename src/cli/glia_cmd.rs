//! Native Glia client. Command registration waits for installed tool admission.

#[cfg(unix)]
mod descriptor;

#[cfg(unix)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "private until the installed source operation is linked"
    )
)]
mod dispatch;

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
#[allow(
    dead_code,
    reason = "private until a policy exports the supervised source Executor"
)]
mod compile;
