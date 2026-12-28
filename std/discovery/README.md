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
make fhs-discovery
make discovery-cell-reproducible
cargo test --locked --manifest-path std/discovery/Cargo.toml
cargo test --locked --manifest-path std/kernel/Cargo.toml
make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout
```

Native library tests pin the published wire vectors, bounds, eligibility and
scheduling defaults. `std/kernel` tests cover discovery absence, endpoint
default/override/opt-out, narrow PID0 composition, policy-grant withholding of
root discovery extras and child supervision against controlled runtime,
Executor and Process capabilities. The topic fanout P3 suite launches the
compiled production component against the controlled production
`InterfaceView`, `ConnectivityView`, `DatagramTopic` and native
`CandidateSink` servers, including broad-membrane and missing-extra
confinement rejections. `make discovery-cell-reproducible` builds the component
twice into independent clean target directories with the pinned toolchain and
requires byte-identical output. With `std/kernel/bin/main.wasm` and
`std/discovery/bin/discovery.wasm` built, `cargo test --locked --test
discovery_delivery` qualifies production Host discovery extras through
compiled PID0 to this Cell using actual Host event producers and a disposable
in-memory image.

## Stock staging and signed inventory

`fhs-sources.json` includes `boot/discovery.wasm` in sorted path order;
`std/discovery/fhs-sources.json` remains an equivalent operator-selected
manifest staged through `make fhs-discovery` under `target/fhs-discovery/` with
a separate inventory. `scripts/producer_artifacts.py validate-fhs --root
<package-root> --sources std/discovery/fhs-sources.json` validates against a
selected manifest. Signed schema-2 inventories accept, validate and install the
`fhs/boot/discovery.wasm` component, and image upgrades can add or remove it;
shell schema-2 installation still requires separately pinned verifiers.

## Production activation and scope

Stock discovery is enabled by default when the effective FHS provides
`/boot/discovery.wasm` and the Host supplies its discovery capabilities.
The Host resolves explicit `--discover <ADDR|off>` before `WW_DISCOVER`, then
the default `228.8.8.8:8822`, and forwards the canonical effective value or
`off` to PID0 as `WW_DISCOVER`. PID0 launches one supervised discovery Cell
with only `peerId` metadata and directly forwarded `discovery.interfaces` and
`discovery.connectivity` extras, and forwards the effective endpoint to the
child environment. Absence of the component, effective whiteout masking or
explicit opt-out disables Host observer/multicast work and PID0 launch before
root authority is required. Replacing the component in an overlay uses the
replacement bytes. Physical LAN acceptance remains separate under #1050; see
[discovery transport](../../doc/discovery-transport.md). `tests/pid0_e2e.rs`
qualifies the stock FHS through the real CLI/Host/PID0 path for default
activation, CLI/environment precedence, opt-out, component ordering and
whiteout withdrawal/replacement; `tests/discovery_delivery.rs` qualifies
production root extras and Cell delivery with deterministic interface events.
`tests/discovery_activation_linux.py` runs the real Linux Host in a disposable
veth container and records tc UDP/8822 packet counters for default activation,
explicit CLI/environment opt-out, whiteout masking and withdrawal; observed
evidence is in
[`discovery-activation-evidence.txt`](../../tests/fixtures/topic/discovery-activation-evidence.txt)
(container evidence only, not physical #1050 acceptance).
