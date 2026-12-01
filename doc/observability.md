# Local Cell lifecycle investigation

This stack joins existing aggregate metrics, redacted Host JSON logs, and sampled
Cell traces from the qualified incident harness. It runs locally without cloud
services or production changes.
The [foundation audit](observability-foundation.md) identifies the landed
instrumentation and explains its limits.

## Components and boundaries

| Component | Pinned version | Input and purpose | Local endpoint |
| --- | --- | --- | --- |
| Prometheus | 3.5.0 | Scrapes the real admin `/metrics` every 2 seconds | `http://127.0.0.1:19090` |
| OpenTelemetry Collector | 0.136.0 | Accepts OTLP/HTTP; forwards bounded batches to Tempo | `http://127.0.0.1:14318/v1/traces` |
| Tempo | 2.9.0 | Stores sampled traces | `http://127.0.0.1:13200` |
| Loki | 3.5.5 | Stores JSON log records | `http://127.0.0.1:13100` |
| Alloy | 1.10.2 | Reads only `.context/observability/runtime.jsonl` | Internal only |
| Grafana | 12.2.0 | Provisions three data sources and one dashboard | `http://127.0.0.1:13000` |

```mermaid
flowchart LR
  C[Qualified Cell harness] -->|existing admin metrics| P[Prometheus]
  C -->|redacted JSON file| A[Alloy]
  A --> L[Loki]
  C -->|sampled OTLP HTTP| O[Collector]
  O --> T[Tempo]
  P --> G[Grafana]
  L --> G
  T --> G
```

Grafana runs with anonymous Viewer access and enables Explore through
`GF_USERS_VIEWERS_CAN_EDIT` for the pinned Grafana version. This setting also
permits temporary panel edits; provisioned dashboard changes cannot be saved.
All published ports bind to loopback.
The stack mounts no Docker socket and uses no cloud credentials.
This configuration is for a trusted local machine, not a shared deployment.
The runtime does not wait for stack readiness.

## Start and stop

Requirements: Docker with Compose, Python 3.11 or newer, the repository Rust prerequisites, and at
least 3 GiB available to the Docker VM in addition to Rust build memory.
The six service memory limits total 2,304 MiB. Image downloads require additional
disk space. The first Rust build is substantially larger than this stack.

Run from the repository root:

```sh
sh dev/observability/stack.sh config --quiet
sh dev/observability/stack.sh up -d
sh dev/observability/stack.sh ps
curl --fail http://127.0.0.1:19090/-/ready
curl --fail http://127.0.0.1:13200/ready
curl --fail http://127.0.0.1:13100/ready
curl --fail http://127.0.0.1:13000/api/health
```

Loki and Tempo can take about one minute to become ready. Inspect failures with
`sh dev/observability/stack.sh logs --tail=50`.

Open [the Cell lifecycle dashboard](http://127.0.0.1:13000/d/wetware-lifecycle).
The dashboard uses only existing lifecycle, executor, and fuel metric families,
plus the exporter drop counter. An empty panel means no matching samples were
scraped; it does not establish a zero value.

```sh
sh dev/observability/stack.sh down
```

All service data uses size-limited `tmpfs`. Stopping or recreating a container
discards that service's stored data. The runtime log and evidence files remain
under `.context/observability`; archive or remove those files separately.
Do not stop the stack before saving incident evidence.

## Runtime configuration

Trace export is disabled when `WW_OTLP_ENDPOINT` is absent. For a short local
investigation, set:

```sh
export WW_LOG_FORMAT=json
export RUST_LOG=ww=info,cell=info,cache=info,rpc=info
export WW_OTLP_ENDPOINT=http://127.0.0.1:14318/v1/traces
export WW_TRACE_SAMPLE_RATIO=1
export WW_TRACE_MAX_SPANS_PER_SECOND=100
```

`WW_TRACE_SAMPLE_RATIO=1` requests all eligible Cell roots for this small demo.
The enabled default is `0.01`. A ratio of `0` disables sampling. The shared
`RUST_LOG` filter must enable INFO Cell spans; terminal defaults use WARN.
Descendants
inherit their Cell root's decision. There is no network trace-context
propagation in this slice. The exporter generates `trace_id` and `span_id`;
the JSON formatter reads those identifiers from the same span context.

Only `scripts/observability-incident.py` must produce the
`.context/observability/runtime.jsonl` file ingested by this recipe. The harness
passes `tokio::io::sink()` for guest stdout and stderr. Its captured stderr
therefore contains Host formatter output without guest output.

Do not redirect a full `ww boot` process's stderr into this file. `src/kernel.rs`
passes the process stderr directly to PID0, outside the Host formatter's
redaction policy. A guest can emit arbitrary bytes, including valid JSON that
imitates a Host event. JSON parsing does not establish provenance or redact
those guest bytes. Full Host log ingestion remains a follow-up that requires
an isolated Host formatter sink.

Alloy adds only fixed `job` and `service_name` labels. Trace IDs, Cell IDs,
CIDs, peers, capabilities and event fields are not Loki index labels or
Prometheus labels.

The demo admin server must be reachable from the Prometheus container at
`host.docker.internal:19091`. The recipe uses host loopback on macOS.
On Linux, use an explicitly selected Docker bridge address if host loopback is
not reachable; do not expose the admin server on an untrusted interface.
Set `WW_OBSERVABILITY_ADMIN=<selected-bridge-IP>:19091` when running
`scripts/observability-incident.py --mode live`. The script preserves that
explicit address and otherwise binds `127.0.0.1:19091`. Keep port `19091` so
the provisioned scrape target and evidence verifier continue to match.

## Reproduce the cost comparison

The baseline helper creates a detached local worktree at audited master
`f7881b75`. It copies the current probe and replaces only the post-measurement
`telemetry_metrics()` helper with a no-op because master has no exporter
counters. The measured Cell workload is unchanged. Both builds use the debug
profile and the shared build lock. Build logs, source paths and the baseline
executable hash remain under `.context/observability`.

```sh
python3 scripts/observability-baseline.py
python3 scripts/observability-incident.py --mode cost \
  --baseline .context/observability/rebuilt-master-probe \
  --output .context/observability/cost-comparison --repetitions 3
```

Keep the local stack running for the enabled campaign. Each process measures
30 Cells after five warmups; campaign order reverses on alternating repetitions.
These small debug workloads do not establish production throughput or zero overhead.

## Investigate the incident

The deterministic workload instantiates a real WASI P3 component inside a
production executor Cell task. Its start function does not finish. The existing
five-second instantiation timeout records event code `300` and increments
`ww_wasmtime_instantiations_total{outcome="timeout"}`.

The harness deliberately withholds epoch publication to make the timeout
reproducible. The telemetry does not record that test setup. An operator can
conclude that instantiation timed out; the operator cannot conclude why epoch
progress stopped from this evidence alone.

Run the real incident and then verify the three backend responses:

```sh
python3 scripts/observability-incident.py --mode live
python3 scripts/observability-evidence.py
```

The script serializes the build and workload using
`/tmp/ww-fuel-coordination/build-benchmark.lock`. The harness keeps the admin
endpoint alive for ten seconds before and after execution. The evidence script
writes `evidence-chain.json`, `trace.json`, `loki.json`, and `prometheus.json`
under `.context/observability`.

1. Confirm both commands succeed. Inspect the saved evidence and runtime log.
2. Open the dashboard. **Instantiation failures since process start** must show
   a timeout count. The metric is aggregate and has no direct trace exemplar.
3. Inspect **Lifecycle incident logs**. The query is
   `{service_name="wetware"} | json | fields_event_code="300"`.
   Check the timestamp, contract fields, and the recorded `timeout_ms`.
4. Expand the matching record and select **Open trace** on `trace_id`.
   Grafana uses the actual ID from that JSON record to query Tempo.
5. Inspect the `cell` span and its timeout event. Check the recorded duration
   against the configured deadline. This slice has no separate instantiation
   child span. The metric and log establish an instantiation timeout; the Cell span
   duration contains that interval, without decomposing its internal work.
   A sampled trace can be incomplete if later spans were dropped.
6. Use Tempo's logs link to return to records with the same `trace_id`.

The metric-to-log step uses time and the classified outcome. It does not prove
which Cell contributed an aggregate sample in a concurrent workload. The
single-workload recipe makes that association inspectable without inventing a
metric correlation identifier. Logs-to-trace navigation uses exact IDs.

Executor `completed` means the factory future returned. It does not mean the
guest succeeded. The dashboard preserves that distinction. The fuel panel
shows aggregate decisions; it does not describe a live Store's remaining fuel.

## Retention, failure and resource limits

Prometheus retains at most 24 hours or its 128 MB retention target. Its `tmpfs`
has a 256 MiB hard capacity. Tempo and Loki each use a 256 MiB `tmpfs` and
24-hour retention. Grafana uses 64 MiB; Alloy uses 16 MiB. Retention is not a
promise that these capacities can hold a full day at arbitrary ingest volume.
At capacity a telemetry service can reject writes or terminate; Cell execution
must remain independent of those failures.

The collector limits managed memory to 96 MiB with a 16 MiB spike allowance.
It batches at most 64 spans, queues at most 16 requests, uses one sender, and
disables retries. Its export timeout is one second. The receiver rejects
requests larger than 1 MiB. Docker caps collector memory at 192 MiB.

Alloy sends at most 64 KiB per batch, waits at most one second per request,
and retries at most twice. Loki admits at most 16 streams and 16 KiB per line.
Docker caps Alloy memory at 192 MiB. The harness JSON log remains a regular
file: ingestion failure does not backpressure the harness through Alloy, but
the existing synchronous log write still depends on the local filesystem.
Keep investigations short and monitor or rotate this file.

Container diagnostics rotate after 5 MB with at most two files per service.
The runtime exporter admits at most 256 active spans, queues at most 256
completed spans, and caps each serialized span at 16 KiB. Each span retains at
most 16 events and eight links. Export batches contain at most 32 spans.
The exporter uses a one-second request timeout, no retries, and at most a
two-second shutdown wait. Its failure qualification does not establish production-scale throughput.
Use the [qualification report](measurements/observability.md) for measured
default-disabled costs, enabled
volume, failure results and remaining gaps.

To test collector loss while leaving the other backends available:

```sh
sh dev/observability/stack.sh stop collector
# Run the incident again; assert runtime result separately from delivery.
sh dev/observability/stack.sh start collector
```

Inspect runtime drop counters, `otelcol_exporter_send_failed_spans_total`,
`otelcol_receiver_refused_spans_total`, and Alloy's
`loki_write_dropped_entries_total` in Prometheus Explore. These counters describe
different loss points. No single counter proves end-to-end delivery.

## Configuration references

The pinned configurations follow the official
[Collector configuration model](https://opentelemetry.io/docs/collector/configuration/),
[Tempo local setup](https://grafana.com/docs/tempo/latest/docker-example/),
[Loki retention configuration](https://grafana.com/docs/loki/latest/operations/storage/retention/),
and [Alloy file ingestion](https://grafana.com/docs/alloy/latest/tutorials/send-logs-to-loki/).
Validate configuration against the pinned container binaries before changing
versions; current documentation can describe newer fields.

## Metrics collection contract

`GET /metrics` serves Prometheus text format 0.0.4. Cache metrics use the
process-wide Wasmtime engine factory:

| Family | Meaning |
| --- | --- |
| `ww_wasmtime_cache_state` | Three Boolean samples with `state` labels `enabled`, `disabled`, and `fallback`; exactly one is 1. State records cache initialization, not ongoing filesystem health. |
| `ww_wasmtime_cache_hits_total` | Successful loads from the persistent compilation cache. |
| `ww_wasmtime_cache_stores_total` | Successful stores to that cache, not lookup misses or compilation attempts. |
| `ww_wasmtime_component_compilations_total` | Calls to the canonical component compilation API, including cache hits and failed attempts. |

The counters cover canonical engines in this process and reset when the process
restarts. Scraping reads atomic counters without metric registry locks; it does
not compile components or scan the cache directory. The snapshot reads counters
separately and is not a transaction across concurrent compilations. Disabled and
fallback cache states legitimately report zero hits and stores. A later write
failure can leave the initialization state `enabled`;
[#609](https://github.com/wetware/ww/issues/609) owns reporting those failures.

### ExecutorPool outcomes

Three additional families use the Host's live ExecutorPool collector:

| Family | Type and meaning |
| --- | --- |
| `ww_executor_cell_slots` | Gauge: current admitted task slots, including queued requests and running executor futures, summed across workers. |
| `ww_executor_spawn_admissions_total` | Counter with `outcome="accepted"`, `"full"`, or `"closed"`: successful admission or rejection by the selected worker's bounded channel. |
| `ww_executor_cell_terminations_total` | Counter with `outcome="completed"`, `"cancelled"`, or `"panicked"`: one terminal outcome per admitted task slot. |

The Host creates the collector before starting its admin endpoint. Executor
samples start at zero before the pool exists. The same collector receives live
pool events. Counters accumulate for that Host instance, survive pool teardown,
and reset with a new Host instance. Occupancy returns to zero after all pool
workers join. A scrape reads separate atomics; concurrent operations can make
samples disagree temporarily. Scraping does not mutate collection state.

`completed` means the factory future returned `()`. The future can handle a guest
error internally, so this outcome does not establish guest success. `cancelled`
means an admitted request or future was dropped before completion, including
queued requests discarded during shutdown. `panicked` means the started task
unwound. These outcomes do not change guest cancellation or result delivery.
Only executor-admitted root tasks occupy these slots. Child Cells launched
locally through `OwnedChildLifecycle` do not submit a new pool admission.

Admission failure describes the selected worker's channel. A full channel does
not establish that every worker is full. Occupancy does not distinguish runnable
work, guest I/O waits, or one-shot epoch suspension. Separate
[worker liveness metrics](worker-liveness.md) detect missing event-loop progress
with a 250 ms heartbeat and five-second threshold. They identify workers with
bounded numeric labels and preserve the existing health/readiness contracts.

Metric slot guards track queue and task ownership independently of the scheduler's
existing `cell_counts`. Those counters can retain stale values after immediate
completion or discarded queued requests. This landing preserves worker assignment;
it does not use those counters as a public gauge.

### Endpoint bounds

The endpoint exports 78 fixed series. These include 35 Wasmtime samples, seven executor
samples, 18 fuel-decision samples, six settled-consumption samples, and two
worker-liveness policy samples, plus ten telemetry samples. The telemetry
samples use fixed labels to report sampling, export, and loss; see
[runtime configuration](#runtime-configuration). Each configured executor worker
adds five
lifecycle/stall samples and one age sample after its first confirmed progress.
Metric names and HELP text are static. Worker indices are bounded by the
configured worker count; other label values are fixed. The renderer accepts
no dynamic label or HELP text that requires escaping. Cell identifiers, task names,
RPC methods, paths, peer IDs, and CIDs do not become metric labels. Response size
is bounded by configured worker count and bounded numeric representations,
regardless of Cell churn.

### Producer contracts and qualification

- [Wasmtime lifecycle](measurements/wasmtime-lifecycle.md#metrics-contract)
  defines compilation and instantiation boundaries, buckets and snapshot limits.
  [Requalification](measurements/wasmtime-lifecycle-requalification.md) retains
  the later evidence separately from the historical failed campaign.
- [Executor measurements](measurements/executor-metrics.md) record collection
  cost and operation-to-HTTP evidence.
- [Applied fuel decisions](designs/fuel-scheduling.md#applied-decision-metrics)
  and [settled fuel](designs/fuel-scheduling.md#settled-fuel-consumption-metrics)
  define collector lifetimes, settlement boundaries, publication delays,
  and exclusions. Exact terminal charges include ordinary command returns
  with a single completed raw Wasm activation and a matching positive balance.
  A terminal lower bound stays outside the counter.
  Historical instrumentation campaigns measured earlier scheduler revisions.
  See their [decision](https://github.com/wetware/ww/blob/e4bfa2179f1de2fadd921b42661ee214d243f1b5/doc/measurements/fuel-decisions.md),
  [settlement](https://github.com/wetware/ww/blob/e4bfa2179f1de2fadd921b42661ee214d243f1b5/doc/measurements/fuel-settlement.md)
  and [inspection](https://github.com/wetware/ww/blob/e4bfa2179f1de2fadd921b42661ee214d243f1b5/doc/measurements/fuel-inspector.md) reports.
- [Worker liveness](worker-liveness.md) defines heartbeat collection and stall
  detection without adding instrumentation to Wasmtime Host returns.

### Unavailable measurements

Fuel quantum/distribution, RPC, ARC cache, and stream metrics have no production
collectors. The
endpoint omits their samples and HELP/TYPE declarations, and the runtime contains
no placeholder registries for these metrics. Their absence means unavailable
measurements, not zero activity. Producer-specific work owns future collection:

- [#260](https://github.com/wetware/ww/issues/260): live `PinsetCache` hits,
  misses, evictions, cached weight, and entry count.
- [#752](https://github.com/wetware/ww/issues/752): aggregate fuel distributions
  and latency. Trusted native callers can inspect one Store's ledgers, desired
  quantum, grant and physical fuel through the [fuel inspector](designs/fuel-inspector.md).
- [#754](https://github.com/wetware/ww/issues/754): RPC durations and outcomes,
  stream activity, and other protocol/host metrics with bounded labels.

Those implementations must establish producer semantics, counter lifetimes,
label bounds, and operation-to-HTTP coverage before exposing new families.

## Inspect one executor child

Enable the local operator socket when configuring the Host. Once a symptom
appears, use the numeric `cell_id` from the ordinary executor child's log
span. Each connection writes one positive decimal ID followed by a newline.
The Host replies with one newline-terminated JSON object. A later connection
can inspect the same child or select a different live child. IDs are local to
one Host process. PID0 uses a different lifecycle.

```sh
dir=$(mktemp -d)
ww boot --cell-diagnostic-socket "$dir/cell.sock"
# In another terminal, substitute the same directory and the observed child ID.
python3 - "$dir/cell.sock" 42 <<'PYTHON'
import json, socket, sys
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(2)
    client.connect(sys.argv[1])
    client.sendall((sys.argv[2] + "\n").encode("ascii"))
    with client.makefile("rb") as stream:
        print(json.dumps(json.loads(stream.readline(32769)), indent=2))
PYTHON
```

Use a private directory owned by the Host user in a location other users
cannot replace. The Host checks peer credentials before reading the ID.
Processes with the Host's effective UID share inspection authority. An existing
socket path causes startup to fail. After an abnormal Host exit, use a new
private directory. The regular admin HTTP endpoint, guest Membrane and Host
logger retain their existing access and redaction rules.

**Why hasn't the Cell terminated?** Read `lifecycle.guest` and
`lifecycle.process_cleanup` separately. During a killed guest's directory
build, `StoreDropped(137)` can coexist with process cleanup `Running`.
The filesystem root can show one outstanding ownership receipt while a
directory build reports waiter `Dropped`, backend `Running`, and receipt
`Outstanding`. A receipt counts owned work. Only a directory-build record
identifies a particular backend operation. After rollback, the receipt can
be `Released` while root cleanup is still `Running`. Once filesystem
completion, outbound effects and auxiliary tasks certify cleanup, the process
publisher can report `Cleaned(137)`. A subsequent read can observe
`Cleaned` after the filesystem snapshot source has disappeared.

**Why isn't the Cell running?** Read `fuel.state`, the current authority
ledgers, and the last *observed* grant and settlement when available.
A Store parked at `epoch_wait` can answer a late request before the next
epoch. Reading leaves the epoch allowance at zero. Only a new epoch can
open another allowance. A Store that consumes its remaining lifetime authority
reports `exhausted`; a later epoch cannot renew that authority. The installed
physical balance includes a yield reserve, which adds no logical authority.

The Store accepts enrollment at a safe fuel boundary. A request can report
pending until the Store reaches one. An unselected Store records no diagnostic
grant or settlement history. A late reader cannot reconstruct a retired
grant from the desired quantum, remaining physical fuel or aggregate counters.
An exhausted Store that had already stopped before selection cannot supply
a retrospective exhaustion receipt.

**Capture boundaries and limits.** The Store answers first, at a supported
fuel boundary or an epoch wait. An exhaustion record can survive Store
destruction. Its age increases on later reads. The Host epoch publication
is independent of the Store's opened epoch. The launcher then reads the
filesystem root, guest drop witness and process cleanup publisher separately.
Transitions can occur between reads. Capture ages refer to the producer's
observation, before transport. Missing values and unavailable sources convey
no zero balance or completed work. Filesystem reads can report contention.
Only directory builds have individual records, with at most eight per root.
Check `omitted_directory_builds` for overflow.

The Host indexes up to 4,096 live executor children while the socket is enabled.
Selection searches the bounded index by ID. A lookup miss reports
`omitted_registrations`, the cumulative number of children omitted at
capacity. A miss can also mean the child has exited. Teardown removes the live index
entry. The Host retains observation handles for the most recently selected
child so a second query can observe settlement after execution ends. Selecting
a different live child replaces those handles. No query retains the Store, a
filesystem work receipt or a guest capability.

The Host collects one document at a time. An overlapping connection can
receive a busy response. The Host accepts at most 21 request bytes and waits
up to 250 ms for an ID. The fuel mailbox admits one request with a deadline
of at most one second. Socket writes have a 100 ms timeout. Executor
scheduling and the kernel accept queue can add latency. Encoded responses
are limited to 32 KiB.

**Measured cost on arm64 macOS.** With the endpoint disabled, the launcher
creates no diagnostic registration or socket. With the endpoint enabled, each
indexed child gets lifecycle read handles and a dormant enrollment route.
At fuel refills, an eligible Store checks for selection. While parked at an
epoch wait, the Store can wake for selection without opening a new allowance.
The dormant route creates no diagnostic grant or settlement records. Selecting
the child activates the existing bounded owner mailbox.

In the debug test profile, 31 four-million-iteration P3 runs per mode had
median durations of 32.46 ms with diagnostics disabled, 33.14 ms eligible
but unselected, 33.36 ms selected without requests and 38.56 ms under
continuous inspection (2,000 successful owner requests per run). A repeat
measured 31.70, 31.54, 32.42 and 38.43 ms respectively. The dormant median
varied on either side of the disabled median. These timers exclude compilation, setup, the filesystem cleanup wait and socket
transport. Run `cargo test --locked --test cell_diagnostic_overhead -- --ignored --nocapture`.

Separately, 51 alternating precompiled executor spawns per mode had median
spawn-through-cleanup times of 634 µs disabled and 647 µs configured but
unselected. That measurement includes registration and teardown. It excludes
compilation and socket startup. Run `cargo test --locked -p ww --lib
measure_unselected_spawn_through_cleanup -- --ignored --nocapture`.

With native work held and the Store already dropped, 31 socket queries each
returned 592 bytes. Median connection-through-decode time was 105 µs and p95
was 170 µs while other directory fixtures ran. Set `WW_MEASURE_HELD_QUERIES=1`
when running the `native_p3_directory_` library tests to repeat the measurement.
