# Live policy Cell proof

The [native harness](../../policy_cell.rs) runs a test PID0, an ordinary
Rust policy Cell and an ordinary delegate Cell. The Host generation tests
use libp2p memory streams or authenticated TCP and QUIC loopback. The other tests
call native `Terminal.login` in process. Calls between Cells and the Host use the existing P3 transport.
A loopback server supplies read-only UnixFS blocks
and size metadata to `CidTree`. The test needs no Kubo daemon.

## Reproduce

From the repository root, use `capnp`, the pinned host Rust toolchain and
`nightly-2026-08-30` with `rust-src`. Set `WASI_SDK_PATH` to the extracted
WASI SDK 34.0 directory. Put `wasm-tools` 1.258.0 on `PATH` or set
`WASM_TOOLS` to its executable.

```sh
make std owner-policy policy-cell-probes
cargo test --locked -p wetware-authority
cargo test --locked --test policy_cell -- --include-ignored
```

The build validates three components under `target/policy-cell/`.
The integration command includes the Host registration and issuance tests.
The policy-exit case intentionally stops the policy with status 42. A passing
test confirms that login failed and PID0 stopped.

See [concurrent reauthentication](recovery.md) for the two-generation
workload, recovery schedules and resource measurements.

## Inbound admission

See [qualification results](admission.md) for the contention schedules,
eviction accounting, QUIC memory measurements and Terminal reservation limits.

The [memory tests](../../inbound_admission.rs) run without Wasm probes.
The [TCP and QUIC tests](../../policy_cell/tcp.rs) require the probes above. Use
the default connection, proof and login limits for qualification.

```sh
cargo test --locked -p libp2p-stream
cargo test --locked -p ww --test inbound_admission
cargo test --locked -p rpc --lib -- vat_listener::replacement_tests --nocapture
cargo test --locked -p ww --test policy_cell -- tcp_inbound_stream_admission --ignored --nocapture
cargo test --locked -p ww --test policy_cell -- sustained_stream_contention --ignored --nocapture
WW_TEST_CLIENTS=48 WW_TEST_RECOVERY=sync cargo test --locked -p ww --test policy_cell -- concurrent_reauthentication --ignored --nocapture
```

The TCP test runs one generation with the rotated policy on a disposable
Host. Each client pins the Host PeerId and signs each login. The test
stages streams serially, opens streams over established connections
together, then dials two fresh cohorts. Each fresh cohort finishes dialing
before opening streams. Compare transport failures with Host event 115.
The printed decision times exclude dialing. Staged times also exclude
stream opening. Each issued grant must open and read the expected Leaf.

The mixed phase stalls a raw listener, checks a signed Terminal login and
fills the remaining pending capacity with a second protocol. The test
sends 16 KiB on each of the 47 admitted streams of the second protocol.
A third stalled listener claims 31 slots. The test checks tail eviction, overflow,
deregistration, replacement, idle expiry and the final Host event counts.

`sustained_stream_contention` runs each transport separately. It keeps two
listeners stalled, 62 raw VAT connections open and one issued Terminal
session live. It offers 48 streams to each stalled listener per round
and checks a raw reply and a fresh signed login with a grant read. The
probes use established connections. Each trial spans multiple queue
deadlines. The test requires repeated saturation, eviction, expiration and
zero pending charges after listener teardown. The Host retires the epoch
before clients disconnect. The first grant must fail immediately and the
raw drivers must retain their charges until disconnect. All charges must
return to zero. Both loopback tests
compare the Host's accumulated discard events with its final counters. The reported
`pair_us` includes the slower of the two probes and RPC shutdown.

The memory recovery command separately exercises two generations and
the original synchronized workload. See the [admission contract](../../../doc/dependencies/libp2p-stream.md#inbound-admission).

## Stock PID0

Fast CI runs `python3 tests/test_owner_policy.py` on pull requests and
pushes to master. The script builds stock PID0, the owner policy and the
fixture components. It checks ceiling registration, native owner attribution
and login issuance through test PID0. A stock PID0 test changes the effective
`/bin` directory and then removes it across three generations on one Host.
It checks repeated grafts and retirement of the old session.
The script then starts an isolated offline Kubo
and checks five stock cases.
Run it from the repository root with `ipfs` on PATH.

The [stock boot tests](../../pid0_e2e/auth.rs) use a disposable Kubo daemon.
Set `WW_TEST_KUBO_ADDR` to its API address in `host:port` form.

```sh
make std owner-policy policy-cell-probes
cargo test --locked -p ww --test pid0_e2e -- rust_pid0_policy rust_pid0_requires_selected_policy_registration --include-ignored --test-threads=1
```

The [owner tests](../../pid0_e2e/owner.rs) use a disposable HOME and a
loopback port. The client derives the Host pin from the same persistent
identity that signs the login. Its transport uses a fresh key. The tests
check an owner Stat call, Runtime loading, an attenuated Executor and
successful child completion, denial of an unrelated key, zero signer
presentations on a pin mismatch and no Terminal when the policy is absent.
The Host refuses the retired protocol before signer presentation. On the
current protocol it rejects valid signatures for another Host, another
service or the legacy domain. A fresh proof for the intended Host succeeds
on a new connection. The proof binds the Host and service. It contains
no identifier for the individual transport connection.

The CLI tests invoke `ww auth check`, `ww stat` and `ww run` in separate
processes. The owner receives a live snapshot and executes `welcome`, a local
component, CID, `/ipfs/` files and directories, nested directories and an
`/ipns/` directory through the authenticated Terminal despite invalid legacy
command settings and without a client `IPFS_API` for Runtime loading. The owner
test also checks that missing commands and paths fail without fallback and that
an unrelated identity cannot authenticate. It exercises unset, empty,
Host-only, local-only, mixed, reversed and malformed `WW_PATH` configurations,
including local directories, directory CIDs, `/ipfs/` and `/ipns/` paths with
distinct same-name programs to prove precedence. The fixture Host runs once with
Bob's credential and once with an unenrolled credential. Bob can authenticate
but lacks `Stat` and execution authority. The policy denies the unenrolled
credential at login for both named and explicit command execution.

Run `python3 tests/test_owner_policy.py --cold-release` under the CPU limit
being qualified. This runs the same five cases with a release Host and an
empty compilation cache for each boot, independently of Fast CI's shared cache.

The fixture tests boot the packaged kernel with the policy mounted at
`/boot/auth.wasm` and a separate directory mounted at the root. The
ordinary policy Cell reads `etc/users` and `etc/mode` under `WW_ROOT`.
In the stock replacement test, `etc/priority` supplies one binary directory CID.
Alice receives Runtime with an empty path. Bob receives the priority directory
followed by the effective `/bin` directory and has no execution grant.
The [client fixture](../../policy_cell/client.rs) supplies two public IDs
and four public keys. These files belong to this example only.

The Cell checks the [stock grant](../../../doc/capabilities.md#stock-delegation)
and refuses readiness if the bootstrap contains `Identity` or lacks a
nonempty `peerId`. The client checks that each session reports the peer
ID of the connected Host. The Cell creates its own shared Service and
resolves the promised export after validating the grant. The normal case
enables the HTTP listener and checks `/status`. PID0 drains more than one
pipe buffer of policy output during setup.
Alice receives Stat and a writable Leaf. Bob can read Alice's value, but
`Leaf.write` returns `PermissionDenied`. In normal mode the policy receives
the issuer and withholds execution from both users. In general mode the same
policy grants Runtime to Alice, withholds it from Bob and denies the Host
principal. An unknown key receives no session.

Invalid Wasm, missing configuration, failed policy setup and the wrong
bootstrap interface all fail before readiness. Other cases trigger policy exit with status 42 or 0
while Alice holds a live session. PID0 exits with failure in both cases.

## Test PID0 capability graph

Each arrow shows the capabilities supplied to the recipient.

```text
Host → test PID0     root Membrane with private Registrar and pending-test Barrier
PID0 → policy        child Membrane with Stat, Service and pending-test Barrier
policy → PID0        PolicyService via system::serve and Process.bootstrap
PID0 → Host          PolicyService and optional ceiling via Registrar.install
client → Terminal    Signer for the login challenge
Terminal → policy    verified login public key and optional ExecutionIssuer
policy → Terminal    session Membrane on success, paired with a UserId
Terminal → Alice     session → Stat and Service → Leaf.read and Leaf.write
                     optional Runtime or image-bound Executor
Terminal → Bob       session → Service → Leaf.read
                     Runtime only in the shared execution test
harness → delegate   Bob's session as the entire child Membrane
delegate → harness   Delegate.check → Bob's restricted Leaf
```

The root graft supplies peer metadata, Stat, Runtime, Authority, stream
and vat listeners and dialers, Finder and Announcer. Only the Host
generation tests supply a Host signer to PID0. Neither harness supplies
HTTP capabilities. PID0 creates the shared Service and retains the policy
Process. The harness uses its own Runtime to spawn
the delegate and retains that Process. Neither ordinary Cell receives
Runtime, Authority, network or routing capabilities at bootstrap. Both
receive peer metadata on graft. The Barrier enters the policy only in
the pending test.

Test PID0 loads `/boot/auth.wasm` from the fixture image. It passes public
fixture IDs, login keys and a test mode as arguments. The policy signals
readiness on stdout after its graft succeeds. PID0 registers the export
from that specific Process before returning from initialization. The
Host waits for committed PID0 readiness. The registrar rejects a missing
policy, reuse and stale epochs. Only PID0 receives the registrar. The
Host trusts PID0 to select the correct Process. The stdout signal indicates
readiness and does not authenticate the Cell. Both harnesses use the
[private bootstrap schema](../../../src/kernel/registration.capnp).
The registrar calls `PolicyService.ready` on the same export that implements
`AuthPolicy`. A successful cast alone cannot satisfy the handshake.

Terminal sends the verified public key to `AuthPolicy.authorize`.
Only the execution tests enable a private `ExecutionIssuer` on this call.
The policy selects an identity and a live session. The Host checks the
[canonical ID](../../../doc/capabilities.md#portable-user-identity) and
applies recursive epoch checks. The login client receives no identity
assertion. A test proxy checks the expected binding on selected replies
before forwarding the decision to Terminal. Session grafts expose only
the fields listed above. No issuer, registrar or policy export
enters the session. The public fixture data and the two user roles
define no production configuration format.

## What the proof checks

- The [Host generation test](../../policy_cell/stock.rs) selects
  `/boot/kernel.wasm` from the effective FHS. With no `/boot/auth.wasm`,
  PID0 receives no registrar and the Host leaves the user Terminal unbound.
  With the file present, missing or invalid registration must fail startup.
  After a valid registration, Alice signs in through the Host listener.
  Alice's second login writes a marker to the shared Leaf and waits inside
  the policy. Bob's login then stops the policy. Neither login receives a
  session. The Host closes all three streams while both swarms are live.
  The test checks the retained Stat and Leaf, verifies readiness is clear
  and reacquires the protocol before executor teardown.
- `stock::login_commits_only_policy_selected_execution` boots the Host four times.
  Test PID0 registers a general ceiling on the first boot. On the second
  boot it registers only the CID of the [test command](../counted-start-component.wat)
  and passes the command bytes to the policy. The policy checks that the
  restricted issuer rejects a Runtime request and other bytes. In both
  cases the policy verifies that the pending grant rejects calls before
  it returns Alice's decision. Alice loads the command through Runtime or
  receives the image-bound Executor as the `command` export. The client
  checks the CID, spawns the command and verifies its instance ID length
  and zero exit status. On the third boot PID0 registers a general ceiling
  with one lifetime fuel unit. The same policy grants Runtime. The client
  requests `u64::MAX` through `withLimits`. The test checks exit status 1
  and observes lifetime fuel exhaustion. Bob receives no execution
  authority on those three boots. On the fourth boot both of Alice’s credentials
  and Bob log in concurrently. Each session loads the same command through
  Runtime. Bob still lacks Stat. The three spawns return distinct instance
  IDs. On each boot an unknown key receives no session. Advancing the epoch
  invalidates all retained Executors and sessions while both swarms remain live.
- Two keys resolve to Alice. A separate boot with the replacement key
  preserves Alice's ID and denies the removed key. Unknown credentials
  and malformed IDs produce no session.
- Bob observes Alice's writes. The policy omits Stat and wraps Service
  with `membrane_with_guarded_handoff`. The guard follows the Leaf returned
  by `Service.open`. Writes fail directly, inside the delegate and after the
  delegate returns the Leaf. Alice verifies the shared value stayed intact.
- A barrier advances the epoch while authorization is pending. The old
  decision cannot commit. A separate test checks that an epoch change
  invalidates an issued session and direct and delegated references.
- Failed startup blocks readiness. PID0 waits on the policy Process.
  When Bob's login triggers policy exit, that login fails and PID0 exits.
  The fixture clears readiness and retires the epoch at PID0 exit or
  cancellation. Alice's retained Stat fails before harness teardown.
  Native adapter tests cover missing fields, a disconnected service and
  a policy deadline.

These tests exercise native Host selection and independent login credentials
through the CLI on one running Host, including explicit addresses, named
profiles, bare PeerIDs, offline routing failures and wrong Host identities.
See [the CLI reference](../../../doc/cli.md#host-selection-and-profiles).
Native launcher tests check the administrative owner, which the Process
interface does not expose.

## Native restricted-lending reference mode

The same Rust policy binary is a reference replacement policy for restricted
Native Cell lending. Stock PID0 starts it as `/boot/auth.wasm`, reads
`$WW_ROOT/etc/users` and `$WW_ROOT/etc/mode`, and forwards the operator
selection as `WW_NATIVE_PROFILE=<route>:<manifest-hex>`.

`etc/users` keeps the fixture's two canonical `UserId` values and four public
login keys. Mode `native` gives keys 3 and 4 (Alice's `UserId`) the prepared
container grant, gives key 5 (Bob) an authenticated session without execution,
and denies key 6. Mode `native-swapped` removes key 3, leaves key 4
authenticated without execution, gives key 5 (Bob) the container grant, and
denies key 6. The route selects the capability:

- `runtime` requests a `Runtime` scope with `containers.only[1]` for the exact
  manifest and `linux/arm64`, and omits the `wasm` selection.
- `direct` and `once` request an image-bound `Executor` from
  `ExecutionIssuer.executor`, set `single_use` for `once`, and export it as
  `command.executor` in the session.

The policy awaits issuance before returning. The Host binds the committed
`UserId` at login and retires grants with the epoch. Unknown keys and other
mode pairings fail closed. This fixture uses test keys and is not a production
configuration format.

The fixture also supplies `Runtime.pull` roles without exposing a separate
acquisition capability. Modes `pull` and `pull-swapped` issue only a Runtime
with `acquireWasm`/`acquireContainers` and no prepared native execution:

- `pull` gives keys 3 and 4 (Alice's `UserId`) the Runtime plus Stat and
  Service, gives key 5 (Bob) an authenticated read-only Service session without
  Runtime, and denies key 6.
- `pull-swapped` removes key 3, gives key 4 only an authenticated read-only
  Service session, gives key 5 (Bob) the Runtime plus Stat and Service, and
  denies key 6.

Modes `native-pull` and `native-swapped-pull` combine the prepared native
execution role with an independent pull role. `native-pull` gives keys 3 and 4
the prepared native grant without pull rights and gives key 5 (Bob) a Runtime
with both acquisition flags. `native-swapped-pull` removes key 3, gives key 4
only the pull Runtime, and gives key 5 (Bob) the prepared native grant without
pull rights. A pull Runtime requests `containers.any` with
`acquireContainers`; a prepared exact container grant leaves both acquisition
flags false.

The ignored tests in
[the stock Host tests](../../pid0_e2e/auth/runtime_pull.rs) qualify the stock
owner policy, the restricted pull roles, and the runtime and direct prepared
routes with signed IPNS policy replacement. Set
`WW_TEST_NATIVE_PROFILE_RUNTIME` and `WW_TEST_NATIVE_PROFILE_DIRECT` to
disposable operator profiles using observer Alpine assets and
`WW_TEST_KUBO_ADDR` to an isolated Kubo instance. The tests also check local
and remote acquisition identity, distinct portable OCI root and selected
manifest identities, exact prepared `resolvedContainer` metadata,
manifest-bound derived Executor identity, receipt identity fields, cache
reuse, independent per-user denial, epoch retirement, retained Process
cleanup and the second principal after replacement.

The ignored test
`stock_auth::rust_pid0_native_restricted_two_principals` in
[the stock Host tests](../../pid0_e2e/auth.rs) qualifies direct and runtime
operation through a stock Host with `--native-profile` and signed IPNS policy
replacement. Set `WW_TEST_NATIVE_PROFILE` to a disposable operator profile
using observer Alpine assets and `WW_TEST_KUBO_ADDR` to an isolated Kubo
instance. The test checks successful execution, stable `UserId` attribution in
receipts, independent per-user denial, epoch retirement, cleanup and the second
principal after replacement.
