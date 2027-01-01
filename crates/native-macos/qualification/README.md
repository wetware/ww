# Serial macOS qualification

This developer harness runs one trusted disposable transaction. It requires
an Apple silicon Mac, Python 3.11 or newer, the signed [launcher](../README.md),
the matching [boot set](../assets/README.md#local-packaging-fixture), original
prepared archives and a separately verified Host test executable. No daemon,
system install or customer Python dependency. The harness is outside the
ordinary build. Never point it at private application data. The trial records
**complete private RPC payloads**, including the authority source archive.

Run offline negative controls and relay tests without a VM from this directory.

```sh
python3 -B -m unittest -v
```

## Inputs

Use a private working directory and trusted canonical absolute paths. Verify
the review scope, source revision, target, private bindings, supervisor runtime
features, archive identities and both ELF pins. Match the bytes packaged into
the guest to the ordinary Linux pair. Check the compressed and expanded pins
and signer policy before running the [doctor](../README.md#doctor).
Keep the approved bytes protected against modification throughout the trial.

Create a separate JSON profile for each of Alpine, Alpine with the FD observer,
and Rust bookworm. Use independently approved digests, never inferred pins from
the package under test. Pass the approved SHA-256 of the entire profile
separately. Fields with digest values are 64 lowercase hexadecimal digits.

| Field | Value |
|---|---|
| `revision`, `host` | Full Host commit and test executable SHA-256 |
| `vzlauncher`, `kernel`, `initramfs` | Digests of the three materialized files |
| `init`, `supervisor`, `adapter` | Digests of the three embedded executables |
| `image`, `reference`, `store` | `alpine` or `rust-bookworm`, exact prepared index reference and store.tar digest |
| `fds` | JSON true for `--observe-fds`, false for `--observe` |
| `domain` | Host-assigned 64-digit lowercase hexadecimal trust domain |
| `bundle`, `job`, `context` | For authority, digests of SHA256SUMS, job.json and context.tar |

Use the same existing 0700 state directory for all launchers. Set `OCI` to
the protected parent of `alpine/store.tar`, `rust-bookworm/store.tar` and
`authority/`. The driver must support the private two-party test and the
console and reservation formats checked in `audit.py`. Each run creates a
**new** output directory under private scratch. Never reuse a previous path.

```sh
python3 -B run.py "$CASE" "$PROFILE_SHA256" "$PROFILE" "$HOST_TEST" \
    "$BOOT" "$OCI" "$STATE" "$NEW_TRIAL"
```

Run serially. Check each outcome and preserve failures before continuing.
Keep at least 4 GiB available before every admission.

| Cases in order | Checks |
|---|---|
| `exit` | Original Alpine ownership, binary output and exit 23 |
| `wrong-user`, `wrong-args`, `wrong-image`, `withheld` | No dispatch, wait or guest activity |
| `kill`, `release`, `timeout` | Owner loss, private wait, deadlines and descendant cleanup |
| `clean-refusal`, `streams` | Pre-creation refusal, spent grant, stream close and blocked write |
| `caller-gone`, `forced-io` | FD observer only. Two pending reads and a blocked write. Keep cancellation and answer accounting on hold |
| `isolation-a`, `isolation-b` | Same-Cell marker across subprocesses, absent on the next boot |
| `cargo`, `authority` | Rust toolchain, offline builds, unchanged and edited results |

`audit.py` also requires each archive verification event in an active case to
record the supervisor's exact census. Alpine requires 520 paths with owners
`{(0, 0), (0, 42)}`. Rust bookworm requires 27,841 paths with the eight
numeric owner pairs, 16 set-ID modes and five hard-link groups. Each of the
two attempts in `clean-refusal` must record the Alpine census. Missing,
duplicate or altered records fail the audit.

The authority reference uses public revision `51189d4b223461250deb17234fedf57d43970264`.
Check the previously authenticated job, source inventory and exact edit before
acceptance. Require 166/0/1 compilation notices, 65/65/66 tests and three
matching executable hashes. The Host checks source and lock transitions.
The independent checker compares all three reference hashes.

## Guard and evidence

The outer guard bounds staging to 30 seconds and the full worker to 180.
The relay has 140 seconds. The launcher allows 10 seconds to verified
readiness. Use 6,144 MiB and two vCPUs. Keep the 64 MiB Alpine, 1,536 MiB
Cargo and 2,304 MiB authority profiles. Charge for the entire archive even
when guest file-local cache advice succeeds. The worker applies process CPU
and file size limits. Physical footprint samples enforce 256 MiB worker,
7,168 MiB helper, 256 MiB launcher, 1,024 MiB Host and 8,192 MiB combined.
Sampling can miss short spikes and other processes. This fixture requires
exclusive control over VM launches during each new-helper census.

The relay creates separate private Unix stream sockets after `connected`.
The driver receives `WW_TEST_NATIVE_{SOCKET,CONTROL,CASE,STORE_TAR,SUPERVISOR_SHA256,ADAPTER_SHA256}`
and only for authority `WW_TEST_NATIVE_AUTHORITY`. It invokes
`native_cell_linux_supervisor --ignored --nocapture`. Wait for each R/B/I/Q
acknowledgment. Forward I 100 ms later only for caller-loss observations.
Hold the driver through draining. After Q either RPC EOF or draining can
arrive first. Require requested drain, guest stop, launcher wait with status
zero, relay exited event, both EOFs, Host assertions and independent helper
disappearance. No log synchronization.

Inspect `guard.json`, `staging.json`, `correlation.json` and `session/`.
The latter preserves raw logs, monotonic receipt times, physical samples,
control events and bounded segmented traces. `result.json` covers transport
only. A missing result or malformed diagnostic leaves the attempt unqualified.
Review raw private calls, replies, outstanding operations and final guest
census separately. Console timestamps cannot order cleanup against private
wait. A missing Return after Finish cannot establish destruction or accounting.
Neither helper exit nor an empty socket census closes those holds.
Keep all uncertain outcomes quarantined. No automatic retry.
