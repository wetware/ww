# Inbound application stream qualification

[Run the regressions](README.md#inbound-admission) ·
[Original recovery workload](recovery.md#qualification-findings-at-28307d43) ·
[Host events](../../../doc/logging.md#inbound-admission)

## Checkpoint 2 — Terminal reservations

The Host held one pending slot and two of 64 live VAT permits for the
user Terminal. Across three mixed trials, a raw service and a fresh
signed Terminal login both succeeded in all 101 TCP and 100 QUIC rounds.
The [reservation contract](../../../doc/dependencies/libp2p-stream.md#user-terminal-reservation)
describes the limits and the behavior of small budgets.

### One versus two live permits

The [memory comparison](../../../crates/rpc/src/vat_listener/replacement_tests.rs)
offered 64 authenticated application connections before binding the user
Terminal. It held every successful connection open across two Terminal
generations. Each generation received three signed login attempts.
Every successful session completed a graft and remained connected until
epoch retirement. The results were identical in both generations.

| Reserved live permits | Application sessions | Application refusals | Terminal sessions | Terminal refusals | Peak live |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 63 | 1 | 1 | 2 | 64 |
| 2 | 62 | 2 | 2 | 1 | 64 |

Two permits allow a second login while a first session stays open at
application saturation. The cost is one fewer concurrent application VAT
than with a single permit. The reservation protects the service. Existing
Terminal clients can occupy both permits. Proof overload, policy denial,
queue expiry and independent connection limits can still prevent login.

The [pending regression](../../inbound_admission.rs) held 95 distinct
ordinary registrations at one stream each. No displacement was possible.
An ordinary registration using the actual Terminal protocol could not
consume the last slot. Only the protected registration could do so.
Rebinding discarded the old queue and preserved the reservation during
the gap. The unreserved control below retains the original 96-stream case.

### Sustained mixed load

The [loopback test](../../policy_cell/tcp.rs) used the checkpoint 1
schedule below with 62 raw VAT connections on a service named `terminal`.
One more application connection closed at the ordinary limit. One signed
user session stayed open. A removed credential received a denial. Each
round held the second successful user login through a grant read and
checked aggregate occupancy of 64 before disconnecting that client.

The Full column counts rounds with 95 ordinary streams pending before
the probe pair. Offers/s counts the 96 stalled offers per round. Pair time includes
the slower probe, grant read and client RPC shutdown. Percentiles use
nearest rank. No probe failed or timed out.

| Trial | Transport | Pairs passed | Full | Offers/s | Pair p50 ms | Pair p95 ms | Max ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | TCP | 30/30 | 27 | 852 | 11.31 | 17.50 | 21.90 |
| 1 | QUIC | 30/30 | 28 | 871 | 11.03 | 18.74 | 18.80 |
| 2 | TCP | 35/35 | 35 | 1005 | 5.67 | 12.10 | 18.62 |
| 2 | QUIC | 36/36 | 36 | 1026 | 3.95 | 9.56 | 9.69 |
| 3 | TCP | 36/36 | 36 | 1034 | 3.84 | 9.00 | 36.71 |
| 3 | QUIC | 34/34 | 34 | 963 | 7.26 | 14.01 | 34.38 |

All six runs reached 96 pending streams. Dropping the stalled listeners
left zero pending. Advancing the epoch invalidated the held grant before
the client disconnected. Both listener names became available again.
The raw drivers retained 62 live permits until disconnect and then
released all charges. The Host reconciled admission and disposal counts.

Trials 1 and 3 ran the prebuilt debug test binary under macOS
`/usr/bin/time -l` with `stock::tcp --ignored --nocapture --test-threads=1`.
Peak RSS was 214.84 and 211.86 MiB. User plus system CPU time was 63.71
and 55.81 seconds. Each process included both loopback tests, compilation
services, Hosts, clients and teardown. Trial 2 ran in the full policy
Cell suite. The machine was shared. These process measurements cannot
isolate the cost of the reservations or bound QUIC payload retention.

### Burst and replacement controls

Each TCP trial delivered 48 staged, 48 established and 12 fresh decisions.
At 48 fresh dials, all 32 failures matched Host connection-limit events.
The three stalled queues settled at 32, 32 and 31. Each run recorded
31 evictions, 63 closes, 32 expirations and two pending reservation
refusals. The final accounting was 252 accepted and 126 delivered.

Synchronized memory recovery after policy replacement issued 47 grants
and denied the removed credential once. All 48 attempts started within
100 ms. Login p95 was 89.04 ms. No attempt timed out or disconnected.
A separate one-permit startup control rejected the authenticated Host
before readiness with the minimum required ceiling of two.

## Checkpoint 1 — Original admission trials

The following measurements predate the Terminal reservations. They
describe the original workload and the unchanged transport settings.

With a first-come aggregate queue, two stalled registrations repeatedly
filled all 96 slots before either the user Terminal or a raw service could
accept a stream. After [the admission correction](../../../doc/dependencies/libp2p-stream.md#contention-at-the-host-limit),
both services completed every probe across 101 TCP and 91 QUIC rounds.
A separate memory test shows where this rule stops working.

## Contention on a disposable Host

The [loopback test](../../policy_cell/tcp.rs) starts a policy Cell on the
production Swarm. Twelve clients pin the Host identity. On established
connections each client opens four streams to an unpolled raw listener
and four to an unpolled VAT listener. After the Host records all 96
outcomes, two clients concurrently request a one-byte reply from another
service and a signed Terminal login with a grant read. Every round uses
new requests. The test pauses 80 ms between rounds for 3.3 seconds per
transport. This schedule deliberately offers stalled work first.

With 48 slots per registration, 96 per Host and one second of residence,
each transport recorded 38 full rounds and 288 expirations. All 76 probes
per transport encountered aggregate refusal. This diagnostic run retained
two waves of client handles and recorded failures without stopping.
The regression retains handles for at least one second during the run
and fails on a lost probe. With the corrected queue and the same one-second
deadline, both probes passed in all 33 TCP and 31 QUIC rounds.

The following three trials used **48 per registration, 96 per Host and
250 ms maximum residence**. The Full column counts snapshots with 96 pending
just before the probes. Offers/s counts the stalled streams. Each pair time
includes the slower probe, grant verification and RPC shutdown.
Percentiles use nearest rank. Queue wait ends at listener dequeue.

| Trial | Transport | Pairs passed | Full | Offers/s | Pair p50 ms | Pair p95 ms | Max queue wait ms | Evictions | Expirations |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | TCP | 32/32 | 32 | 921 | 10.42 | 20.66 | 0.72 | 39 | 1039 |
| 1 | QUIC | 29/29 | 27 | 841 | 12.30 | 48.63 | 1.09 | 52 | 942 |
| 2 | TCP | 35/35 | 35 | 993 | 6.20 | 8.95 | 2.01 | 54 | 1038 |
| 2 | QUIC | 33/33 | 32 | 935 | 8.93 | 16.09 | 1.69 | 56 | 1035 |
| 3 | TCP | 34/34 | 33 | 965 | 6.99 | 16.75 | 16.32 | 51 | 1039 |
| 3 | QUIC | 29/29 | 29 | 838 | 12.23 | 31.39 | 2.88 | 46 | 943 |

Every trial peaked at 96 and ended with zero pending. The debug processes
also ran the TCP burst test. Peak RSS ranged from 206.27 to 210.73 MiB.
CPU time ranged from 74.51 to 75.91 seconds including compilation services,
Host, clients and teardown. These measurements came from a shared Apple
M5 Max running macOS. They do not predict production throughput.

## Reclamation and isolation

At capacity a shorter queue can take the newest slot of a longest queue
when the depths differ by at least two. The registry removes the old
entry and charges the new one under the same lock. It drops the displaced
stream after unlocking. No listener receives that stream or acquires a
live permit for it. The [memory regression](../../inbound_admission.rs)
checks peer closure, immediate reuse of both charges and FIFO delivery
of the surviving stream.

The TCP test fills two queues, including 16 KiB on each stream in the
second queue. A third stalled listener brings the depths to 32 each.
The next offer cannot displace an equal contender. Each run recorded
32 evictions, 64 closes on listener drop and 32 expirations. After
teardown the Host accounted for all 254 accepted streams, including 126
deliveries. The loopback tests sum periodic and final Host event counts.
Event 122 (`pending_evicted`) counts each displaced stream once.
Event 117 (`aggregate_full`) counts arrivals that never entered the queue.
The peer sees ordinary stream closure or a transport error. No new wire
message conveys the cause. A disconnect cannot authorize replay.

**Original limit.** With 96 distinct registrations each holding one
stream, no queue can yield its only slot. A new Terminal stream can be
refused until capacity returns. The memory regression uses a longer
deadline to isolate that case from expiration. A reserved live permit
alone cannot admit the stream. Checkpoint 2 protects both pending and live
capacity within the existing aggregate ceilings.

## Burst controls

Each TCP trial completed 48 staged and 48 established decisions. Established
occupancy peaked at 47–48. A previous 16-slot variant lost 27 arrivals.
Two bursts of 48 fit before any listener polls. In the three trials,
the 250 ms deadline exceeded the longest successful wait by a factor
of 15. Check expirations separately because the wait statistic excludes them.

All 12 fresh dials succeeded. With 48 fresh dials, 32 failed before stream
negotiation in each trial. The Host recorded 32 matching connection-limit
events at the unchanged pending connection limit of 16. Every admitted
client received the expected decision. In three synchronized memory
trials after epoch replacement, each set of 48 clients received 47 grants
and one denial for the removed credential. None timed out or disconnected.

### Publication check

After synchronization with master, a separate run at `cefbaf02` recorded
a 52.05 ms maximum queue wait in the staged TCP burst. All 48 staged and
48 established clients received a decision. Both services completed all
25 TCP and 14 QUIC contention rounds. The Host had 96 pending streams
before the probes in 20 TCP and 10 QUIC rounds. Cleanup left zero pending
on each transport. These results are separate from the three trials above.

## QUIC memory tradeoffs

A separate release-mode probe isolated the server Swarm from the client
process and application RPC. It used the locked QUIC stack, 48 authenticated
loopback connections, two stalled listeners and the Host's connection
limits. Each connection offered one stream per listener per wave. The
parent (`77cfebe4`) held two streams until manual drainage. The initial
queue used one second and no displacement. The corrected queue used
250 ms. Both queues expired their streams before drainage.

Each cell gives **peak / retained** live Rust heap in MiB above the
established idle baseline. The server counted allocation sizes and
sampled live bytes every 25 ms. The retained sample came 900 ms after
listener disposal with connections open. The probe disposed listeners
at 1.3 seconds for single bursts and 8.5 seconds for repeated waves.
These are individual measurements. The allocator probe was a disposable
diagnostic separate from the permanent Host tests.

| Offered payload | Parent | Initial queue | Corrected queue |
| --- | ---: | ---: | ---: |
| 96 empty streams | 0.075 / 0.044 | 0.108 / 0.063 | 0.123 / 0.063 |
| 96 × 64 KiB | 0.223 / 0.064 | 7.115 / 0.689 | 7.064 / 0.690 |
| 96 × 1 MiB | 2.328 / 0.167 | 106.636 / 5.621 | 28.356 / 1.880 |
| 96 × 10.2 MB | 20.017 / 0.314 | 116.504 / 5.828 | 27.304 / 1.854 |
| 48 waves × 96 × 64 KiB | 2.071 / 1.906 | 10.483 / 4.101 | 15.723 / 9.344 |

The 1 MiB burst produced peak RSS of 16.98, 138.42 and 47.55 MiB
respectively. Expiration can interrupt transfer. Client writes do not
establish how many bytes reached the server. Other 250 ms trials at
1 MiB peaked at +36.3 and +55.5 MiB. In a four-peer control, eight
streams reached about +8.91 MiB at 100 ms, 250 ms and one second alike.

**Faster turnover has a cost.** At 150 ms between waves, the initial
queue admitted 672 of 4,608 offers and the corrected queue admitted 2,304.
Server CPU time rose from 1.06 to 2.72 seconds against 0.36 seconds on
the parent. In a separate comparison using the corrected queue throughout,
deadlines of one second, 500 ms and 250 ms left 4.10, 5.64 and 9.34 MiB
above idle. At 320 waves spaced 50 ms apart, the corrected queue expired
5,855 of 30,720 offers and rejected the rest at the registration bound.
It retained 20.65 MiB above idle after drainage. These trials do not
establish steady-state memory use.

A diagnostic build measured the backing storage for frame descriptors
in `quinn-proto 0.11.19` after `Assembler::clear` and `Assembler::reinit`.
This accounted for 8.37 MiB of the 9.37 MiB retained in a repeated
250 ms trial. Dropping client handles gave similar results. The counter
returned to zero at Swarm shutdown. RSS stayed near peak through drainage.
Releasing a pending charge and dropping unread payloads can leave
transport allocations alive on an open connection.

The pinned QUIC defaults allow 10,000,000 bytes per stream and 15,000,000
per connection. In this two-stream distribution 48 connections have
720 MB of receive credit. Actual allocation depends on transfer and
disposal rates. A 256 KiB per-stream control with the one-second queue reduced
the 1 MiB burst to +27.01 MiB peak live heap. That setting also constrains
active transfers across protocols. The Host retains its existing QUIC
configuration. Neither queue residence nor the observed peaks bound RSS.
