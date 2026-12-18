# Authenticated remote Executor checkpoint

The harness boots independent Wetware Hosts in one native test process. Each
Host has its own identity, supervisor, swarm, Wasmtime engine, epoch and WASM
PID0. The Hosts share a disposable offline Kubo daemon for fixture files. Host A
serves an Executor for one fixed worker image throughout the test. The harness boots Host B
again with a different identity to test denial against the same publication.

This covers the first checkpoint of [wetware/ww#1058](https://github.com/wetware/ww/issues/1058)
under [wetware/ww#1057](https://github.com/wetware/ww/issues/1057). The harness
uses the explicit `SwarmCommand::Connect` pattern from the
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
         "--", "--ignored", "--nocapture"],
        env=dict(os.environ, IPFS_API_URL=kubo["IPFS_API"]),
        check=True,
    )
PY
```

The test prints `published`, `verified bytecodeCid <CID>; withLimits denied`
and `denied without session`. The Host test uses Cargo's development test profile.

## Call trace

1. Host A selects the test PID0 at `/boot/kernel.wasm`. PID0 calls
   `Runtime.load` for `/bin/worker.wasm` and locally starts the publisher Cell.
   The worker image is the Rust P3 Echo component.
2. The publisher Cell calls `Membrane.graft` and passes the worker
   `Executor` directly to `VatListener.serveAuthenticated`. The
   `remote-executor-checkpoint` protocol starts serving a fresh `Terminal`
   per connection. PID0 waits for the publisher to acknowledge registration.
3. The native harness connects Host B to Host A's explicit loopback multiaddr
   and PeerID. Host B PID0 starts the client Cell. The client calls
   `VatClient.dial` with Host A's configured PeerID and the protocol name.
4. The client calls `Terminal.login` with its scoped `Signer`. With the listed
   key, `Terminal` returns `Granted` and the delegated `Executor`. The client
   checks `Executor.bytecodeCid` against the CID computed from the local worker
   WASM bytes before either Host boots. It also checks that
   `Executor.withLimits` returns `PermissionDenied`.
5. A fresh Host B boot repeats the dial and login with an unlisted test key.
   The client requires `Denied` and an absent session.

## Provisioned authority

- **Test PID0 on each Host** receives that Host's root `Membrane`. Each PID0
  uses `Runtime.load` and local `Executor.spawn` to start its Cell. Host A
  PID0 supplies the allowed public key and retains the publisher's owning
  `Process`. Host B PID0 uses `Identity.signer` for the
  `ww-terminal-membrane` domain and supplies the expected status and CID.
- **Host A publisher Cell** receives the epoch-bound `VatListener` and
  the worker `Executor` in `Membrane.extras`. The local `Executor` can
  inspect, derive limits or spawn that one image. The publisher uses the
  listener to export the `Executor` under the one-method profile.
- **Host B client Cell** receives the epoch-bound `VatClient` and the scoped
  `Signer` in `Membrane.extras`. The grant allows the Cell to choose a peer
  and protocol. The fixture explicitly selects Host A and the test protocol.
  Host B keeps the signing key native. The ordinary Cells verify that their
  grafts omit `Runtime` and `Identity`.
- **Remote session** grants only `Executor.bytecodeCid` under the
  `inspect` method profile. `Runtime` stays in the process-local PID0 graft.
  The denied recipient receives no session.

The worker never runs. The test stops at authentication, bytecode identity and
method denial. `bytecodeCid` identifies the loaded WASM bytes.
