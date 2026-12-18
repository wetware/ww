# Live policy Cell proof

The [native harness](../../policy_cell.rs) runs a test PID0, an ordinary
Rust policy Cell and an ordinary delegate Cell. Clients call native
`Terminal.login` in process. Calls between Cells and the Host use the
existing P3 transport. A loopback server supplies read-only UnixFS blocks
and size metadata to `CidTree`. The test needs no Kubo daemon.

## Reproduce

From the repository root, use `capnp`, the pinned host Rust toolchain and
`nightly-2026-08-30` with `rust-src`. Set `WASI_SDK_PATH` to the extracted
WASI SDK 34.0 directory. Put `wasm-tools` 1.258.0 on `PATH` or set
`WASM_TOOLS` to its executable.

```sh
make policy-cell-probes
cargo test --locked -p wetware-authority
cargo test --locked --test policy_cell -- --include-ignored
```

The build validates three components under `target/policy-cell/`.
The integration command runs all seven cases. The policy-exit case
intentionally stops the policy with status 42. A passing test confirms
that login failed and PID0 stopped.

## Capability graph

Each arrow shows the capabilities supplied to the recipient.

```text
Host → test PID0     root Membrane, including private Registrar and Barrier
PID0 → policy        child Membrane with Stat, Service and pending-test Barrier
policy → PID0        AuthPolicy exported via system::serve and Process.bootstrap
PID0 → Host          AuthPolicy via Registrar.install, once per test generation
client → Terminal    Signer for the login challenge
policy → Terminal    session Membrane on success, paired with a validated UserId
Terminal → Alice     session → Stat and Service → Leaf.read and Leaf.write
Terminal → Bob       session → Service → Leaf.read
harness → delegate   Bob's session as the entire child Membrane
delegate → harness   Delegate.check → Bob's restricted Leaf
```

The root graft supplies peer metadata, Stat, Runtime, Authority, stream
and vat listeners and dialers, Finder and Announcer. The fixture supplies
no Host signer or HTTP capabilities. PID0 creates the shared Service and
retains the policy Process. The harness uses its own Runtime to spawn
the delegate and retains that Process. Neither ordinary Cell receives
Runtime, Authority, network or routing capabilities. Both receive peer
metadata on graft. The Barrier enters the policy only in the pending test.

PID0 loads `/bin/policy.wasm` from the fixture image. It passes public
fixture IDs, login keys and a test mode as arguments. The policy signals
readiness on stdout after its graft succeeds. PID0 registers the export
from that specific Process before returning from initialization. The
Host waits for committed PID0 readiness. The registrar rejects reuse
and checks its issuing epoch. This registration protocol exists only
in [fixture.capnp](fixture.capnp).

Terminal sends only the verified public key to `AuthPolicy.authorize`.
The policy selects an identity and a live session. The Host checks the
[canonical ID](../../../doc/capabilities.md#portable-user-identity) and
applies recursive epoch checks. The login client receives no identity
assertion. The test observes the returned binding inside the trusted
callback. The public fixture data and the two user roles define no
production configuration format.

## What the proof checks

- Two keys resolve to Alice. A separate boot with the replacement key
  preserves Alice's ID and denies the removed key. Unknown credentials
  and malformed IDs produce no session.
- Bob observes Alice's writes. The policy omits Stat and wraps Service
  with `membrane_with_guarded_handoff`. The guard follows the Leaf returned
  by `Service.open`. Writes fail directly, inside the delegate and after the
  delegate returns the Leaf. Alice verifies the shared value stayed intact.
- A barrier advances the epoch while authorization is pending. The old
  decision cannot commit. A separate test checks that an epoch change
  invalidates an issued session and direct and delegated references.
- Failed startup blocks readiness. Policy exit fails login. Native adapter
  tests cover missing fields, a disconnected service and a policy deadline.

This proof does not activate a stock policy, exercise the native CLI or
bind administrative ownership to Executors. A UserId alone grants no rights.
