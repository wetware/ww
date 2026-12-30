# Disposable Glia package on macOS ARM64

Run `make -j1 glia-dev-package`, `make -j1 glia-personal-package` or
`make -j1 glia-production-package` from a clean checkout. Use the repository
Rust toolchain, nightly-2026-08-30 with `rust-src`, WASI SDK 34.0
(`WASI_SDK_PATH`), `wasm-tools` 1.258.0 (`WASM_TOOLS` or `PATH`) and Kubo
0.33.0 (`ipfs` on `PATH`). Keep the checkout and build outputs exclusive to
this run.

The stock `fhs-sources.json` now carries the production Glia inventory beside
the stock components. The producer builds the real, unmetered compiler Cells
and shell with `glia-fhs-tools` and stages the ordinary library sources.

| Build input | Signed FHS path |
| --- | --- |
| `target/glia/command-driver.wasm` | `bin/glia/driver.wasm` |
| `target/glia/frontend.wasm` | `bin/glia/frontend.wasm` |
| `target/glia/assembler.wasm` | `bin/glia/assembler.wasm` |
| `target/glia/shell.wasm` | `bin/glia/shell.wasm` |
| `glia/stdlib/Base.glia` | `lib/glia/stdlib/Base.glia` |
| `glia/stdlib/Left.glia` | `lib/glia/stdlib/Left.glia` |
| `glia/stdlib/Right.glia` | `lib/glia/stdlib/Right.glia` |

The `.glia` files are provisional library sources available before the final
#1101 inventory lands. Mixed-case source paths remain ordinary FHS paths;
path validation rejects case-insensitive collisions. A Host binary whose path
validator predates mixed-case support rejects this inventory, so use the
matching Host/installer pair and supported fresh installation or installer
bootstrap; do not mix older producers or validators with these generations.
Meter and probe outputs, including `target/glia/driver.wasm`, stay outside the
package. The stock `boot/auth.wasm` is the ordinary owner policy.

The development harness builds a legacy package without Glia entries and a
production package from the unmodified stock manifest, using one fresh
in-memory signer. It reimports and authenticates each CAR, then runs the real
installer and image updater against an isolated offline Kubo. Temporary homes
include only disposable state. The recovery test reconstructs a partial write
from the retained journal and tests completion and rollback without Kubo.

A successful run prints output directories under `target/glia/development-*`.
Each package directory contains:

- `release.car` — the canonical signed package.
- `proof.json` — the encoded `SignedReleaseProof`.
- `fhs-inventory.json` — the producer inventory.
- `fhs-sources.json` — the build inputs.

The sibling `release-keys` contains only the disposable public verifier key.
Keep this trust scoped to the isolated test. Within a run, pin the verifier
independently of package data and authenticate each proof before use. A new
run generates a new channel and signer. Compare logged bytecode CIDs and
SHA-256 values separately from transport and descriptor CIDs.

An FHS-only update preserves the native installation locator. Keep the
selected baseline proof separate. Establish the effective root and epoch on
the running Host before admitting tools. `glia-dev-package` starts no Wetware
service, activates no owner policy and issues no compiler or execution grants.
Rebuild all artifacts together after compiler or Host changes.

## Stock authorization

Build the stock Host and FHS without any `WW_GLIA_*` pins. The installed
case signs the unchanged `fhs-sources.json` inventory with a disposable key.
It uses Kubo 0.33.0, ephemeral loopback ports and private homes.

```sh
unset WW_GLIA_DEV_HOST WW_GLIA_SOURCE_POLICY_SHA256 WW_GLIA_SHELL_SHA256 WW_GLIA_RUN_ACCEPTED WW_GLIA_PROGRAM_CID
make -j1 glia-fhs-tools glia-fhs-fixtures glia-source-policy policy-cell-probes
WW_TEST_REQUIRE_KUBO=1 \
  cargo test --locked -p ww --test cli_image_update \
    --config 'profile.test.package."sha2:0.10".opt-level=3' \
    --config 'profile.test.package."sha2:0.11".opt-level=3' \
    --config 'profile.test.package.blake3.opt-level=3' \
    --config 'profile.test.package.cranelift-codegen.opt-level=1' \
    -- --ignored --exact glia_development::personal::installed_shell::stock_personal --nocapture
```

The stock owner runs ordinary commands, compiles source and WAT, opens a
terminal shell and executes both source and a saved artifact. A replacement
policy selects source for one credential and WAT for another. Both grants
exclude program execution. The test checks that the original owner loses
access. See [policy issuance](../../doc/capabilities.md#personal-owner-policy).

## Restricted production-path disposable rehearsal

`make -j1 glia-production-package` reuses the same packages and harness. It
builds the release Host with the existing build-time opt-in pins matching the
signed opt-in source policy and shell artifacts:

- `WW_GLIA_SOURCE_POLICY_SHA256` equals the SHA-256 of
  `target/glia/source-policy.wasm`.
- `WW_GLIA_SHELL_SHA256` equals the SHA-256 of `target/glia/shell.wasm`.
- `WW_GLIA_RUN_ACCEPTED=1` enables accepted program execution for the
  disposable rehearsal only.

The disposable compilation, shell and missing-tool denial packages retain the
stock inventory but sign the existing opt-in source policy at
`boot/auth.wasm`, matching the paired Host pin. The independent execution
package keeps the stock owner policy without that pin, so it supplies general
owner Runtime and has no standard-library directory; the compiled artifact
runs there without source modules. The target qualifies installation, upgrades,
source-only updates with unchanged tool artifacts, interrupted recovery,
rollback, altered-file refusal, installed shell startup, compiled execution of
imported provisional library modules, execution of the compiled artifact
without source modules, and bounded missing-frontend and missing-source-grant
denial. These pins and observations are disposable
development evidence. They do not publish, sign, activate a release or replace
the private release integration profile.

## Opt in to disposable owner authentication

Run `make -j1 glia-personal-package` only for isolated development. The
owner policy can issue a user-bound Runtime with general execution authority.
Do not install this package over an existing installation. The target uses
private temporary homes and an offline Kubo. It leaves the stock manifest,
the development target and the user's installed policy unchanged.

The five-file legacy control in `stock/` and the twelve-file package in
`personal/` share the same Host and signed owner policy at `boot/auth.wasm`.
Only `personal/` carries the stock Glia tools, shell and provisional library
sources. The operator override uses a separate test Cell that never enters
either CAR. The output under `target/glia/personal-*` uses the same evidence
files and independent public keyring described above.

The test boots the installed binary on loopback. The normal client uses the
same disposable private `~/.ww/identity` for pinning and owner login. It checks
`ww auth check --port PORT` and `ww stat --port PORT`. A separate credential
presented to the correctly pinned Host must receive no session. The test
also checks a wrong pin, an operator override, invalid policy activation and
refusal to overwrite a locally modified policy.

The test reconstructs a partial tool update and recovers the signed tools
offline. Removing the cached driver forces rollback to the stock receipt.
The running Host retains its effective root and accepts fresh owner logins
across the update and rollback. After restart the Host serves the signed
stock files without compiler tools. An empty `bin/glia` directory can change
the effective root CID. The installed policy, identity and native locator
stay unchanged.

### Separate compilation and execution grants

The ignored `glia_development::personal::installed_shell` tests use a
disposable signed shell package and a separate client home. Build with the
matching `WW_GLIA_SOURCE_POLICY_SHA256` and `WW_GLIA_SHELL_SHA256`.
Set `WW_GLIA_DEV_HOST` to the matching Host binary and
`WW_TEST_REQUIRE_KUBO=1`. Leave `WW_GLIA_PROGRAM_CID` unset for both builds.

- With `WW_GLIA_RUN_ACCEPTED` unset, run `compile_only_profile`. Compilation
  through the profile returns a component. Running the same source must
  report missing execution authority and preserve the component.
- Rebuild with `WW_GLIA_RUN_ACCEPTED=1` and run `host_profile`. The client
  removes the component before running the source. It also checks a Host-only
  module diagnostic and the installed shell.

### Rebuild when compiler inputs change

Use a clean checkout containing this target and the accepted compiler changes.
Fetch and select the intended revision before building. Use the prerequisites
at the top of this file and keep the build directories exclusive.

```sh
git rev-parse --verify HEAD
unset CARGO_TARGET_DIR P3_TARGET_DIR FHS_SOURCES WW_BUILD_GIT_SHA
make -j1 glia-dev-package
make -j1 glia-personal-package
make -j1 glia-production-package
```

Record each printed output directory. Compare exact compiler bytes within the
same run. A new build can change tool CIDs, Host identity, package roots and
verifier trust. Never substitute a later frontend into a signed package. Keep
the effective root, epoch, native locator and signed baseline distinct.
