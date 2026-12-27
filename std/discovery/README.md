# Production discovery Cell

`std/discovery` contains the ordinary `wasm32-wasip3` discovery Cell promoted
from the qualified Survey v1 fixture. It keeps the ratified packed Cap'n Proto
_datagram_ in the shared [discovery schema](../../capnp/discovery.capnp) and
uses the production `Interfaces`, `Connectivity`, `Topic(Datagram)` and
`CandidateSink` contracts.

## Authority and runtime inputs

The Cell receives a narrow bootstrap `Membrane` with node `peerId` metadata and
two extras: `discovery.interfaces` and `discovery.connectivity`. It has no
`Runtime`, `Network`, `Routing`, `Stat`, `Authority` or `Identity`. Grants
confer no authority; nominations are hints only and the Host retains dial
admission, authentication, transport eligibility, budgets and PeerStore
expiry.

The Cell owns packet framing, parsing, advertisement construction, active and
passive scheduling, startup jitter (provisional 0–20 ms default), randomized
reply delay, suppression after three distinct advertisements, bounded retries,
periodic refresh, candidate nomination, overload rejection and lifecycle
cancellation. Origin and timing randomness come from WASI `random/random` and
`clocks/monotonic-clock` at runtime. The deterministic fixture `Config.seed`
and virtual clock are not used by this Cell.

## Build and qualification

```sh
make discovery-cell
cargo test --locked --manifest-path std/discovery/Cargo.toml
cargo test --locked --manifest-path std/kernel/Cargo.toml
make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout
```

Native library tests pin the published wire vectors, bounds, eligibility and
scheduling defaults. `std/kernel` tests cover discovery absence, PID0
composition against controlled runtime/Executor/Process capabilities, and
policy-grant withholding of root discovery extras. The topic fanout P3 suite
launches the compiled production component against the controlled production
`InterfaceView`, `ConnectivityView`, `DatagramTopic` and native
`CandidateSink` servers. With `std/kernel/bin/main.wasm` and
`std/discovery/bin/discovery.wasm` built, `cargo test --locked --test
discovery_delivery` qualifies production root extras through compiled PID0 to
this Cell using actual Host event producers and a disposable in-memory image.

## Inactive production scope

PID0 composes one operator-selected `/boot/discovery.wasm` when that file exists
in `WW_ROOT`, forwards `discovery.interfaces` and
`discovery.connectivity` directly through the child bootstrap extras, forwards
the Host-supplied effective `WW_DISCOVER`, and supervises the child Process.
Stock installations
do not include `/boot/discovery.wasm`. Host event production and root/PID0
capability delivery are implemented; CLI/default activation, packaging and
physical LAN acceptance remain separate slices.
