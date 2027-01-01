# Apple silicon Native Cells

This backend boots one fresh diskless Linux guest per transaction. A stable
private state directory serializes VMs within one trust domain.
It has no network interface, distribution, translation layer or persistent
daemon. The Swift launcher uses Virtualization.framework directly. Only the
launcher needs the virtualization entitlement. The Host owns policy and
Cap'n Proto RPC. These standalone components do not activate native execution.

## Integration boundary

Client-only installations skip every step below. Do not fetch guest files,
run the launcher or create a VM on that path. The Swift build and both
locked Rust workspaces are independent of ordinary Wasm builds. Only the
Host can select a prepared image, authorize the complete boot set and issue
a single-use grant. No public registration, fallback or acquisition is
provided here. Use [the guarded driver](qualification/README.md) for trusted
local qualification. Independent Linux supervisor builds supply the **same**
ARM64 supervisor and adapter bytes used on Linux.

## Building the components

1. Build or obtain the pinned [ARM64 kernel](kernel/README.md).
2. Construct the [initramfs](guest/README.md) with the verified Linux release
   of the supervisor and adapter. Verify both executables after packing.
   The guest switches to tmpfs and execs the same PID 1 that Linux ships.
3. For development, run the following command from the repository root.
   Supply an existing private output directory on Apple silicon.

   ```sh
   crates/native-macos/launcher/build.sh "$OUT/vzlauncher"
   ```

   The script uses the Swift compiler and applies an ad-hoc hardened runtime
   signature. Distribution requires separate signing, notarization and
   standard-account tests on a Mac with no developer tools.
   The development build targets arm64 macOS 12 or later and requires the
   Apple SDK, Swift, codesign and Virtualization.framework. A deployment
   target does not establish support on every OS release.
4. Sign before hashing. Stage the signed executable, compressed kernel
   and compressed initramfs through authenticated FHS. The optional [asset library](assets/README.md)
   checks lengths and digests, expands both files and restores execute
   permissions on a private copy. A client-only Host skips acquisition and
   materialization. The installer and Host still need to select approved pins.

## Doctor

After materialization, compare the exact signed launcher bytes and length
against the approved pin, verify the signature and check the entitlement.
For development, use a protected canonical path and an independently
approved digest. Verify the signing identity separately for distribution.
Never run a program from an arbitrary overlay to discover its identity.

```sh
set -eu
launcher="$BOOT/vzlauncher"
test "$(stat -f %z "$launcher")" = "$LAUNCHER_BYTES"
actual=$(shasum -a 256 < "$launcher")
test "${actual%% *}" = "$LAUNCHER_SHA256"
codesign --verify --strict "$launcher"
codesign -d --entitlements - --xml "$launcher" | python3 -c '
import plistlib, sys
if plistlib.loads(sys.stdin.buffer.read()) != {"com.apple.security.virtualization": True}:
    sys.exit("unexpected entitlements")
'
"$launcher" --doctor
```

Require only `com.apple.security.virtualization` set to true. Doctor checks
that entitlement and `VZVirtualMachine.isSupported`. Expect one stdout
JSON event `supported` with status 0. `rejected` exits 2. Treat other
results, missing files and a timeout as unavailable. No boot, image check,
guest download or policy change occurs.

## Private launcher protocol

Only trusted Host code supplies arguments. Protect absolute canonical paths
and their ancestors from mutation for the entire VM lifetime. Use one stable
0700 state directory per Host account. All launchers for that account must
share the same directory. The launcher holds an exclusive nonblocking lock
named by the 64 lowercase hex digits of the trust domain. Never remove lock
files while a launcher could hold one. A lock does not confer authority.

```text
vzlauncher --kernel PATH --initrd PATH --store DIR --image REPO@sha256:HEX
           --domain HEX --state DIR --rpc-fd 3
           [--idle-ms 30000] [--memory-mib 6144] [--cpus 2]
```

Pass a canonical private 0700 store directory containing only the original
single-link regular `store.tar` owned by this account with mode 0400.
The read-only share contains no Host credentials. Stage zero binds the
archive digest. No disk option, NIC, translation or balloon device exists.
The VM limit is two vCPUs and 6,144 MiB. Keep an independent Host deadline
and memory budget from before staging through teardown.

Pass a blocking, connected Unix stream endpoint on the indicated descriptor.
Keep its peer private. Use separate pipes for stdin and stdout. Drain stderr
as untrusted guest console output. The Host clears the environment and closes
inherited non-CLOEXEC descriptors other than this descriptor and the standard
streams before exec. Close unused descriptors immediately.
The launcher forwards bytes between this stream and guest vsock port 1024.
The Host must never expose the private supervisor capability to a caller.

stdout carries newline-delimited JSON with `event`, `reason` and monotonic
`ms` since launcher initialization. Wait for `starting`, `started`, then
`connected`. The latter establishes transport only. On the stream, issue
`image()` and check the approved identity, platform, manifest, config,
adapter digest and wall-limit support before acknowledging readiness.
Reject missing fields. Write single bytes to stdin without line endings.

| Byte | Precondition | Result |
| --- | --- | --- |
| R | Connected and verified | `ready`, start idle timer |
| B | Ready | `busy`, cancel timer before dispatch |
| I | Busy and cleanup verified or no dispatch | `idle`, restart timer |
| Q | Ready or idle for expected shutdown | `draining`, request supervisor cleanup |
| F | Any live phase | Force stop and report failure |

Only one `B` is valid. Finish every stream and verify private wait for
each published process. A verified pre-creation refusal has no process.
Preserve spent authority. Control EOF, an ambiguous refusal or unresolved
cleanup requires failure and quarantine. Do not reopen an idle transaction.

Serialize reservations. Wait for `busy` before dispatch. If idle shutdown
wins the race, start a fresh guest after teardown and recheck admission.
Keep the RPC driver alive until the launcher begins draining. Closing
the driver first can power off PID 1 while the launcher still considers the
VM busy. Use positive job limits and a Host liveness deadline while busy. The launcher
cannot detect a hung RPC with a live stream. The Host must terminate an
unresponsive launcher and retain uncertain resource charges.

The startup deadline covers transport and readiness for 10 seconds. An idle
timeout or shutdown closes the guest write side. Allow 12 seconds for the
supervisor's 10-second cleanup window and VM poweroff. Allow another 5 seconds
for forced termination. Recheck these bounds under load, especially during Rust archive verification. Loss of control
or RPC, signals, invalid transitions and unexpected stops fail the session.
Only an expected guest stop exits 0. Exit 2 indicates setup rejection.
Treat every other exit or missing terminal event as failure. Never interpret
a launcher exit as a workload exit or independent evidence of cleanup.

## Shipment gates

[Packaging](https://github.com/wetware/ww/issues/1381) requires actual
authenticated release metadata, license and redistribution review, signature
policy, Developer ID, notarization, quarantine and standard-account tests,
revocation, recovery, upgrade, rollback and removal. Prove a submitting Mac
does not acquire assets through the integrated installer and Host. Optional
signed-subset retrieval is in the [acquisition crate](acquisition/README.md);
the disposable installed-native profile fixture is
[qualify_native_install.py](assets/qualify_native_install.py). Neither wires
production trust, installer acquisition or activation.

[Isolation](https://github.com/wetware/ww/issues/1383) requires independent
review of peer authentication, grants, multi-ID mapping, seccomp and devices,
resource accounting and quotas, denial controls, crash and pressure recovery,
incomplete creation and cleanup, cancellation and pending RPC answer lifetimes.
Do not enable untrusted jobs or claim completion from VM shutdown alone.
Keep dirty shutdown, simultaneous trust domains and controlled root-package
comparisons separate from the single-transaction authority fixture.

## Focused tests

Use the component guides for Rust and archive tests. For real control tests
on an Apple silicon Mac, supply a trusted fixture and absolute canonical paths.

```sh
WW_VZ_TEST=1 WW_VZ_LAUNCHER="$OUT/vzlauncher" WW_VZ_KERNEL="$IMAGE" \
WW_VZ_INITRD="$OUT/initramfs.cpio" WW_VZ_STORE="$STORE" WW_VZ_IMAGE="$REF" \
python3 -B crates/native-macos/launcher/test_launcher.py -v
```

The tests simulate Host acknowledgements without spawning a workload.
Separately qualify RPC admission, binary streams, tree termination, memory
release and admission accounting through the shared supervisor before activation.
