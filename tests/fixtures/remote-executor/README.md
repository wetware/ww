# Authenticated remote Executor and spawn checkpoints

The harness boots independent Wetware Hosts in one native test process. Each
Host has its own identity, supervisor, swarm, Wasmtime engine, epoch and WASM
PID0. The Hosts share a disposable offline Kubo daemon for fixture files. Host A
serves one image-bound Executor per test. The harness boots Host B with a fresh
identity for each login case against the same publication.

These tests cover checkpoints 1 and 2 of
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
        env=dict(os.environ, IPFS_API_URL=kubo["IPFS_API"]),
        check=True,
    )
PY
```

`authenticated_remote_executor` retains the Echo image, CID, method denial
and unlisted-identity checks from checkpoint 1. `authenticated_remote_spawn`
uses a dedicated Rust worker that writes the bytes `remote worker\x00\xff\n`
and exits with status 37. The Host tests use Cargo's development test profile.

## Call trace

1. Host A selects the test PID0 at `/boot/kernel.wasm`. PID0 calls
   `Runtime.load` for `/bin/worker.wasm` and locally starts the publisher Cell.
   Only Host A's PID0 loads the worker.
2. The publisher Cell obtains the worker `Executor` from its `Membrane` and
   passes it to `VatListener.serveAuthenticated`. The test protocol creates
   a fresh `Terminal` per connection. PID0 waits for the publisher to
   acknowledge registration.
3. The native harness connects Host B to Host A's explicit loopback multiaddr
   and PeerID. Host B PID0 starts the client Cell. The client calls
   `VatClient.dial` with Host A's PeerID and the test protocol.
4. The client calls `Terminal.login` with its scoped `Signer`. Listed
   identities receive `Granted` and the delegated `Executor`. Each listed
   client compares `Executor.bytecodeCid` with the CID computed from the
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

- **Test PID0 on each Host** receives that Host's root `Membrane`. Each PID0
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
- **Worker Cell** receives a client-supplied bootstrap `Membrane` that
  implements no methods. The worker uses WASI stdout and exit. It makes
  no calls on the bootstrap and receives no Wetware capabilities through it.

The Terminal applies one method allowlist recursively to the returned
`Executor`, `Process` and stdout stream. The `inspect` profile allows
`Executor.bytecodeCid` only. The `spawn` profile also allows
`Executor.spawn`, `Process.stdout`, `Process.wait` and `ByteStream.read`.
The test checks denial of `Executor.withLimits`, `Process.bootstrap` and
`ByteStream.close` on the corresponding references.

The `spawn` profile permits repeated spawns of the fixed image. The policy
filters method calls and leaves the existing `Executor.spawn` argument
contract in force. `Runtime` stays in the process-local PID0 graft.
`bytecodeCid` identifies the loaded WASM bytes.
