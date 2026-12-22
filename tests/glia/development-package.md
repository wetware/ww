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
