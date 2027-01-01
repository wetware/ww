# Native Cells on Linux arm64

This crate implements a private execution endpoint for one trusted, disposable
integration session. Keep the supervisor, adapter, session stream and prepared
store under operator control. The Host owns authorization. Do not expose this
endpoint to users or run untrusted images.

## Multi-owner prepared stores

The trusted launcher selects a prepared Linux arm64 archive with an exact
image reference and a separate lowercase SHA-256 pin. Keep the approved pin
outside the share. Supply the original `store.tar` under `--store`. The Host must
check the returned index, manifest, config, platform and adapter before use.
The archive profile reports the descriptor's store-relative `rootfs`.
That string grants no filesystem access.

* On ordinary Linux use `launcher::launch_prepared(&config, store_sha256)`.
  Run as a non-root account in a writable cgroup v2 delegation with CPU,
  memory and pids already enabled. Pass the absolute delegated path below
  `/sys/fs/cgroup`. The process must have permission to move tasks into
  child cgroups. Provide a private executable state filesystem.
* In a dedicated disposable Linux guest, mount the share read-only. Add
  `--store-sha256 "$pin"` to the PID 1 invocation below. PID 1 owns the
  guest kernel's ID space. Reserve IDs 0 through 65535 exclusively for the
  guest. Never attach a writable host directory. The guest needs no mapping
  helpers or subordinate-ID files. The archive pin is a supervisor argument,
  independent of how the trusted guest launcher provisions it.

### Mapping and operator requirements

Use an existing system-managed `/usr/bin/unshare` with
[`--map-auto --map-root-user`](https://man7.org/linux/man-pages/man1/unshare.1.html)
and functional `/usr/bin/newuidmap` and `/usr/bin/newgidmap` helpers.
On Debian and Ubuntu the helpers come from `uidmap`. A system administrator
must provision privileged helpers and private, nonoverlapping ranges in
`/etc/subuid` and `/etc/subgid`. Reserve 65536 consecutive subordinate
UIDs and GIDs in the first matching ranges. Keep both ranges disjoint from
real accounts and groups. Host policy must allow these helpers, unprivileged
user namespaces, nesting, clearing supplementary groups inside the delegated
namespace, tmpfs mounts and the kernel features below. No automatic setup
or privilege escalation fallback exists. The Rust dependency `tar`
uses no native archive library. Keep the existing static libseccomp build.

The outer namespace maps ID zero to the caller's UID and primary GID.
The helpers map the other IDs to subordinate ranges. The supervisor checks
both maps cover 0 through 65535 and clears supplementary groups.

Each [nested namespace](https://man7.org/linux/man-pages/man7/user_namespaces.7.html)
maps exactly those IDs to the same parent IDs. Linux requires each child
extent to fit in one parent extent. For a split parent map, the supervisor
creates a fresh user namespace, denies changes to supplementary groups and
writes separate UID and GID maps along their respective parent boundaries.
For example, the caller occupies ID 0 and subordinates occupy 1 through
65535. A short-lived child holds the namespace until the supervisor opens
its descriptor. The supervisor reaps the child and passes the descriptor
path to upstream Youki. No nested host mapping helper is needed. With
contiguous parent ranges, including guest PID 1, Youki writes one identity
extent. The adapter rejects gaps, translated IDs and extra IDs in both maps.

### Filesystem and execution profile

The supervisor authenticates the complete archive before parsing it and
retains those bytes for the session. Use the prepared ustar format with
parents before children and regular files before hard links. The bounds are
1792 MiB per archive, 192 MiB per file and 32768 headers total. Count the
three layout directories and the descriptor. Limit the descriptor to 1 MiB.
Only the default image user (`User: null`) and ordinary adapter are supported. Supply explicit
absolute argv and cwd. Host overrides take precedence over image environment
defaults. This interface does not interpret image entrypoints or commands.

Each Cell gets a fresh Linux tmpfs limited to 2560 MiB and 131072 inodes.
Materialization preserves hard-link identity across writes. The supervisor
sets ownership before modes, then checks every prepared node's type, numeric
ownership, mode, mtime, contents or link target, and hard-link groups.
It adds runtime mount targets and mounts private filesystems over paths
including `/dev`, `/proc`, `/sys` and `/tmp`. Reserve `/opt/ww` for the
adapter. Only the prepared format's metadata is supported. A successful wait
includes unmounting and removing the private root.

The workload runs as Cell UID and GID zero. The adapter checks both maps,
empty supplementary groups, all five empty capability sets, a seccomp filter,
`no_new_privs` and a `nosuid,nodev` root before exec. The archive profile
preserves set-ID modes while suppressing their [effects on exec](https://man7.org/linux/man-pages/man2/execve.2.html).
It denies `clone(CLONE_NEWUSER)` in addition to `unshare` and `setns`.
It returns `ENOSYS` for `clone3` so libc can retry thread creation with
filtered `clone`. The workload can still edit files owned by namespace root.

Budget memory outside the workload cgroup for the archive, materialization,
verification and guest kernel. These costs precede workload accounting and
the wall timer. Enforce an independent outer memory limit and deadline.
Reserve sufficient guest RAM for the snapshot and build. This trusted profile
does not qualify hostile images, shared-tenancy isolation or crash recovery.

## Private transport

Linux callers pass absolute paths and an empty, private mode 0700 state
directory. The launcher clears the environment, passes a connected Unix
stream on fd 3 and marks other descriptors close-on-exec. Keep the handle
on a blocking worker, including through cancellation. Transfer the stream
once with `take_stream`. On completion or loss of the async owner, the worker
calls `shutdown` and checks the exit status. Dropping the handle waits for
cleanup but loses the result. A cancelled caller has no proof of cleanup.

The guest boots the same artifact as PID 1 with the following arguments.
Set `pin` to the approved lowercase SHA-256 of the entire archive.
Set `image` to the authorized repository and index digest.

```sh
exec /bin/ww-native-supervisor serve --store /store --store-sha256 "$pin" \
  --image "$image" --cell-binary /bin/native-cell --state-dir /run/ww-native \
  --cgroup-base / --vsock-port 1024 --poweroff-on-exit
```

Isolate the single unauthenticated vsock connection to the trusted Host.
PID 1 mounts runtime filesystems, enables missing controllers and reaps
children. The guest launcher owns boot, transport access, teardown and
power state verification. Verify the pair embedded in the final guest.
Preserve raw `ww-exit` records separately from public output.

Both transports bootstrap the private `NativeExecutor` defined in
`capnp/native.capnp`. The Host must verify executable pins before launch.
The supervisor checks the archive pin before parsing. The adapter verifies
its execution profile and uses a separate status socket on Cell fd 3.
It marks that socket close-on-exec. A failed exec fails startup. A workload
that successfully executes and then exits 127 produces a normal wait result.
Ordinary commands receive no Membrane. The supervisor rejects host binds
and a supplied Membrane. `Process.bootstrap` reports no exported capability.

The supervisor uses managed Cap'n Proto teardown for its private transport.
Client loss, SIGTERM/SIGINT, and driver completion initiate disconnect,
cancel pending method futures, release exported `Process` and `ByteStream`
capabilities, and join a live driver within a one-second grace window.
Shutdown still requires verified process cleanup; an outer worker join
proves terminalization even when the inner RPC result reports a transport
error. The supervisor never aborts a bare `RpcSystem`.

## Build the static pair

The root workspace contains the launcher and doctor. Only Linux builds
use their `libc` dependency. The root workspace excludes
`crates/native-supervisor/runtime`. Its independent workspace and lockfile
keep Youki and the static link out of default Host resolution. Run the
following commands at the repository root on a provisioned arm64 Linux
builder. Use separate writable build paths without whitespace.

* Use Rust 1.101.0 with the `aarch64-unknown-linux-musl` standard library,
  musl-gcc, binutils, Linux UAPI headers, Cap'n Proto 1.0.1 and a prepared
  Cargo cache. The build script performs an offline locked build. An approved
  online builder can populate an empty cache with `cargo fetch --locked`
  from the runtime directory.
* Supply static libseccomp 2.5.5 for musl. The optional
  `scripts/build-libseccomp-musl.sh` downloads the release tarball, checks
  its SHA-256 and builds in scratch space using curl, tar, configure and make.
  Run it in an empty build directory. It expects Debian arm64 headers at
  `/usr/include/{linux,asm-generic}` and `/usr/include/aarch64-linux-gnu/asm`.
  It writes `third_party/musl-libs/libseccomp.a` without installation.
* Keep the lockfile's upstream Youki `75e71b2c` with the v2 and libseccomp
  features and Wetware Cap'n Proto `25261268` patches. The build generates
  native, system, auth, routing and HTTP bindings from this checkout.

```sh
set -eu
component="$PWD/crates/native-supervisor"
export CARGO_TARGET_DIR="${BUILD:?absolute build directory}/target"
export MUSL_LIBS="${BUILD}/third_party/musl-libs"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
"$component/scripts/build-runtime.sh"
release="$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release"
mkdir -m 700 "$BUILD/bin"
cp "$release/ww-native-supervisor" "$release/native-cell" \
   "$release/examples/qualification" "$BUILD/bin/"
(cd "$BUILD/bin" && sha256sum ww-native-supervisor native-cell qualification > BIN.sha256)
```

Keep the qualification client outside the guest and any distribution.
Record the source revision, both locks, schemas, toolchains, native library
inputs and output receipts. Repeat in a fresh target and compare SHA-256
before accepting an artifact. Verify the receipt independently before use.
The offline build alone makes no cross-toolchain reproducibility claim.

Before redistribution, review the complete dependency and native link
inventory, notices, corresponding sources and relinking materials for
static libseccomp. Review guest kernel, firmware and image rights separately.
Sign and verify artifacts through the release process. The private fixture
inputs and local receipts grant no distribution or activation approval.

## Test boundaries

Run ordinary launcher tests at the workspace root. Runtime tests and strict
Clippy checks use the separate manifest on the Linux builder. Retain the
build variables above. The release script sets path remapping for the pair.
Use an independent test target to avoid overwriting the accepted pair.

```sh
python3 -B crates/native-supervisor/runtime/tests/test_qualify.py
cargo test --locked --offline -p native-supervisor
cargo clippy --locked --offline -p native-supervisor --all-targets -- -D warnings
export CARGO_TARGET_DIR="$BUILD/test-target"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=musl-gcc
export RUSTFLAGS="-L native=$MUSL_LIBS"
manifest="$component/runtime/Cargo.toml"
target=aarch64-unknown-linux-musl
cargo test --locked --offline --manifest-path "$manifest" --release --target "$target"
cargo clippy --locked --offline --manifest-path "$manifest" --target "$target" --all-targets -- -D warnings
```

Run the following integration checks only in a disposable, provisioned
Linux environment. Supply the absolute directory `STORES` with
`alpine/{descriptor.json,store.tar}`, `rust-bookworm/{descriptor.json,store.tar}`
and the authenticated `authority` fixture. Use the ordinary account's
existing delegated path in `DELEGATION`. Run serially in an otherwise idle
delegation. The supervisor must run in a separate leaf from the Cell
cgroups. Keep the operator-owned binaries, inputs and all ancestors
protected throughout. Stop and quarantine on any uncertainty.

```sh
export WW_TEST_ARCHIVES="$STORES" WW_TEST_STORE="$STORES/alpine"
export DELEGATION
export WW_TEST_CGROUP="$DELEGATION"
export WW_TEST_SUPERVISOR="$BUILD/bin/ww-native-supervisor"
export WW_TEST_ADAPTER="$BUILD/bin/native-cell"
cargo run --locked --offline -p native-supervisor --example prerequisites -- "$DELEGATION"
cargo test --locked --offline --manifest-path "$manifest" --release --target "$target" \
  --bin ww-native-supervisor -- --ignored --nocapture
cargo test --locked --offline --manifest-path "$manifest" --release --target "$target" \
  --test process -- --ignored --nocapture
```

The Process test deliberately reuses a backend to detect leaks between jobs.
It exercises last-owner loss with and without a wait, including outstanding
stdio requests. It compares supervisor descriptor counts after each round.
It checks active descendants and per-job state after disconnect and SIGTERM.
Run on a system where the launcher can enumerate its child's `/proc/PID/fd`.
The two-party stream unit test separately observes operation ownership.
A dispatch barrier alone cannot prove that a server future polled a pipe.

For startup fault injection, apply `runtime/tests/startup.patch` with
`git apply` from the root of a separate disposable source copy. Build only
the patched `ww-native-supervisor` in its own target. Repeat the Process
test from the original source with `WW_TEST_STARTUP_FAULTS=1` and
`WW_TEST_SUPERVISOR` pointing to the patched executable. Keep the ordinary
adapter. Never stage the patched executable in the integration bundle.
The suite injects exec, verification, save and delete failures. It checks
partial creation, cancellation and disconnect, including refusal to reuse
an uncertain slot.

Run workload probes with Python 3.11 or later from private empty scratch
space on an executable filesystem. Use an outer resource guard and deadline.
Each invocation saves observations and raw termination data. The observer
samples the live mount, workload PIDs and effective controller limits.
It verifies disappearance of observed PIDs, cgroup and state. Preserve a
separate outer census to detect descendants missed by sampling.

```sh
cd "$BUILD"
for case_name in alpine rust-bookworm authority; do
    timeout -k 15 210 python3 "$component/runtime/tests/qualify.py" \
      "$case_name" "$STORES" --bundle "$BUILD/bin"
done
```

Use `--verify-only` instead of `--bundle DIR` to validate inputs offline.
Use `--result DIR` to check a saved workload result. The Alpine probe checks
that original `/etc/shadow` retains `0:42` and mode `0640`. The Rust probe
checks all eight original numeric owners, hard-link identity and the namespace
syscall dispositions. Both shell probes fail on the first mismatch. The
saved-result checker requires every expected owner line, so a `0:0`
single-ID derivative cannot satisfy these pins. The Rust probe checks
cold, unchanged and edited builds in one Cell. The authority job checks
65/65/66 tests and compares all three executable hashes with the authenticated
reference. Guest qualification separately requires serial boot, transport,
Host admission, device isolation, outer resource measurements, shutdown
and absence of leaked helpers. Linux results cannot establish those facts.

## Kernel and isolation limits

Use cgroup v2 with cpu, memory and pids already enabled below a writable
delegation, swap accounting, CPU bandwidth control and `cgroup.kill`.
Before archive admission, the supervisor creates an empty probe cgroup under
the delegated base. The probe requires `cgroup.procs`, `cgroup.events`,
`cgroup.kill`, `memory.max`, `memory.swap.max`, `pids.max` and `cpu.max`.
It writes `1` to the probe's `cgroup.kill` and checks that the probe remains
empty. Missing controls or a failed operation refuse startup.
Require unprivileged user namespaces, PID, network, IPC, UTS, mount and
cgroup namespaces, tmpfs with xattrs, procfs, sysfs, devpts,
seccomp filters, Unix sockets, epoll, `openat2` and `close_range` with
CLOEXEC. The guest also needs virtio-vsock and its selected store transport.
Absolute OCI cgroup paths select the upstream v2 manager without systemd.
Ordinary Linux requires neither a container daemon nor a virtual machine.

The ARM64 seccomp deny list is local policy derived from the reviewed profile.
It permits unlisted calls. The build omits the BPF device controller.
Private device mounts, empty capabilities and no-new-privileges still require
independent isolation review. Review static libseccomp licensing before
distribution. The supervisor arms the wall timer before verification and Youki start.
The timer runs on the same reactor as synchronous startup work.
The Host needs an independent deadline for stalls and unexpected death.
Treat an RPC error, failed cleanup, forced exit or lost supervisor as
uncertain. Quarantine the state and delegation until verified empty.
There is no crash recovery service or persistent workspace support.

## Private spawn results and slot reuse

By default, startup refusal fails the RPC. A Host that understands the v2
result can set `acceptCleanRefusal`. Check response presence before decoding.

* A normal reply contains a Process and a 32-byte instance ID. Keep the
  reservation until a successful wait. Kill acknowledges a request only.
* A reply with only `cleanRefusal` reports a failed spawn and permits the
  Host to release the backend slot. The reason is diagnostic text. Turn
  the refusal into a public error. A spent single-use grant stays spent.
* A broken RPC, generic error, timeout, mixed result or missing field cannot
  confirm cleanup. Quarantine that reservation. Never parse an error string
  to reclaim capacity.

The supervisor reserves admission before allocating the Cell root. A partial
create without a tracked init quarantines the session, even if best-effort
removal succeeds. After create, the reaper and cleanup task own the init
before cgroup verification and start. Startup errors request termination
and wait for cleanup. Only the reaper records an exit. Only verified empty
membership, deletion, normal unmount and absence of per-job state allow
the supervisor to reuse the slot. Closing a stream cancels pending I/O
without awaiting any I/O lock. A write can already have delivered a prefix.

### Caller loss and transport retirement

Use a fresh private connection per Host transaction. The following events
have different meanings.

* A completed read or write returns a result. Dropping a pending request
  abandons the result. Cancellation cannot undo an earlier partial write.
* In the pinned Rust RPC implementation, dropping the last question reference
  sends Finish on a live connection. The peer can drop the call's completion
  promise and pipeline. Other owners may still hold work. Check operation
  destruction independently from closure of the stream endpoint.
* The caller does not need a reply to observe its own abandonment. This does
  not release an outstanding question ID. With `capnp-rpc` at `25261268`,
  a question awaiting Return and an answer that received Finish can remain
  in their tables after the application future drops. A late Return or
  destruction of the connection state can retire those entries. Drop all
  capabilities, stop the transport and join the drivers. Socket closure
  alone does not establish that the connection state was destroyed.
* The supervisor tracks init exit, cgroup drain and deletion separately.
  The Host must observe the wait or clean refusal described above. Keep
  launcher resources until child wait. Independently verify state, process
  and cgroup removal after a failure. Never infer cleanup from a missing peer.

Repeated abandoned requests can grow the tables within one connection.
The fresh-connection tests do not establish a bound for unrestricted
traffic, public RPC sessions or pooled backends.

## Linux prerequisite diagnostics

Use `native_protocol::doctor::check(delegation, functional)` from the launcher.
Run the functional probe as the launching account on a
blocking worker with an external timeout. It runs short-lived user namespaces
using util-linux and the existing OS helpers. The example `prerequisites`
prints tab-separated finding codes and messages. Supply an absolute cgroup
path relative to the unified mount. Treat unreadable account files as
unverified, including when a separate identity service manages ranges.

An empty list does not prove range exclusivity, helper authorization under
all policies, cgroup write access, or mount and teardown support. Keep the
launch-time map checks and effective resource checks. No probe grants
authority or configures the machine.

## Private termination diagnostics

For a prepared session call `launcher::launch_prepared_observed` with a
connected Unix datagram socket. Keep the receiving socket private to the Host.
Ordinary launch without a socket disables reporting. Guest reporting uses
the private console. Do not send records over the public RPC interface.

Each tracked Cell can produce one best-effort JSON record, version 1. Match
`instance` to the 32-byte instance ID encoded as lowercase hex. The supervisor
records its init PID, raw wait status, exit code or signal, selected wait
branch, wall budget and elapsed times in microseconds from arming. Compare
`trace.admission` with `before_delete` for cgroup memory events, peak,
ceiling, CPU and pids counters. Missing values mean unavailable evidence.
`first_kill` and `after_reap` record the first action in each phase.
`cleanup_kill` records descendant cleanup separately. A successful action
does not identify the cause of death. A local OOM event does not identify
the victim. An absent, truncated or dropped record leaves the cause unknown.

The supervisor samples counters before deletion. It sets `cleanup_verified`
to true only after successful termination verification and deletion. The
registry keeps the slot through the diagnostic attempt. A failed cleanup
retains the slot. A failure before tracking init can have no wait record.
For new successful qualification runs require Boolean true, a matching
instance, wait status and independent teardown evidence. Older records
without this field supply termination evidence only.

The private record limit is 4096 JSON bytes, excluding the guest prefix
and newline. `counters_omitted` marks omitted counter fields. The guest
resumes partial writes and yields on interruption or backpressure. Its
25 ms cooperative retry budget cannot preempt synchronous console calls
or a series of short successful writes. Keep an external watchdog and
preserve partial lines. Delivery has no acknowledgement.

The public exit code remains 137 both for `exit(137)` and for SIGKILL.
Rely on a completed wait or verified clean refusal for slot reuse. Keep
uncertain sessions quarantined even when a termination record arrives.

PID 1 can advise eviction of its private prepared archive after reading it.
Ignored or failed advice leaves verification and execution unchanged. Budget
for the full archive, page cache, materialization and execution independently.
