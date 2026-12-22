# Concurrent reauthentication after policy replacement

Build the [policy Cell probes](README.md#reproduce). The
[recovery test](../../policy_cell/recovery.rs) uses one development Host
in the test process. It starts two consecutive `kernel::Generation` instances
with the same Host swarm, admission budget, readiness gate and epoch channel.
Each client owns an independent libp2p memory swarm. Recovery opens fresh
Terminal streams over existing Noise/Yamux connections. The fixture uses
disposable FHS images, test PID0 and a policy Cell. It requires no installed
identity, stock owner activation, Kubo daemon or live Stem.

## Run

Start with three clients. The default control opens streams serially and
submits all signed logins together. Run the native commit race separately
to exercise a late policy reply after replacement.

```sh
cargo test --locked -p ww --test policy_cell -- concurrent_reauthentication --ignored --nocapture
cargo test --locked -p wetware-authority --lib -- losing_attempts_cannot_activate_after_policy_returns
```

For resource measurements, run the debug test executable printed by Cargo
directly. The following macOS example extracts its path and runs one process
per schedule. Linux users can substitute GNU time with `-v`. Increase
`WW_TEST_CLIENTS` only after checking the previous results. Reserve one
connection for the pending login.

```sh
test_bin=$(cargo test --locked -p ww --test policy_cell --no-run --message-format=json |
  python3 -c 'import json,sys
for line in sys.stdin:
    item = json.loads(line)
    if item.get("executable") and item["target"]["name"] == "policy_cell":
        print(item["executable"])')
(
  for mode in staged sync demand bounded jitter; do
    WW_TEST_CLIENTS=3 WW_TEST_RECOVERY="$mode" RUST_LOG=libp2p_stream::shared=debug \
      /usr/bin/time -l "$test_bin" concurrent_reauthentication --ignored --nocapture || exit 1
  done
)
```

## Workload and checks

The baseline serially authenticates one client with fixture key 3 and
alternates keys 5 and 6 for the remaining clients. Each checks its session,
Stat presence, direct Leaf and a delegated Leaf across a separate two-party
RPC connection. Writers change and restore a value. Readers must receive
`PermissionDenied` on write.

Key 4 starts an additional login. The old policy writes a marker and holds
the authorization open. The harness advances the epoch and changes the
effective root on observing the marker. It checks readiness immediately.
Before stopping PID0 it requires every old graft and both Leaf reads to fail
and the pending login to return no session within two seconds. It checks old
references again after recovery. A disconnect can satisfy these failure checks.
The [in-process tests](../../policy_cell/acceptance.rs) check the typed
`StaleEpoch` failure. The [native race test](../../../crates/authority/src/terminal/tests/user/issuance.rs)
resumes a paused authorization after replacement and checks that the old
execution grants cannot activate.

The replacement removes key 3, narrows key 5 to read-only and gives key 6
Stat and write access. Independent serial probes require two explicit denials
for key 3 around successful logins for keys 5, 6 and 4. All grant checks use
new test operations. No failed application operation is replayed.

| Schedule | Action after replacement readiness |
| --- | --- |
| `staged` | Open streams serially, then log in concurrently. Require a decision for every client. |
| `sync` | Start all stream opens and logins together. |
| `demand` | Model one new request every 100 ms. Authenticate at first demand. |
| `bounded` | Allow two concurrent opens through login completion across the cohort. |
| `jitter` | Apply full jitter of 0–1500 ms. After a disconnect or `Overloaded`, allow one fresh login after 0–3000 ms. Use seeds 1113 and 2226. |

## Interpret results

`baseline_ms` includes connections and grant checks. `retired_us` measures
completion of the immediate rejection checks. `ready_ms` covers the interval
from epoch advance through those checks, PID0 replacement and observed
readiness (5 ms polling). The test records each attempt relative to readiness.
Start includes opening a stream except in the staged control. Peak counts
use rolling half-open windows of one second and 100 ms. Latency uses
nearest-rank percentiles of successful login completion times since readiness,
including scheduled delays. Add `ready_ms` for time since invalidation.
Read latency alongside the number of grants. Disconnected clients have no
successful latency. CPU and maximum RSS cover the entire process, including
both boots, all clients and verification.

A passing test checks authority and requires at least one successful
recovery. Outside the staged control, inspect the counts for incomplete
recovery. `Denied` is a policy decision. `Overloaded` indicates proof
capacity exhaustion. Timeouts combine Terminal and client deadlines.
Disconnects have no typed decision. Compare them with the full-channel
debug event in [libp2p-stream](../../../vendor/libp2p-stream/src/shared.rs)
and Host admission events before attributing a cause.

The [listener](../../../crates/rpc/src/user_terminal.rs) shares a default
limit of 64 live VAT connections and uses a 10 s login deadline. The
[Terminal](../../../crates/authority/src/terminal.rs) limits concurrent
proofs to two per Terminal and 64 per process. Proof and policy each have
a 5 s timeout. The harness prints the configured connection limit and login
deadline. The client deadline adds one second to the login deadline.

The harness supplies the readiness signal and coordinates the bounded
schedule. Independent clients may lack both facilities. Hosts following
the same Stem can retire sessions together. Fixed retry intervals or
identical jitter seeds across clients can synchronize subsequent bursts.
The fixed seeds here reproduce the workload. These tests do not establish
a production retry policy or a capacity limit for other transports.

## Qualification findings at `28307d43`

Synchronized opens lost 45 of 48 streams before Terminal admission.
The Host logged 45 full-channel drops. Opening streams serially and then
submitting all logins together returned 47 grants and one policy denial.
[Client recovery qualification](https://github.com/wetware/ww/issues/1113)
remains open. Runtime stream admission requires separate work.

### Memory transport

The debug test ran on an Apple M5 Max with 18 logical CPUs, 128 GiB RAM,
macOS 27.2.1 and Rust 1.99.1. Each of the five schedules ran at 3, 12 and
48 clients. All 15 trials passed the authority checks. The table shows one
48-client run per schedule. Peak counts include retries. The latency column
includes only successful logins. CPU sums user and system time. Peak RSS
includes both generations, compilation and the clients.

| Schedule | Peak attempts in 1 s | Grants | Denied | Disconnected | p95 (ms) | CPU (s) | Peak RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Synchronized | 48 | 3 | 0 | 45 | 17.5 | 23.48 | 176.0 |
| On demand | 11 | 47 | 1 | 0 | 4406.4 | 23.96 | 175.6 |
| Bounded | 48 | 46 | 1 | 1 | 66.8 | 22.87 | 172.3 |
| Jittered | 39 | 47 | 1 | 2 | 1399.6 | 23.37 | 176.4 |
| Staged control | 48 | 47 | 1 | 0 | 66.3 | 23.40 | 177.1 |

The jittered run made 50 attempts. No run returned `Overloaded` or timed
out. At 48 clients the immediate rejection checks took 9.46–9.89 ms.
Replacement readiness took 683–739 ms from epoch advance. Independent
controls confirmed denial of the removed key even when its timed attempt
disconnected.

### Where admission failed

The [connection handler](../../../vendor/libp2p-stream/src/handler.rs)
hands each negotiated inbound stream to a [registry](../../../vendor/libp2p-stream/src/shared.rs)
shared across peers. Each registered protocol has one sender on a
`futures::channel::mpsc::channel(0)`. In `futures-channel 0.3.32` the
effective capacity is the buffer size plus one slot per sender. The first
stream occupies the only slot until the listener dequeues it. Waking the
listener does not immediately run it. A full `try_send` drops the next
stream, as the [vendored contract](../../../vendor/libp2p-stream/README.md#resource-management)
describes. The caller can finish negotiation and then lose the RPC connection.

Three memory reruns each lost 45 streams. A separate instrumented replay
recorded batches of 7, 30 and 11 arrivals between dequeues. One stream
per batch entered the queue. The rest accounted for 6, 29 and 10 drops.
The exact batch sizes depend on scheduling.

### Authenticated TCP loopback

The commands above run only the memory fixture. The TCP experiments
used disposable copies of the checkpoint. Each trial started
[SwarmService](../../../src/services.rs) on its
own multithread runtime, bound [Net](../../../src/host.rs) to
`/ip4/127.0.0.1/tcp/0` and supplied no Kubo peers. Each client used the
[CLI transport](../../../src/cli/client_transport.rs) with a fresh transport
identity, pinned Host PeerId, Noise and Yamux. The fixture supplied signed
Terminal logins directly. The tests retained test PID0 and the two FHS roots.

| Synchronized workload | Dial failures per trial | Stream disconnects per trial |
| --- | --- | --- |
| 48 existing connections, clients and Terminal on one executor | 0, 0, 0 | 45, 43, 45 |
| 48 existing connections, separate client runtime | 0, 0, 0 | 14, 9, 15 |
| 12 new connections, separate client runtime | 0 | 2 |
| 48 new connections, separate client runtime | 32 | 3 |

The existing-connection trials retained all authenticated TCP connections
across retirement. The new-connection trials drained the old peers first.
Two diagnostic repeats with 48 new connections each recorded 32
`connection_limits::Exceeded` events for the Host limit of **16 pending
incoming connections**. Of the 16 remaining connections, two streams
disconnected in one run and one in the other. The separate limit of 64
established inbound connections did not explain the original losses.

Bounding the entire sequence from fresh dial through login to two concurrent
clients returned 47 grants and one denial in three trials. Successful p95
latency was 157–162 ms including dial. This schedule requires coordination
across the cohort. Independent clients can still synchronize.

### Isolation and limits of the evidence

[Raw streams](../../../crates/rpc/src/stream_listener.rs), [both VAT modes](../../../crates/rpc/src/vat_listener.rs)
and Terminal use separate queues in the same registry. In one TCP trial
a raw protocol acknowledged 9 of 48 concurrent opens. A sibling protocol
acknowledged a request during that burst in 2.0 ms and during Terminal
recovery in 13.4 ms. Its idle sample took 0.38 ms. These probes used
one-byte acknowledgements without spawning Cells. They demonstrate
progress in that trial without establishing a latency bound.

The [Host graft](../../../crates/rpc/src/graft.rs) supplies a separate raw
stream listener budget. Named VATs and Terminal share live VAT permits.
In a two-permit native experiment one command and one Terminal session
filled the budget. A new command connection disconnected. Both existing
sessions still completed grafts. A fresh command succeeded after Terminal
released its permit. Exhausting live permits can produce Host event 402.
Neither that rejection nor a full stream queue yields a typed login reply.

Changing the local Tokio event interval from 61 to 1 eliminated drops in
one memory trial. Shared-executor TCP still lost eight streams. A disposable
queue variant with 16 effective slots lost no streams in three separate
client runtime trials and lost 27 in one shared-executor TCP trial.
These are experimental settings. The trials did not qualify aggregate
buffering, stalled listeners, fair service under sustained load or queued
stream disposal across replacement.

Loss counts varied even with debug logging disabled. Three trials with
a separate client runtime lost 22, 15 and 25 streams. These local runs
do not establish production loss rates, default queue sizes, CLI process
behavior, stock owner behavior or recovery across Hosts following a live Stem.
