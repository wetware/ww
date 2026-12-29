# Fixture-local Survey protocol and discovery Cell

Checkpoint 1 implements the selected full-coverage Survey exchange in one
ordinary Rust P3 Cell. It compares two wire encodings, exercises deterministic
timing and bounded state, and runs the same compiled component on controlled
and loopback multicast Topics. Stock discovery activation is qualified through
Host/PID0 tests; this fixture isolates the Survey protocol. The
[production Interfaces schema](../../../capnp/discovery.capnp) and
[production Topic schema](../../../capnp/topic.capnp) are unchanged.

## Authority boundary

The discovery Cell interprets datagrams and nominates
candidates. The Host retains sockets, interface generations, candidate
admission, dialing, authentication, compatibility and PeerStore ownership.

| Fixture reference | Cell use | Host responsibility |
| --- | --- | --- |
| `Topic(Datagram)` | Subscribe and publish bytes | Interface generation, multicast group, source metadata and queue limits |
| `CandidateSink` | This checkpoint's fixture-local sink submits a PeerID and proposed TCP destination; current production `CandidateSink` takes a bounded TCP/QUIC candidate list | Interface scope, address eligibility, budgets and later dialing |
| `Config` | Read the fixture identity, codec and timing | Supplies stable PeerID, advertised TCP port, origin and seed |
| `Control` | Receive virtual time, contact and exit commands; report progress | Fixture driver only |

The Cell receives no Router, socket, Runtime, network, routing, identity or
stat capability. A successful publication acknowledges Topic admission only.
A successful nomination acknowledges CandidateSink admission only. Neither
establishes delivery, identity, membership or execution authority.

## Wire experiment

`survey.capnp` defines the packed Cap'n Proto comparison. The compact binary
comparison is a bounded fixed parser in [survey_engine.rs](src/survey_engine.rs).
Both encodings carry the same semantic message:

- Protocol version `1`.
- A bounded namespace byte string.
- A reserved 32-bit random origin for future distance eligibility. Full
  coverage ignores the origin today.
- A request-only message carrying the requester PeerID and no TCP port.
- Or an advertisement carrying a stable binary PeerID and one TCP port.

Requests are only prompts. Receivers nominate candidates only from
advertisements. The Cell combines the Host-observed UDP source IP with the
advertised TCP port. The source UDP port does not select the destination.

Wire vectors for namespace `ww`, origin `0x01020304`, PeerID `[1, 2]` and
port `0x1234`:

| Message | Codec | Exact bytes |
| --- | --- | --- |
| Request | Compact | `01 00 01 02 03 04 02 77 77 02 01 02` |
| Advertisement | Compact | `01 01 01 02 03 04 02 77 77 02 01 02 12 34` |
| Request | Packed Cap'n Proto | `1007500102f10104030201110512410401037777110112030102` |
| Advertisement | Packed Cap'n Proto | `1008500102f501010403020111051251040101037777033412110112030102` |

Parsing rejects an unsupported version, unknown kind, packet over 192 bytes,
trailing bytes, empty or over-64-byte namespace, PeerID outside 2–64 bytes,
zero TCP port and malformed packed input. The Cap'n Proto reader limits
traversal to 64 words and nesting to 4. Malformed input changes only a
fixture counter.

## Protocol behavior

The default fixture timing is provisional. Virtual time makes tests
deterministic; production uses the Wasm monotonic clock.

| Event | Fixture behavior |
| --- | --- |
| Startup | Draw jitter in `0..=14` ms from the seeded PRNG. At that deadline publish an advertisement and the initial request. |
| Request received | If no reply is pending, schedule one advertisement after `0..=40` ms. Coalesce other requests while one reply is pending. |
| Advertisement received | Nominate every valid advertisement from another PeerID. While a reply is pending, count distinct PeerIDs. The third distinct subsequent advertisement cancels the pending reply. Duplicates of one PeerID count once. |
| Refresh | Publish an advertisement every `15_000..=30_000` ms. Requests, replies and authenticated contact do not reset the refresh timer. |
| Fast retries | Use request offsets `[0, 100, 250, 500, 1000, 2000, 4000]` ms relative to startup. Limit the list to 16 strictly increasing offsets. |
| Contact | A compatible authenticated contact stops remaining fast retries. Listening, passive learning, pending replies and refresh advertisements continue. |
| Volume | Ignore wrong-namespace and self messages. A late clock emits at most one request and one advertisement instead of replaying missed intervals. |

The fixture uses a bounded inbox of 8 received datagrams. The `consume`
callback copies the message and source, tries to enqueue it, and acknowledges
immediately. A full inbox drops that copy. The Cell ignores publication and
nomination RPC failures until the next protocol deadline and never retries an
RPC automatically.

The fixture exercises explicit `Subscription.cancel()` and `Subscription.wait()`
on exit. Revocation and epoch retirement make those calls terminal; the Cell
then exits successfully. Active and retired grants do not admit further
publication.

## Framing measurement

Release native test, `wetware` namespace (7 bytes), 34-byte PeerID, origin and
TCP port. CPU values are one local Apple Silicon run, not a production budget.

| Codec | Request bytes | Advertisement bytes | Encode ns | Decode ns |
| --- | ---: | ---: | ---: | ---: |
| Packed Cap'n Proto | 66 | 71 | 508–557 | 340–366 |
| Compact binary | 49 | 51 | 60–62 | 72–77 |

Compact uses 25.8% fewer request bytes and 28.2% fewer advertisement bytes.
It encoded about eight times faster and decoded about five times faster in
this run. Both codecs produced identical protocol events and timings in the
fixtures below.

Deterministic simulation with a synchronous multicast model, no loss and all
nodes starting together for 100 virtual ms:

| Codec | Nodes | Frames | Bytes | Deliveries | Nominations | Suppressed | Max first nomination |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Packed | 2 | 6 | 416 | 12 | 4 | 0 | 10 ms |
| Compact | 2 | 6 | 302 | 12 | 4 | 0 | 10 ms |
| Packed | 10 | 25 | 1,725 | 250 | 135 | 35 | 2 ms |
| Compact | 10 | 25 | 1,255 | 250 | 135 | 35 | 2 ms |
| Packed | 100 | 300 | 20,755 | 30,000 | 18,909 | 3,799 | 0 ms |
| Compact | 100 | 300 | 15,082 | 30,000 | 18,909 | 3,799 | 0 ms |

A five-node suppression control in the same 100 ms window produced 11
advertisements without cancellation and 8 with suppression after three
distinct advertisements. Seven pending replies were cancelled. Requests were
unchanged.

Ordinary P3 Cells through controlled Topics, two Cells with startup seeds 11
and 22:

| Codec | Publish RPCs | Consume callbacks | Sink submits | Total bytes | Mutual nomination |
| --- | ---: | ---: | ---: | ---: | ---: |
| Packed | 4 | 4 | 2 | 274 | 11 virtual ms |
| Compact | 4 | 4 | 2 | 200 | 11 virtual ms |

Two independent multicast Topics on macOS loopback completed mutual
nomination for both codecs in three consecutive runs. Each Host recorded one
candidate with source IP `127.0.0.1`, the peer's advertised TCP port and its
own interface pointer. The observed wall time was 3.1–5.8 ms in this local
fixture; it includes test harness work and is not a production latency claim.
The Linux loopback run was not repeated for this fixture; the deterministic
simulation and controlled P3 tests are platform-independent.

Simulation also covers loss of startup packets with bounded retry recovery,
a partition longer than the retry schedule with refresh recovery, a newcomer
joining an established pair, duplicate suppression, self and wrong-namespace
messages, malformed input, publication overload, sink overload, active
revocation and epoch retirement.

## Decisions for architectural review

> **Superseded (2026-12-24).** The wire-encoding recommendation below was
> not adopted. The ratified decision ([#1043](https://github.com/wetware/ww/issues/1043),
> "Survey v1 wire decision") selects packed Cap'n Proto for the entire
> datagram with the standard bounded decoder; the compact codec is retained
> as comparison evidence. See [survey-v1.md](survey-v1.md). The original
> recommendation is preserved below for historical reference.

1. **Wire encoding.** Recommend compact binary with the explicit version
   field and bounded parser for the fixed Survey message. Keep packed Cap'n
   Proto as comparison evidence unless schema evolution justifies its larger
   frames and measured encoding cost. No production wire schema has been
   promoted.
2. **Namespace.** The fixture uses configurable bytes and ignores mismatches.
   Recommend a fixed, versioned protocol namespace with no tenant or
   application data; approve the exact constant.
3. **Eligible TCP port input.** The fixture injects the advertised port in
   `SurveyConfig`. The Host must supply the eligible listening port; the Cell
   must not select or fabricate it. Selecting the production input (membrane
   extra, environment, or schema addition) requires coordination.
4. **Authenticated-contact feedback.** The fixture injects `Contact` through
   its Control channel. A production Cell needs an asynchronous Host signal or
   read-only capability that reports compatible authenticated contact without
   granting network authority.
5. **Startup and retry shape.** The fixture emits both an advertisement and a
   request at startup and uses the listed bounded retry offsets. Treat these
   as a proposal pending review; all timings remain provisional.
6. **Overload visibility.** The Cell currently drops a full inbox and ignores
   rejected RPCs until the next deadline. Production status reporting is
   unresolved.
7. **Multi-interface scheduling.** This checkpoint has one Topic and
   CandidateSink pair. One discovery Cell per Host with `Interfaces.watch`
   capability replacement and independent generation scheduling belongs to
   the next checkpoint. The existing `Interfaces.watch` fixture already
   rejects revoked grants during snapshot reconciliation.

## Reproduction

Run from the repository root with the pinned P3 tools configured.

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml --lib
export TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm"
manifest=tests/fixtures/topic/host/Cargo.toml
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::survey:: -- --test-threads=1
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::survey::multicast::survey_cells_discover_on_loopback \
  -- --ignored --exact --test-threads=1
cargo test --release --locked --manifest-path tests/fixtures/topic/Cargo.toml \
  --lib survey_tests::framing_sizes_and_encoding_cost -- --nocapture
```

The default fixture command runs the native Survey tests and the five
controlled P3 Survey cases. The loopback multicast case is opt-in, like the
other multicast probes. These tests do not qualify physical disconnected LAN
acceptance, overlapping interfaces, Wi-Fi transitions or production discovery
activation. Resource checks cover application state and exclude kernel,
allocator, transport, RPC and Wasm allocations.
