# Survey wire-format review

Experimental review of the [checkpoint 1 wire contract](survey.md). No
production schema is changed, and neither encoding is ratified.

## 1. Existing wire representation

The measured frames use namespace `wetware` (7 bytes), origin
`0x11223344`, PeerID `12 20` followed by 32 bytes of `01` (34 bytes), and
TCP port `43144` (`0xa888`). Both message variants use the same fields.

### 1.1 Compact frame (v1)

There is no length prefix or padding. The UDP payload is the frame. All
multi-byte integers are big-endian. Every field is required.

| Offset | Width | Field | Constraints |
| ---: | ---: | --- | --- |
| 0 | 1 | Version | `1` |
| 1 | 1 | Kind | `0` request, `1` advertisement |
| 2 | 4 | Origin | Reserved random 32-bit value |
| 6 | 1 | Namespace length | `1..=64` |
| 7 | `N` | Namespace bytes | 1–64 bytes |
| `7+N` | 1 | PeerID length | `2..=64` |
| `8+N` | `P` | PeerID bytes | 2–64 bytes |
| `8+N+P` | 2 | TCP port | Present only for advertisement; nonzero |

Request length is `8 + N + P = 49` for this sample. Advertisement length is
`10 + N + P = 51`. The maximum is `10 + 64 + 64 = 138`. Trailing bytes,
truncation, wrong version/kind, zero port and out-of-range lengths are
rejected. The decoder currently rejects unknown versions and trailing bytes;
it has no extensible header field.

Annotated request, 49 bytes:

```text
01                version = 1
00                kind = request
11 22 33 44       origin = 0x11223344
07                namespace length = 7
77 65 74 77 61 72 65   namespace = "wetware"
22                PeerID length = 34
12 20 01*32       PeerID (34 bytes)
```

Annotated advertisement, 51 bytes: bytes `0..49` are the same except byte 1
is `01` (`kind = advertisement`), followed by:

```text
a8 88             TCP port = 43144
```

Exact advertisement hex:

```text
01 01 11 22 33 44 07 77 65 74 77 61 72 65 22
12 20 01 01 01 01 01 01 01 01 01 01 01 01 01 01 01 01
01 01 01 01 01 01 01 01 01 01 01 01 01 01 01 01 01 01
a8 88
```

### 1.2 Packed Cap'n Proto frame (v1)

The complete schema is [survey.capnp](survey.capnp):

```capnp
@0xbc1b899d8d6d0c62;

const version :UInt8 = 1;

struct Packet {
  version @0 :UInt8;
  namespace @1 :Data;
  origin @2 :UInt32;
  union {
    request @3 :Request;
    advertisement @4 :Advertisement;
  }

  struct Request {
    peerId @0 :Data;
  }

  struct Advertisement {
    peerId @0 :Data;
    tcpPort @1 :UInt16;
  }
}
```

Exact packed request, 66 bytes:

```text
100b500102f1014433221111053a4104017f7765747761726531011201ff12
20010101010101030101010101010101010101010101010101010101010101
01030101
```

Exact packed advertisement, 71 bytes:

```text
100c500102f501014433221111053a510401017f776574776172650388a831
011201ff122001010101010103010101010101010101010101010101010101
010101010101030101
```

Unpacking these frames exposes the logical segment layout. All Cap'n Proto
words are 8 bytes; the segment table is little-endian.

Request, 96 bytes before packing:

- Segment table 8 bytes: segment count minus one `0`, segment 0 size `11`
  words.
- Segment word 0: root struct pointer, data words `1`, pointer words `2`.
- Segment word 1: `Packet` data word, `version = 1` at byte 0 and origin
  `0x11223344` at data bytes 4–7.
- Segment words 2–3: namespace and union pointers.
- Segment word 4: namespace Data, 7 bytes plus one padding byte.
- Segment word 5: `Request` struct pointer word.
- Segment words 6–10: PeerID Data, 34 bytes padded to five words.

Total logical size is `8 + 11×8 = 96` bytes. Packing removes zero words and
zero bytes, producing 66 bytes in this sample. The packed size depends on
content; for example, different origins or PeerIDs change zero runs.

Advertisement, 104 bytes before packing:

- Segment table 8 bytes with 12 segment words.
- Segment words 0–4 match the request's root, packet, namespace and union.
- Segment word 5: `Advertisement` struct with `tcpPort = 0x0000a888` at
  data bytes 0–1; the remaining six bytes are padding.
- Segment word 6: pointer to PeerID Data.
- Segment words 7–11: PeerID Data, 34 bytes padded to five words.

Total logical size is `8 + 12×8 = 104` bytes; packed size is 71 bytes. The
`requestDistanceCode` byte used in the Gradual extension fits in existing
advertisement padding, so its logical size does not change, but its packed
size can grow by one byte when the value is nonzero.

### 1.3 Encoding and decoding timings

Method: native fixture test, release profile (`cargo test --release`),
Rust 1.99.1, Apple Silicon macOS arm64, 20,000 iterations per operation,
`black_box` around both input and result, average nanoseconds per
operation. Three consecutive runs; ranges are reported.

| Codec | Variant | Bytes | Encode ns | Decode ns |
| --- | --- | ---: | ---: | ---: |
| Packed Cap'n Proto | Request | 66 | 267–272 | 153–157 |
| Packed Cap'n Proto | Advertisement | 71 | 256–278 | 155–164 |
| Compact | Request | 49 | 30–32 | 33–35 |
| Compact | Advertisement | 51 | 30–32 | 33–34 |

These are native parser measurements, not Wasm CPU or network latency.
They show the relative serialization cost only. Section 2 adds packed-frame
full-unpack cost and early eligibility measurements.

### 1.4 Compatibility and evolution implications

- **Compact v1** has a fixed byte layout and rejects unknown trailing bytes
  and versions. Adding distance or combined fields requires a new version;
  a v1 reader drops v2 frames. A v2 reader can also accept v1 frames, but
  mixed deployments need a fallback or transition policy.
- **Cap'n Proto v1** can append fields to existing structs without changing
  old readers. Old readers ignore appended fields; new readers must treat
  absent/zero values conservatively. New union variants are not ignorable
  by old readers, so combined fields should remain additive fields on an
  existing message type if mixed-version passive learning must be preserved.
- Cap'n Proto packed frames are content-dependent in size. Compact frames
  have fixed length for fixed namespace and PeerID lengths.

## 2. Gradual Survey support

### 2.1 Historical design reviewed

- [#1052](https://github.com/wetware/ww/issues/1052) selected full-coverage
  Wetware multicast Survey with passive learning, randomized suppression
  and independent refresh. It reserved independent random origins and
  future distance eligibility.
- CASM Survey and GSurv specs use a namespace, requester identity/distance
  and advertisement response. The historical Go `boot/survey` uses:
  - `xor(peer IDs) >> distance == 0` eligibility;
  - default distance option `255` for full coverage;
  - `WithDistance` and a Gradual backoff loop;
  - signed Cap'n Proto envelopes (`boot.capnp`: request/from, survey/from+
    distance, response/peer+addrs);
  - response dispatch over multicast plus passive subscriber delivery.
- The new design replaces signed peer records and multiaddr lists with one
  binary PeerID and one eligible TCP port. Host authentication replaces
  signed discovery hints. Distance is represented as `32` for full coverage
  and `0..=32` for gradual expansion, with an independent random 32-bit
  origin per sender.

### 2.2 Distance and origin

For responder local origin `L` and requester origin `R`:

```text
eligible(L, R, 32) = true
eligible(L, R, d)  = ((L XOR R) >> d) == 0   for 0 <= d < 32
```

`32` makes every responder eligible. `24..=32` expands one bit per round;
the eligible fraction is `2^(d-32)` under uniform origins. The origin is
independent of the PeerID and appears in every message. A response carries
the responder's own origin; a combined message carries the sender's origin,
advertisement and request metadata.

Requirements remain separable:

- `distance = 32`, request-only: ordinary full-coverage Survey.
- `distance < 32`, request-only: gradual eligibility sampling.
- advertisement without request: passive learning only; no reply.
- advertisement with request: passive learning plus eligible reply,
  preserving both message semantics in one frame.

### 2.3 Codec support

#### Cap'n Proto additive extension

[survey_gradual.capnp](survey_gradual.capnp) keeps the v1 file/version and
adds zero-coded fields:

- `Request.distanceCode`: `0` means full coverage `32`; `1..=33` means
  distance `code - 1`.
- `Advertisement.requestDistanceCode`: `0` means advertisement-only;
  `1..=33` means combined request distance `code - 1`.

Old v1 bytes read as distance `32` or advertisement-only. New messages keep
version `1`, so old v1 readers accept them: an old reader treats a new
Request as full-coverage and a combined Advertisement as advertisement-only.
It still learns the candidate and ignores the request part. New readers
accept old and new frames.

Measured sizes for the same sample fields:

| Variant | Compact v2 | Cap'n Proto additive |
| --- | ---: | ---: |
| Request-only full/24 | 50 | 69 |
| Advertisement-only | 52 | 71 |
| Combined full/24 | 52 | 72 |

Compact v2 costs one byte over v1; combined compacts from separate v1
request+advertisement (49+51=100) to 52 bytes. Cap'n Proto combined is 72
bytes vs separate old frames 66+71=137 (or additive 69+71=140); the
distance byte fits in existing advertisement padding, so only packed zero
compression changes (+1).

#### Compact v2 extension

[survey_gradual.rs](src/survey_gradual.rs) defines compact v2:

| Offset | Width | Field | Rules |
| ---: | ---: | --- | --- |
| 0 | 1 | Version | `2` |
| 1 | 1 | Flags | bit 0 advertisement, bit 1 request; values `1..=3` |
| 2 | 1 | Distance | `0..=32` when request bit set; `0xff` otherwise |
| 3 | 4 | Origin | Big-endian |
| 7 | 1 | Namespace length | `1..=64` |
| 8 | `N` | Namespace | |
| `8+N` | 1 | PeerID length | `2..=64` |
| `9+N` | `P` | PeerID | |
| `9+N+P` | 2 | TCP port | Present only when bit 0 set; nonzero |

Maximum length is 139 bytes. A new decoder accepts v1 compact frames and
maps them to full coverage/advertisement-only. An old v1 decoder rejects
v2 with `UnsupportedVersion(2)`. A v2 sender therefore needs an explicit
v1 fallback or deployment transition for mixed networks.

### 2.4 Early eligibility

The compact v2 fixed header is seven bytes (`version`, `flags`, `distance`,
`origin`). For request-only messages, an ineligible responder can return
`Skip` after offset 6 because no advertisement or state change is possible.
The remaining namespace and PeerID bytes are not interpreted. Eligible
messages and any message with the advertisement bit set require complete
validation. A combined message with an ineligible request still decodes and
validates its advertisement for passive nomination; only reply scheduling
is suppressed. Tests cover this distinction, including malformed combined
advertisements and truncated eligible requests.

Packed Cap'n Proto must unpack the complete frame before reading root
fields. The early path can skip namespace/PeerID traversal and stop at the
header decision, but it cannot avoid unpacking. Release native measurements
(20,000 iterations, median of runs):

| Measurement | ns/op |
| --- | ---: |
| Compact early header | ~1 |
| Compact full decode | 41–44 |
| Cap'n Proto early header | 107–115 |
| Cap'n Proto full decode | 164–183 |
| Cap'n Proto packed unpack only | 72–79 |

Compact early rejection is effectively fixed-header work. Cap'n Proto early
rejection saves only the post-unpack field traversal in this prototype.

## 3. Storm measurements

All Cell measurements use the actual compiled P3 `topic_probe.wasm` release
component in the fixture Host. The host fixture test binary is the debug
profile; absolute times include fixture RPC, recording sink and Host work.
The guest `Instant` clock (Wasm monotonic clock) measures Cell phases;
Host `Instant` measures admission and convergence. Workloads run with the
fixture's per-event progress RPC disabled (`progress=false`) and on-demand
metrics reported through `Control.report`; otherwise fixture progress RPCs
dominate and distort tail measurements. Queue limits are raised for storm
admission except where a bounded queue is the subject. Scheduling settings
and candidate semantics otherwise remain matched across codecs. The
sequential request workload sets `reply_delay_max_ms = 0` and
`request_offsets_ms = [0]` to measure the direct request-to-advertisement
path; advertisement burst workloads keep default protocol timings after
draining startup output.

Eight passes per codec; the first two warm the module cache and runtime.
The tables below report medians of passes 2–7. Cells: macOS arm64, Rust
1.99.1, release Wasm component, debug Host fixture.

### 3.1 Per-cell workloads (medians)

| Workload | Codec | Payload B | Decode µs | State µs | Sink µs | Callback µs | Throughput/s | Tail p50/p95/p99 µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Sequential ads (256, one outstanding) | Packed | 17,657 | 1,272.3 | 1,075.1 | 25,003.9 | 1,142.6 | 4,874.5 | 201.7 / 218.0 / 234.8 |
| Sequential ads (256) | Compact | 13,056 | 556.8 | 1,059.8 | 24,731.7 | 1,152.9 | 5,007.0 | 198.2 / 208.4 / 227.4 |
| Sequential requests (128) | Packed | in 8,191 / out 9,088 | 623.1 | 631.7 | 0 | 575.2 | 4,651 | 209.1 / 234.7 / 258.6 |
| Sequential requests (128) | Compact | in 6,272 / out 6,528 | 277.0 | 607.0 | 0 | 576.9 | 4,883 | 203.6 / 212.8 / 219.6 |
| Dense join burst (1,024 ads, queue 2,048) | Packed | 71,390 | 5,182.6 | 3,838.7 | 135,589.0 | 4,035.4 | 6,462.5 | 146.9 / 168.9 / 180.4 |
| Dense join burst (1,024 ads) | Compact | 52,224 | 2,003.8 | 3,976.1 | 136,150.0 | 4,437.4 | 6,551.5 | 143.1 / 165.9 / 191.5 |
| Overload burst (2,048 ads, queue 64) | Packed | 143,034 | 323.9 | 245.6 | 8,629.7 | 274.6 | 3,245.5 | 148.3 / 170.6 / 194.9 |
| Overload burst (2,048 ads, queue 64) | Compact | 104,448 | 124.6 | 253.2 | 8,520.5 | 274.0 | 3,284.0 | 144.6 / 166.7 / 179.2 |
| Paced ads (1,024, batch 8) | Packed | 71,390 | 4,998.1 | 3,925.6 | 132,506.2 | 4,134.4 | 6,124 | 148.4 / 261.8 / 274.2 |
| Paced ads (1,024, batch 8) | Compact | 52,224 | 2,019.3 | 4,014.4 | 131,701.1 | 4,402.2 | 6,251 | 144.2 / 256.4 / 270.1 |

The encoded request side also uses the codec: sequential request encode time
was 613.4 µs packed and 267.5 µs compact; publish wait was 12,677.9 µs and
12,275.3 µs. Overload admitted 2,048 frames and processed 64 in both codecs;
1,984 frames were dropped by the 64-message Topic queue (drop-oldest), with
zero Cell inbox drops under quiet mode. Dense join had zero drops in both.

For sequential ads, total per-event mean is ~200 µs; guest phases consume
~107–111 µs and Host admission p95 is ~10 µs. The remaining ~80–90 µs includes
Host-to-Cell delivery, callback RPC round trip, wake/scheduling and record
notification; the guest callback body alone measured ~4 µs/frame. In the
dense and paced bursts, sink RPC is ~132 µs/event and dominates the ~145–147 µs
service median; codec decode differs by ~3.1 µs/event. These components are
measurable separately except the delivery/ack/scheduling residual, which is
not isolated in this fixture.

### 3.2 Multi-Cell workloads (medians)

| Workload | Codec | Frames | Wire B | Delivered B | Wall ms | Notes |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| Cold start, 2 Cells | Packed | 4 | 270 | 270 | 1.4 | Mutual records |
| Cold start, 2 Cells | Compact | 4 | 200 | 200 | 1.4 | |
| Cold start, 4 Cells | Packed | 8 | 540 | 1,620 | 4.9 | 3 peers each |
| Cold start, 4 Cells | Compact | 8 | 400 | 1,200 | 4.6 | |
| Cold start, 8 Cells | Packed | 16 | 1,080 | 7,560 | 18.1 | All 7 peers each |
| Cold start, 8 Cells | Compact | 16 | 800 | 5,600 | 17.4 | |
| Newcomer join | Packed | 4 | 275 | — | 1.9 | Established pair + newcomer |
| Newcomer join | Compact | 4 | 202 | — | 1.9 | |
| Newcomer replacement | Packed | 4 | 275 | — | 1.9 | After newcomer exits |
| Newcomer replacement | Compact | 4 | 202 | — | 1.9 | |
| Partition heal | Packed | 3 dropped / 3 delivered | 210 / 210 | 210 | 1.6 | 40 s virtual partition, 30.946 s virtual heal |
| Partition heal | Compact | 3 dropped / 3 delivered | 153 / 153 | 153 | 1.7 | Same virtual times |

Cold-start `wall_ms` excludes process launch and includes virtual-time
advance commands, Host routing and record waits. Multi-Cell aggregate
guest phases are included in the raw log; sink RPC and serialized fixture
routing dominate wall time. Partition heal virtual time is the independent
refresh schedule; wall time is processing after restoration.

## 4. Recommendation and uncertainties

> **Superseded (2026-12-24).** This recommendation was not adopted. The
> ratified decision ([#1043](https://github.com/wetware/ww/issues/1043),
> "Survey v1 wire decision") selects packed Cap'n Proto for the entire
> datagram with the standard bounded decoder; compact framing is retained as
> comparison evidence. See [survey-v1.md](survey-v1.md). The original
> recommendation is preserved below for historical reference.

Recommend **compact binary with an extensible fixed header** as the
production wire candidate: retain the compact v2 layout's seven-byte
header, flags, explicit version/distance and bounded parser, and keep a v1
decoder for the checkpoint-1 fixture. Do not promote checkpoint v1 compact
unchanged because it cannot add Gradual fields without breaking v1 readers.

Reasons from the evidence:

1. Compact reduces measured payload volume by 24–28% across representative
   sizes and has fixed, predictable frame lengths.
2. Compact is 5–8× faster in native encode/decode and ~2.7× faster for
   decoded Cell traffic in dense bursts; early ineligible header rejection
   is O(1) and avoids full-frame unpack.
3. Packed Cap'n Proto has the stronger zero-cost additive mixed-version
   story: old v1 readers accept additive fields and interpret combined as
   advertisement-only. Compact v2 requires versioned decode/fallback in
   mixed fleets; because v1 is not ratified, adopting an extensible v2
   header now avoids that transition cost.
4. End-to-end storm handling is dominated by Host-to-Cell/candidate RPC
   and bounded queue behavior, not codec choice. Codec throughput
   differences were ~1–5% in sequential runs and ~1–2% in bursts, with
   overlapping ranges; tail latencies were similar; compact's
   payload advantage is real but does not materially change drops,
   backpressure or convergence in these fixtures.

Uncertainty remains:

- The host fixture is debug-profile; production Host PeerStore,
  authentication and dial work may shift the RPC share.
- Measurements are single-machine macOS arm64; no Linux actual-Cell storm
  campaign or physical LAN was run. Dense 100-node evidence remains
  simulation, not actual Cell execution.
- Early eligibility was measured natively, not in Wasm Cells.
- Packed Cap'n Proto remains a valid choice if additive mixed-version
  evolution outweighs its full-pack unpack cost and frame overhead.
- Historical Go used PeerID last-4-byte distance and signed records; the
  independent random origin and host-authenticated hints are new design
  choices requiring ratification.

## Reproduction

```sh
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml --lib
TOPIC_WASM="$PWD/target/wasip3/wasm32-wasip3/release/topic_probe.wasm"
manifest=tests/fixtures/topic/host/Cargo.toml
cargo test --locked --manifest-path "$manifest" --test fanout \
  datagram::tests::survey::storm::measure -- --ignored --exact --nocapture
cargo test --release --locked --manifest-path tests/fixtures/topic/Cargo.toml \
  --lib survey_tests::framing_sizes_and_encoding_cost -- --nocapture
cargo test --release --locked --manifest-path tests/fixtures/topic/Cargo.toml \
  --lib survey_gradual_tests::early_eligibility_timing_measurements -- --nocapture
```
