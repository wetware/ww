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
