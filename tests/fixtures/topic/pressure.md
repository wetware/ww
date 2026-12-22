# Checkpoint 4 · Callback pressure across ordinary P3 Cells

**Ratified delivery semantics.** Use best-effort delivery, independent FIFO
queues and ordinary `consume(T) -> ()` with one outstanding call per subscriber.
Return success after the Cell handles the message. Do not retry automatically.
A successful response frees the worker to dispatch again. A publisher cannot
infer admission or delivery from a streaming publish. Neither response proves
durable processing.

For periodic announcements, prefer dropping the oldest **queued** message
when the next one would exceed a limit. This keeps more recent samples.
Drop-newest preserves the existing backlog and suits consumers that prefer
earlier events. Neither policy can recover a lost event or recall an RPC.
Keep the choice local to the configured Topic. The numerical limits below
are experimental.

## Reproduce

Use the [fixture prerequisites](README.md) and run from the repository root.

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-pressure
TOPIC_ACK_FIRST=1 make -f Makefile -f tests/fixtures/topic/probe.mk topic-pressure
```

Each command runs 26 trials. Lines beginning with `pressure ` contain a
header and one row per subscriber per trial. The lifecycle test also runs under this filter and emits no measurement rows.
The tests assert counts,
contents and order independently of elapsed time. The existing harness
timeout detects hangs. There are no sleeps or throughput thresholds.

The [recorded rows](checkpoint4.csv) come from checkpoint 4 at `99871a0e`.
The measurements below use three repetitions of the command pair on one
Apple M5 Max, macOS arm64, Rust 1.99.1, the unoptimized host test profile
and the release P3 component. The six runs alternate which mode runs first.
Timing results are medians of the six per-run statistics. They include
control traffic, scheduling and instrumentation. They describe this fixture
on one machine.

## Workload and accounting

The [harness](host/pressure.rs) spawns three independent [Rust Cells](src/pressure.rs)
once per run. Each trial installs new references through the test Membrane.
The publisher gets the original streaming `Publisher`. Both subscribers use
`Frame` with identical inputs. The [comparison schema](pressure.capnp) adds
an ordinary generic callback and matching subscriber. Control and telemetry
use separate references. Each callback verifies the sequence-dependent
bytes before reporting its sequence and length.

An initial run exported the subscriber and meter from the same `Rc<Lane>`.
The Cell could register but failed before the meter received its readiness
call. The generated dispatchers use the server pointer as their identity.
Giving the meter its own `Meter(Rc<Lane>)` server fixed the fixture without
changing transport or membrane code.

* Each subscriber holds one registration. Both Cells submit a duplicate and
  check for `Overloaded`. The harness waits for both handles and the publisher
  before starting the timer. It drains both queues and awaits explicit
  cancellation between trials.
* The native Topic accepts up to 129 publications in a fixed one-second
  window. A synthetic clock holds time constant while the Cell sends all
  129, then one more. The harness verifies rejection, advances one second
  and verifies rejection of 4,097 bytes. The native boundary test checks
  4,096 bytes and rate recovery at exactly one second. These are admission
  tests. Measured wall-clock throughput can exceed the synthetic rate.
* Each worker owns a queue of up to eight messages and 8,192 payload
  bytes and awaits one generated send future at a time. Both modes use
  the same queue and driver. A worker never waits for the other worker.
  The publisher never receives a per-subscriber result.

**Accepted** counts native Topic admissions before fan-out. **Dispatched**
counts callbacks sent after dequeue. **Consumed** counts reports received
from the Cell after validation. **Completed** counts successful send futures.
Only an ordinary callback response counts as **acknowledged**. A dash in
the streaming column means the caller has no per-message acknowledgment.
The separate streaming report serves only as a test observation and batch
barrier. It supplies no credit to a worker.

Latency runs from native admission to receipt of the consumption report on
the same monotonic clock. It includes the reporting trip. Percentiles use
nearest rank over delivered messages. Throughput divides the subscriber's
consumption count by the interval from batch start through both workers'
final completions and reports. The interval excludes setup, limit probes
and cancellation. `healthy_us` records the first lane's drain barrier.

## Results

**Paced.** The publisher sends one message, then 16 batches of eight
1,024-byte messages. Each batch waits for both lanes to drain. Both
subscribers consumed all 129 in order. Rates are per subscriber. Latency
uses lane 0.

| Callback | Messages/s | Run range | p50 ms | p95 ms |
| --- | ---: | ---: | ---: | ---: |
| Streaming | 4,015 | 3,850–4,210 | 1.00 | 1.43 |
| Ordinary | 2,879 | 2,614–2,936 | 1.40 | 2.34 |

**Held.** The second Cell blocks inside its first callback. After the
harness observes entry, it paces subsequent batches by the healthy lane
alone. A batch fits one empty queue. The healthy Cell consumed all 129
before release in every trial. With 1,024 bytes and drop-oldest, the
healthy lane drained in 19.61 ms for streaming and 26.44 ms for ordinary.

The table describes the held lane. At release it had consumed zero.
The first two count columns are snapshots immediately before release.
The final two count columns cover the whole trial. Both policies produced
the same counts across all six runs.

| Callback | Bytes/message | Dispatched | Completed | Peak queued bytes | Peak queued + unobserved bytes | Consumed after release | Dropped |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Streaming | 256 | 129 | 129 | 2,048 | 33,024 | 129 | 0 |
| Ordinary | 256 | 1 | 0 | 2,048 | 2,304 | 9 | 120 |
| Streaming | 1,024 | 58 | 57 | 8,192 | 67,584 | 66 | 63 |
| Ordinary | 1,024 | 1 | 0 | 8,192 | 9,216 | 9 | 120 |
| Streaming | 4,096 | 17 | 16 | 8,192 | 77,824 | 19 | 110 |
| Ordinary | 4,096 | 1 | 0 | 8,192 | 12,288 | 3 | 126 |

Every delivered ordinary callback received an acknowledgment. At 1,024
bytes, drop-newest delivered sequences 0–8 with ordinary callbacks.
Drop-oldest delivered 0 and 121–128. Median latency among survivors fell
from 26.75 ms to 2.29 ms. Streaming had already dispatched 0–57. Its
two policies retained 58–65 and 121–128 respectively. Median latency
changed from 16.39 ms to 16.32 ms. Neither policy reordered survivors.

**Burst.** The publisher fills both queues before the harness polls
either worker. Both modes retained eight of 129 messages at 256 and
1,024 bytes, losing 121. At 4,096 bytes the byte limit retained two and
discarded 127. Drop-newest kept the first messages and drop-oldest kept
the last. The harness checks every surviving sequence on both lanes.

## What the bounds establish

`queue_bytes` counts bytes owned by queued payload slices. `pending` and
`pending_bytes` count dispatched messages and payload bytes until the
corresponding observation arrives. `retained_bytes` measures the peak
simultaneous sum of queued and pending payload bytes. This is logical
payload accounting. It excludes trace metadata, RPC framing, extra copies,
allocator overhead and Wasm memory. It cannot establish a process memory
ceiling. The payload check occurs after the publisher's RPC arrives.

Both modes peaked at one unfinished send future per worker. Only the
ordinary worker also limited unacknowledged calls to one. For example,
the streaming worker sent 17 × 4,096 bytes before the first consumption.
The pinned [flow controller](https://github.com/wetware/capnproto-rust/blob/25261268e254b2d45283233e7feebe79389a1509/capnp-rpc/src/flow_control.rs)
sends before testing credit. Its default 65,536-byte window allows extra
space for the largest message. The observed plateau is consistent with
transport flow control. It does not enforce the Topic's byte or operation
budget across P3. The 256-byte run ended before exhausting that credit.

Reconsider streaming if a credit mechanism can enforce the same outstanding
operation and byte limits across P3 while retaining the throughput advantage.
This experiment assumes cooperating Cells. A Cell can acknowledge early.
See [checkpoint 5](lifecycle.md) for cancellation, Cell exit, epoch
retirement and cleanup after transport failure.
