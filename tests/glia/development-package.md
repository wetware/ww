# Disposable Glia package on macOS ARM64

Run `make -j1 glia-dev-package` from a clean checkout. Use the repository Rust
toolchain, nightly-2026-08-30 with `rust-src`, WASI SDK 34.0 (`WASI_SDK_PATH`),
`wasm-tools` 1.258.0 (`WASM_TOOLS` or `PATH`) and Kubo 0.33.0 (`ipfs` on
`PATH`). Keep the checkout and build outputs exclusive to this run.

The target builds the native release Host and the stock FHS. It uses the
ordinary, unmetered outputs of `glia-stage-fixtures` for three extra paths.

| Input under `target/glia/` | Signed FHS path |
| --- | --- |
| `command-driver.wasm` | `bin/glia/driver.wasm` |
| `frontend.wasm` | `bin/glia/frontend.wasm` |
| `assembler.wasm` | `bin/glia/assembler.wasm` |

The other outputs, including the `driver.wasm` probe, stay outside the package.
The scalar frontend needs no source modules. The stock manifest stays unchanged.

The harness builds two schema-2 packages with one fresh in-memory signer.
It reimports and authenticates each CAR, then runs the real installer and
image updater against an isolated offline Kubo. Temporary homes include
only disposable state. The recovery test reconstructs a partial write from
the retained journal and tests both completion and rollback without Kubo.

A successful run prints the output directory under `target/glia/development-*`.
Each of `stock/` and `glia/` contains the following files.

- `release.car` contains the canonical signed package.
- `proof.json` contains the encoded `SignedReleaseProof`.
- `fhs-inventory.json` copies the producer inventory.
- `fhs-sources.json` records the build inputs.

The sibling `release-keys` contains only the disposable public verifier key.
Keep this trust scoped to the isolated test. Within a run, pin the verifier
independently of package data and authenticate each proof before use.
A new run generates a new channel and signer. Compare the logged bytecode
CIDs and SHA-256 values separately from the transport and descriptor CIDs.

An FHS-only update preserves the native installation locator. Keep the
selected baseline proof separate. Establish the effective root and epoch
on the running Host before admitting tools. This target starts no Wetware
service, activates no owner policy and issues no compiler or execution grants.
Rebuild all artifacts together after compiler or Host changes.

## Opt in to disposable owner authentication

Run `make -j1 glia-personal-package` only for isolated development. The
owner policy can issue a user-bound Runtime with general execution authority.
Do not install this package over an existing installation. The target uses
private temporary homes and an offline Kubo. It leaves the stock manifest,
the development target and the user's installed policy unchanged.

The five-file control in `stock/` and the eight-file package in `personal/`
share the same Host and signed owner policy at `boot/auth.wasm`.
Only `personal/` adds the three compiler Cells. The operator override uses a separate test Cell
that never enters either CAR. The output under `target/glia/personal-*`
uses the same evidence files and independent public keyring described above.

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
```

Record each printed output directory. Compare exact compiler bytes within
the same run. A new build can change tool CIDs, Host identity, package roots
and verifier trust. Never substitute a later frontend into a signed package.
Keep the effective root, epoch, native locator and signed baseline distinct.
