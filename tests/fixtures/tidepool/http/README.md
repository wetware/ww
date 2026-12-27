# Installed Tidepool HTTP handler qualification

This fixture qualifies the Rust Tidepool WAGI Cell on an installed Wetware
Host through the existing `HttpListener.listen` contract. It uses an
operator-supplied test PID0 overlay and operator FHS mounts. It does **not**
implement or qualify stock application provisioning, change production PID0,
change runtime interfaces, change authorization policy, change route lifecycle
semantics, or change Glia.

The installed Host comes from the repository's ordinary local signed-install
boundary (`ww install` with an ephemeral test manifest). The fixture verifies
that the installed stock FHS bytes remain unchanged before and after the
overlay boots.

## Composition under test

```text
installed Host (unmodified stock binary and FHS)
  --http-listen 127.0.0.1:<port>
    |
    +-- /boot/kernel.wasm overlay: test PID0
    |     +-- /status: existing status Cell with narrow peerId+Stat Membrane
    |     +-- compositor Cell: explicit network.http.listener
    |            + pre-bound handler Executor (Membrane extra)
    |            + optional shadow Executor for replacement exercise
    |            + narrow peerId request Membrane
    |            + calls HttpListener.listen(prefix, Executor, Membrane)
    |
    +-- /bin/tidepool-compositor.wasm overlay: generic test compositor
    +-- /bin/tidepool.wasm overlay: Tidepool WAGI application fixture
    +-- /etc/tidepool-http.json overlay: test PID0 composition config
```

The compositor keeps its RPC session alive so the request `Membrane` it
exported remains available. The test PID0 retains the compositor `Process`.
The Tidepool-specific response selection, `Content-Type`, and diagnostic
`X-Tidepool-Path` / `X-Tidepool-Query` headers live only in the application
fixture. The canonical bodies are included directly from
`tests/fixtures/tidepool/`; the qualifier verifies `SHA256SUMS` before use.

## Build and run

Use the pinned P3 toolchain from `scripts/build_wasip3_component.sh`:

```sh
export WASI_SDK_PATH=/path/to/wasi-sdk-34.0
export WASM_TOOLS=/path/to/wasm-tools-1.258.0
make tidepool-http-probes
```

Then run the installed qualification with a built Host and staged FHS:

```sh
cargo build --locked --bin ww
python3 tests/test_tidepool_http.py \
  --binary target/debug/ww \
  --fhs target/fhs \
  --fixture-dir target/tidepool-http
```

The complete convenience target is:

```sh
make tidepool-http-qualify
```

`--report PATH` writes the request matrix, hashes, status observations, and
copies the two Host logs beside the report. The qualifier needs the repository
`tests` helpers (`kubo_fixture.py`, `release_auth_fixture.py`) and a local
`ipfs` executable for the disposable offline Kubo daemon.

## Checks

The qualifier observes:

- all five canonical bodies, status codes, and
  `Content-Type: text/html; charset=utf-8`;
- exact `PATH_INFO` and separate `QUERY_STRING` through the test-only response
  headers, including an empty query and queries containing path-like text;
- two repeated rounds of all five requests, including fresh WAGI Cells per
  request;
- `/status` preservation and longest-prefix precedence over `/`;
- same-prefix replacement: the status Executor is registered at `/` as a
  shadow route, then replaced by the pre-bound Tidepool handler Executor;
  `/` serves Tidepool while `/status` remains the existing status service;
- A stock reboot of the same installed Host without overlay mounts returns 404
  for the five experimental paths while `/status` remains 200 with the same
  `peer_id`.

## Observed route semantics and limits

The fixture characterizes only what it exercises on the current Host:

- A later registration for the same normalized prefix replaces the route entry.
  The final `/` response proves the handler registration displaced the earlier
  shadow registration.
- Routes remain available across repeated requests and fresh handler Cells
  while the Host generation is active. This fixture keeps the registering
  compositor alive; it does not measure compositor-process loss.
- A fresh stock boot has no experimental route because routes are process-local
  and lifetime-scoped to the Host generation/epoch.

This fixture does not test explicit route removal, revocation of an already
registered route, in-flight replacement cancellation, or Glia. Those remain
governed by the existing Host/runtime tests and tracking cards.
