# Checkpoint 5 · Subscription lifetime

**Proposed cancellation contract.** Successful cancellation closes the
registration before replying. No subsequent delivery can start for that
registration. A call issued before close might still run or finish in
the Cell. A caller that needs confirmation of closure must await
`cancel()`. Final release depends on the transport observing the last
reference. An acknowledgment covers the callback that returned, without
authorizing a retry or another delivery after close.

Run the suite from the repository root with the [P3 prerequisites](README.md).

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout
```

For per-scenario dispatch and discard counts, run the following command
after the default component build.

```sh
TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm" \
  cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml \
  --test fanout lifecycle -- --nocapture
```

## Experiment

A native publisher offers identical frames to two independently instantiated
[ordinary Rust Cells](src/lifecycle.rs). The healthy Cell retains the same
registration throughout. The other Cell receives a fresh guarded grant for
each case. After normal exit, a new Cell runs the abrupt disconnect case.
Each grant has its own revocation guard and epoch watch channel. An
independent [control capability](lifecycle.capnp) provides synchronization.
No control capability travels in a message.

The [fixture server](host/pressure/lifecycle.rs) uses independent FIFO queues,
best-effort delivery and drop-oldest. The first callback validates frame 0
and blocks on a control RPC. The publisher then offers frames 1–12.
Each blocked case reaches one outstanding 1,024-byte callback and eight
queued payloads totaling 8,192 bytes. Frames 1–4 have already been evicted.
The healthy subscriber acknowledges every publication before the next one.
Only the idle case skips this setup. Each case includes two publications
after closure. The independent subscriber acknowledges all 152 messages.

| Trigger | Observation checked by the harness |
| --- | --- |
| Explicit cancellation | Two successful calls reach the handle server and close once. |
| Final reference | Dropping one client clone permits delivery. Dropping the last releases the handle server and closes the registration while the Cell remains live. |
| Idle and blocked revocation | The issuer revokes the grant and signals close. The worker exits before either denial probe. Both subscribe and cancel report `TargetRevoked`. |
| Epoch retirement | Advancing the watched epoch alone interrupts the blocked worker. Both subsequent calls report `StaleEpoch`. |
| Callback failure | The worker observes the injected error and closes without retrying. |
| Late successful response | A test observer keeps the original response future alive across cancellation and worker exit. The real P3 response succeeds after release. The worker records no acknowledgment and sends no further callback. |
| Completion first | Frame 0 completes. Frame 5 enters the Cell before cancellation. Close discards the remaining seven frames. |
| Concurrent completion and cancellation | The harness releases the callback and requests cancellation without an intervening barrier. Only frame 0 or frames 0 and 5 may have been issued at close. |
| Normal Cell exit | The Cell returns without calling cancel. The harness observes zero exit status and handle release. |
| Abrupt disconnect | The harness requests `Process.kill()`, awaits nonzero status through `Process.wait()` and observes `Disconnected` on the outstanding RPC. |

## Ownership and limits

The subscription handle holds a weak reference to its registration.
Explicit cancellation and handle destruction use the same idempotent close
operation. Close removes the active registration, drops its queued buffers
and wakes the worker. The worker selects between closure, epoch change and
delivery. It also checks grant validity immediately before dispatch.
The existing `RevocationGuard` checks calls. The fixture issuer pairs
`revoke()` with the close signal because the guard alone cannot wake a
blocked worker. The epoch test advances a real `EpochGuard` receiver for
the grant. It does not replace PID0 or retire the entire test runtime.

The harness joins each worker and checks that the registration's weak
reference no longer upgrades. The active slot, queue ownership and
worker-owned in-flight payload bytes return to zero. The server records
the dispatch count at close and checks it again after later publications.
The handle server drops exactly once. A live Cell observes destruction
of its callback server through a one-shot channel. The harness waits for
the nested control RPC to settle and consumes any test-owned response
observer. It closes the healthy registration last and waits for Cell exit.

These checks cover fixture ownership and observable RPC outcomes. The
test observer deliberately extends one response lifetime in the late
completion and disconnect cases. Worker exit alone cannot establish
remote callback termination. The fixture does not measure allocator
capacity, RPC tables, Wasm memory reclamation or a disconnect detection
deadline. The harness joins the executor pool and shuts down its filesystem
owner. No production lifecycle hook has changed.
