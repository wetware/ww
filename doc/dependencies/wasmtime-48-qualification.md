# R2 Wasmtime consumer qualification

The consumer baseline is Wetware `32d09fd80e60a228775ba57abf9398cc8c5598df`.
The [fork provenance](wasmtime.md) records the candidate and source changes.

## Prior evidence

[Issue #920](https://github.com/wetware/ww/issues/920#issuecomment-7320724271)
qualified the queued-before-entry waiter-drop regression on `8a8181774beecbb908457ff5341895cb5bc2a52b`,
merged as `031382438c1e40e1ce47b50b165e6de7fd76a98d`. Dropping an ordinary
transaction's waiter leaves both the logical slot and foreground slot charged
until the backend settles. A shared pin uses a different owner for each slot.
The candidate replay uses the cache suite for both paths.

[Issue #785](https://github.com/wetware/ww/issues/785#issuecomment-7317502618)
qualified the five cancellation corrections on `44f263e114e11d8f188a62ef6cd2969de2fd2920`.
Subsequent Wetware changes touched the P3 adapter, filesystem interceptor,
launcher, RPC, and cache. The candidate replay uses the original regression
schedules with the current fixtures and dependency graph.

## Guest builds

The ARM64 macOS lane built the packaged kernel and status, ordinary and kernel
native-P3 fixtures, composed cancellation fixture, authority probe, and Gate 2b
root probe. Each build used nightly-2026-08-30, WASI SDK 34.0 and wasm-tools
1.258.0. The ordinary and kernel native-P3 fixtures came from separate empty
output directories.

| Local component | SHA-256 |
| --- | --- |
| Ordinary native-P3 fixture | `63fe247a8a29ccf0cb55f1e260f7d22f03bfa0e02089d953324c1c665cd597a0` |
| Kernel native-P3 fixture | `2379c94ffdddba781ec45aa9886346b64afe729caa5f4956acbf33ba5982132d` |
| Packaged kernel | `5c8f8cf50bce28839c1e3cfd1e03f7d348afc1c3beba073dc58add5bd08f0c30` |
| Packaged status | `907817bf3f5f0f33024b8e6e523f17b9cd776a45c549d0fbf5899461b5f9b134` |

## Consumer regression results

The following suites used the final fork
`07f22883c4acbdbbb406f720a0b7f479fbfb25fd` and the consumer source at
`11868df30b3ab47ab7f5c24b6848c43f089289f8`. The Host ran on ARM64 macOS
with Rust 1.99.1 and Cap'n Proto 1.5.0. Cargo used the checked-in lockfile.
The launcher loaded both rebuilt native-P3 variants.

| Command or selection | Passed | Observation |
| --- | ---: | --- |
| `make test-p3-fixture` | 6 | Native P3 transport ordering, backpressure, delayed flush, owner abort, structured failure, and filesystem policy. |
| `make test-guest-session-cancel` | 4 | Composed P3 guests cancel run, serve, and unpolled sessions. Extracted fields retain their owner. |
| `cargo test -p ww --lib launcher` | 50 | Distinct Stores, epoch suspension, sibling progress, six queued stream teardown schedules, entered native effects, materialized descriptors, and shared pins. One optional measurement remained ignored. |
| `cargo test -p cell --lib process_setup` | 6 | Queued setup closes before native entry. Abandoned results retain admission through disposal and rollback. Late failures reach the owner. |
| `cargo test -p cell --lib fs_intercept` | 59 | Idle descriptors retain generation backing through parent drop and eviction. Native handle duplication, table-full installation, queued rejection, and completed result disposal pass. |
| `cargo test -p ww-cache --lib --features test-support` | 81 | The #920 test holds both capacity pools after waiter drop. File publication and shared-pin tests cover independent consumer withdrawal. |
| `cargo test -p ww --test gate2b_cell_sessions` | 13 | Guest exit and trap join outbound sessions. Dropping a queued open withdraws the request. A claimed open retains its charge through late stream disposal. The sibling keeps its own stream. |

## Boot

Three `cargo test --locked -p ww --test pid0_e2e` cases ran the real Host
with a disposable offline Kubo repository and the rebuilt packaged guests.

- `local_targeted_kernel_mount_executes_selected_bytes` reached readiness,
  served the status route, and verified the selected kernel identity.
- `invalid_selected_kernel_fails_without_installed_or_embedded_fallback`
  rejected the invalid selected kernel.
- `rust_pid0_tty_input_resumes_guest_status_route_remains_live_and_eof_exits_zero`
  resumed the interactive kernel, served the status route, and exited with
  status zero on EOF.

## Host targets and release disposition

Rust 1.99.1 ran `cargo check -p ww --bin ww --locked --target <triple>`
for `x86_64-apple-darwin`,
`aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, and
`x86_64-unknown-linux-musl`. Each check used the matching Rust target
standard library. Linux checks cross-compiled native dependencies with Zig.
These lanes stopped before final linking and execution. The local
`aarch64-apple-darwin` lane built and executed the Host.

The checkout exercised local native effects and isolated loopback endpoints.
Daemon-internal cancellation, remote rollback, and a deadline for an entered
native syscall remain outside the #785 observations. The producer artifact
matrix and private R2 qualification remain with Havana under
[release gate #916](https://github.com/wetware/ww/issues/916).
