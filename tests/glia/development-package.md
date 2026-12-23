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
the six-file target and the user's installed policy unchanged.

The target builds two schema-2 packages with the same Host, kernel, stock
commands and three ordinary compiler Cells. Only `personal/` adds the
matching `target/owner-policy.wasm` as signed `boot/auth.wasm`. The control
in `glia/` has no policy. The operator override uses a separate test Cell
that never enters either CAR. The output under `target/glia/personal-*`
uses the same evidence files and independent public keyring described above.

The test boots the installed binary on loopback. The normal client uses the
same disposable private `~/.ww/identity` for pinning and owner login. It checks
`ww auth check --port PORT` and `ww stat --port PORT`. A separate credential
presented to the correctly pinned Host must receive no session. The test
also checks a wrong pin, an operator override, invalid policy activation and
an unmanaged policy collision.

An explicit image update changes only the disposable baseline. The running
six-file Host still has no user Terminal. Recovery completes the interrupted
update offline. A fresh boot authenticates the owner. Rollback restores the
six-file receipt and removes the managed policy. The running seven-file
Host still serves a fresh owner login until stopped. The next boot disables
the Terminal. These observations do not establish live grant retirement,
supervised compiler admission or authorization to execute compiler output.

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
