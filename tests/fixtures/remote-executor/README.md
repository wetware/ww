# Authenticated remote Executor checkpoints

The harness normally boots independent Wetware Hosts in one native test
process. Each Host has its own identity, supervisor, swarm, Wasmtime engine,
epoch and WASM PID0. The Hosts share a disposable offline Kubo daemon for
fixture files. Host A serves one image-bound Executor per test. The harness
boots Host B with the configured identity for each login case.

These tests cover the first four checkpoints of
[wetware/ww#1058](https://github.com/wetware/ww/issues/1058) under
[wetware/ww#1057](https://github.com/wetware/ww/issues/1057).
The harness uses the explicit `SwarmCommand::Connect` pattern from the
[Chess authority proof](../../../examples/chess/proof/authority_proof.rs)
and the verified kernel generation pattern from the
[Gate 2B integration test](../../gate2b_cell_sessions.rs).

## Reproduce

From the repository root, use `capnp`, Kubo (`ipfs`), Python 3 and the pinned
P3 build tools. Set `WASI_SDK_PATH` to WASI SDK 34.0 and put `wasm-tools` 1.258.0
on `PATH` or set `WASM_TOOLS` to its executable. The build helper uses
`nightly-2026-08-30` with `rust-src`.

```sh
make remote-executor-probes
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=tests python3 - <<'PY'
import os
import subprocess
from kubo_fixture import isolated_kubo

with isolated_kubo() as kubo:
    subprocess.run(
        ["cargo", "test", "--locked", "--test", "remote_executor",
         "--", "--ignored", "--nocapture", "--test-threads=1"],
        env=dict(os.environ, WW_TEST_REMOTE_EXECUTOR_KUBO_URL=kubo["IPFS_API"]),
        check=True,
    )
PY
```

`authenticated_remote_executor` retains the Echo image, CID, method denial
and unlisted-identity checks from checkpoint 1. `authenticated_remote_spawn`
uses a dedicated Rust worker that writes the bytes `remote worker\x00\xff\n`
and exits with status 37. `authenticated_remote_callback` uses a separate Rust
worker for the delegated sink and withheld-sink cases. The Host tests use
Cargo's development test profile. `lifetimes::distributed_process_ownership`
uses a worker controlled by stdin. It runs the three graceful cases both in
process and with Host B in a separate process. A fresh Host B subprocess
exercises abrupt disconnection. The command above provisions the
disposable daemon and passes its API through the fixture-specific variable.

## Call trace

1. Host A selects the test PID0 at `/boot/kernel.wasm`. PID0 calls
   `Runtime.load` for `/bin/worker.wasm` and locally starts the publisher Cell.
   Only Host A's PID0 loads the worker.
2. The publisher Cell obtains the worker `Executor` from its `Membrane` and
   passes it to `VatListener.serveAuthenticated`. The R3 test protocol `remote-executor-checkpoint-r3` creates
   a fresh `Terminal` per connection. PID0 waits for the publisher to
   acknowledge registration.
3. The native harness connects Host B to Host A's explicit loopback multiaddr
   and PeerID. Host B PID0 starts the client Cell. The client calls
   `VatClient.dial` with Host A's PeerID and the test protocol.
4. The client calls `Terminal.login` with its scoped `Signer`. Listed
   identities receive `Granted` and the delegated `Executor`. Each listed
   client compares `Executor.executableCid` with the CID computed from the
   local worker WASM bytes before either Host boots. Both listed clients
   require `PermissionDenied` from `Executor.withLimits`.
5. The `inspect` client submits the same `Executor.spawn` request as the
   `spawn` client and requires `PermissionDenied`. The `spawn` client
   retains the returned owning `Process`, reads `Process.stdout` through
   `ByteStream.read` until EOF, and verifies every byte. The client then
   checks `Process.wait` returns 37.
6. A fresh Host B boot repeats the dial and login with an unlisted test key.
   The client requires `Denied` and an absent session.

The spawn test also observes the launcher's existing Cell spans during each
Host B boot. The inspect and unlisted cases each produce one span for Host B's
ordinary client. The spawn case produces one additional span. Host A alone
loads the worker, and Host B verifies the stdout and exit status from the
returned remote `Process`.

## Provisioned authority

- **Test PID0 on each Host** receives that Host's root `Membrane`. The harness
  mounts the test PID0 and writes `/etc/remote-executor.json` in each fixture
  root. The file selects a role and supplies the public keys or client
  parameters for that role. Each PID0
  uses `Runtime.load` and local `Executor.spawn` to start its Cell. Host A
  PID0 supplies the allowed public keys and retains the publisher's owning
  `Process`. Host B PID0 uses `Identity.signer` for the
  `ww-terminal-membrane` domain and supplies the expected case and CID.
- **Host A publisher Cell** receives the epoch-bound `VatListener` and
  the worker `Executor` in `Membrane.extras`. The local `Executor` can
  inspect, derive limits or spawn that one image. The publisher exports
  the `Executor` under the recipient policy.
- **Host B client Cell** receives the epoch-bound `VatClient` and the scoped
  `Signer` in `Membrane.extras`. The grant allows the Cell to choose a peer
  and protocol. The fixture selects Host A and the test protocol. The signing
  key stays native. Both ordinary probes check that their grafts omit
  `Runtime` and `Identity`.
- **Spawn and lifetime workers** receive a client-supplied bootstrap
  `Membrane` that implements no methods. These workers use WASI stdio and
  receive no Wetware capabilities through the bootstrap. The callback worker
  uses the separate grant described below.

The Terminal applies one method allowlist recursively to the returned
`Executor`, `Process` and stdout stream. The `inspect` profile allows
`Executor.executableCid` only. The `spawn` profile also allows
`Executor.spawn`, `Process.stdout`, `Process.wait` and `ByteStream.read`.
The test checks denial of `Executor.withLimits`, `Process.bootstrap` and
`ByteStream.close` on the corresponding references.

The `spawn` profile permits repeated spawns of the fixed image. The policy
filters method calls and leaves the existing `Executor.spawn` argument
contract in force. `Runtime` stays in the process-local PID0 graft.
`executableCid` identifies the loaded WASM bytes.

## Reverse delegation

The callback test uses the same `inspect` and `spawn` profiles. The native
harness gives Host B PID0 a random 16-byte run prefix. The ordinary client
appends a distinct job byte for each of its two spawns. The token tags the
submission. The capability reference gives the worker permission to submit.

1. Host B's client logs in once and creates a local `ResultSink` server. It
   wraps the bootstrap in a guarded method profile that permits
   `Membrane.graft` and recursively permits `ResultSink.submit` on the
   returned sink.
2. The client passes its `Membrane` in `Executor.spawn`. Cap'n Proto
   exports the reference on the existing authenticated vat. Host A's
   launcher forwards that reference as the worker's bootstrap over the
   process-local P3 transport.
3. The worker calls `Membrane.graft` back through that bootstrap. The reply
   carries the restricted sink as `Membrane.extras["result-sink"]`. The
   worker expects `PermissionDenied` from `ResultSink.unrelated`, sums the
   integers 1 through 12, then calls `ResultSink.submit(token, 78)`. Host B
   accepts one submission with the expected token and value.
4. Host B retains the owning `Process` through stdout EOF and
   `Process.wait`. It verifies `callback result=78\n` and exit 37.
5. On the same connection, Host B spawns the same worker with a new token
   and a `Membrane` whose extras omit the sink. The worker reports
   `callback capability absent\n` and exits 38. Host B verifies both and
   checks that the submission count stays at one.

The policies apply in two directions. Host A's Terminal wraps its exported
`Executor` and recursively wraps the returned `Process` and `ByteStream`.
Host B supplies the bootstrap as a foreign capability parameter. The Terminal
passes foreign parameters through with their existing authority. Host B's
separate reverse profile governs both `graft` and the returned sink. The
Terminal profile needs neither `Membrane.graft` nor `ResultSink.submit`.

The worker's graft contains the supplied peer metadata and, for the first job
only, the scoped sink. The worker checks that the graft omits all typed
platform capabilities. Callback calls and replies use the authenticated vat
that carried `spawn`. The worker receives no listener, dialer, discovery or
registry authority. PID0 retains `Runtime` on each Host.

## Distributed Process ownership

The lifetime worker prints `started\n`, then blocks on stdin. It replies
`alive\n` to `?` and exits with status 0 on `!`. The lifetime publication
adds `Process.stdin` and `ByteStream.write` to the fixture's spawn profile
for this protocol. The worker uses WASI stdio with the empty bootstrap from
checkpoint 2.

| Case | Host B | Independent Host A observer |
|---|---|---|
| Retained | Retains `Process` across `alive\n`, then sends `!` and waits for exit 0. | Observes cleanup with status 0 before the vat closes. |
| Shared | Clones the owning reference, drops the first copy, and verifies `alive\n` using the survivor. Drops both streams and the final owner. A dispatched `Process.wait` returns 137. | Observes the termination request and cleanup with status 137 while the vat remains open. |
| Stream only | Drops the sole `Process` owner and keeps only stdout for this worker. Reads EOF without an outstanding `Process.wait`. | Observes the termination request before the vat closes and cleanup with status 137. |
| Abrupt disconnect | Reports that it has read `started\n`, drops stdout, and parks with `Process` live and no outstanding worker request. The harness kills Host B's subprocess. | Observes authenticated RPC driver closure, a termination request, and cleanup with status 137. |

The observer uses existing tracing spans on Host A. It associates each worker
with the authenticated server RPC driver that dispatched `Executor.spawn`.
It holds no `Process` or stream references. It checks the termination request
consumed by the backend separately from the launcher's `CellExited` event
after teardown and rejects cleanup failures. During the abrupt run, Host A
observed the termination request, then driver closure, then cleanup. Driver
closure marks RPC terminalization. Initial loss detection can precede that
observation.

The clients take the resolved capability out of each spawn response before
running a case. Request and response temporaries drop before owner release.
No spawn pipeline survives the handoff. In the shared case, B sends
`Process.wait` before a stream round trip on the same connection and drops
the final owner after the round trip. The dispatched wait then returns 137.
This tests that wait sequence only. Other outstanding requests, responses
and pipelines can retain owning references. EOF in the stream-only case
establishes writer closure. Host A supplies separate evidence of backend
cleanup.

The shared case tests two references to one import on one vat. The abrupt case
tests peer process loss with a single remote owner. Silent partitions and
ownership distributed across independent remote vats remain outside this
two-Host evidence.
An Anchor that must keep a Cell alive after its submitter disconnects needs
to hold its own owning `Process` reference independently of the submitter's
vat. A derived stream, an exit observation or instance metadata carries no
ownership.

## Package-bound supervisor provisioning

The [application launch contract](../../../doc/application-launch.md) describes
the approved stock design. This fixture uses test PID0.

The `package_bound_supervisor` test covers checkpoint 1 of
[wetware/ww#1059](https://github.com/wetware/ww/issues/1059).
Select that test by adding `package_bound_supervisor` before `--` in the
Cargo command above. The native harness imports two UnixFS packages into
the disposable Kubo daemon and boots a single Host. The packages contain
identical `main.wasm` bytes and different sibling workers. The harness
checks distinct root and worker CIDs and a shared executable file CID.

Test PID0 is the trusted launching parent. It compares the requested
recipient, immutable package root CID and entry point with the provisioned
tuple for package A before it constructs the supervisor's `Membrane`.
The harness supplies the recipient for the test. The test does not perform
recipient authentication. The root CID identifies the package tree.
The UnixFS file CID identifies its executable file object.
`Executor.executableCid` identifies the loaded bytes as a CIDv1/raw/BLAKE3-256
value. Matching executable bytes across roots does not authorize package B.

For package A, test PID0 supplies the checked package root as configuration
and explicitly grants `Runtime`. The ordinary Rust supervisor reads the
sibling via WASI at `/ipfs/<root>/worker.wasm`, calls `Runtime.load` and
spawns through the returned `Executor`. The supervisor retains the owning
`Process` through stdout EOF and `Process.wait`. It checks the exact
bytes `remote worker\x00\xff\n` and exit status 37. The test also
rejects package B before grant construction and exercises the supervisor
with `Runtime` withheld. That supervisor still reads the sibling and reports
the absent grant before calling `Runtime.load`. The harness observes exactly
three launches across the cases, two supervisors and one worker.

The checked tuple controls launch grant selection. The shared pinset cache
can still serve other available content by known CID. A path or package CID
carries no launch permission. `Runtime.load` accepts compatible component
bytes and immutable content through provisioned retrieval facilities. An image-bound
`Executor` permits spawns of one loaded component. Checkpoint 2 exercises service authority and delegation to a stand-in.

## Supervisor authority delegation

`package_supervisor_delegation` covers checkpoint 2 of
[wetware/ww#1059](https://github.com/wetware/ww/issues/1059).
It uses the same package grant selection as checkpoint 1. Package A now
contains the callback worker as `worker.wasm`. The harness computes the
expected worker bytecode CID from that artifact before booting the Host.

| Parent | Child | Bootstrap built by the parent | Process owner |
| --- | --- | --- | --- |
| Test PID0 | Supervisor | Peer ID, general `Runtime`, and a `ResultSink` restricted to `submit` | PID0 through supervisor stdout and wait |
| Supervisor | Anchor stand-in | Peer ID and the selected subset of the worker `Executor` and restricted `ResultSink` | Supervisor through stand-in stdout EOF and wait |
| Anchor stand-in | Worker | Peer ID and the restricted `ResultSink` when supplied | Stand-in through worker stdout EOF and wait |

The supervisor reads and loads the sibling worker, then starts a separate
ordinary Cell in the stand-in role of `main.wasm`. The stand-in verifies
`Executor.executableCid` before spawning. Both the stand-in and callback worker
check that their bootstrap omits `Runtime`. The worker requires
`PermissionDenied` from `ResultSink.unrelated`, then successfully calls
`ResultSink.submit` and exits with status 37. PID0 verifies exactly one
submission with the expected token and result 78.

The supervisor runs two additional stand-ins. With only the `Executor`,
the stand-in launches the worker, which reports the absent service and
exits with status 38. With only the service, the stand-in reports the
missing `Executor` and cannot spawn. The harness observes six launches
across the cases, one supervisor, three stand-ins and two workers.

Each holder can forward its capability references. The supervisor could
delegate its general `Runtime`. The fixture gives the stand-in only the
image-bound worker `Executor` for execution. The stand-in can forward that
`Executor` or spawn its image repeatedly. The worker receives only the
restricted service, and forwarding the service preserves the method policy
at PID0. Package grant selection governs supervisor admission. The known-CID
filesystem and general `Runtime.load` retain the scope described above.
