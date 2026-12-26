# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

- Promote the qualified Survey v1 fixture into the production discovery Cell
  in `std/discovery`. The shared schema carries the packed `Packet` and
  `Advertisement` wire structs; the Cell uses production `Interfaces`,
  `Connectivity`, `Topic(Datagram)` and `CandidateSink` contracts with WASI
  randomness and monotonic clock timing. It preserves the ratified 0–20 ms
  startup jitter, active/passive scheduling, suppression, bounded retries,
  overload rejection, binary listen suffixes and lifecycle invariants. PID0
  composes one operator-selected `/boot/discovery.wasm` when present,
  forwards `discovery.interfaces`, `discovery.connectivity` and `WW_DISCOVER`
  through a narrow bootstrap membrane, and supervises the child. Production
  code remains inactive: stock FHS installations do not include the
  component, while Host event producers, native `CandidateSink` admission,
  scoped QUIC dialing, CLI/default activation and physical acceptance remain
  separate slices ([#1043](https://github.com/wetware/ww/issues/1043)).

- Run Fast P3 component tests in three matrix shards for direct pull
  requests while keeping one serial cache-producing job on base pushes under
  the existing `fast-p3` identity. Matrix/serial inventories and event
  validation fail closed, and pull request caches remain restore-only
  ([#1253](https://github.com/wetware/ww/issues/1253)).

- Retire legacy command publication, installer-generated welcome grants and
  `WW_EXECUTOR_FD`. `ww run`, `ww auth`, `ww stat` and `ww boot` authenticate
  through the active `/boot/auth.wasm` user Terminal and reject obsolete
  command-specific settings and files with actionable diagnostics while
  preserving existing state ([#1152](https://github.com/wetware/ww/issues/1152)).

- Install the bundled owner authorization policy at `/boot/auth.wasm` in signed
  FHS packages, and stop creating installer-generated command caller keys or
  welcome grants. Fresh personal installations use the single persistent
  `~/.ww/identity` with the authenticated user Terminal; custom or incompatible
  installed policies are preserved and refused fail closed
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- Promote the discovery interface schema and bindings: bounded listener
  suffixes, TCP/QUIC v1 candidate transports and a watchable Host-wide
  connectivity Boolean. CandidateSink uses a fresh interface ID instead of
  reusing the pre-transport interface. Listener-only updates preserve
  generations and grants. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add fixture-local Survey v1 protocol and ordinary P3 discovery Cell
  qualification. Packed Cap'n Proto carries request eligibility in the root
  data word with optional PeerID/transport suffixes. The Cell covers
  multi-interface snapshots, active/passive connectivity, overload counters
  and warnings, cancellation, epoch retirement and partition recovery. The
  provisional startup jitter default is the ratified 0–20 ms; the 0–14 ms
  and 5–20 ms variants remain comparison evidence. Stock discovery remains
  inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add a fixture-local Survey protocol and discovery Cell experiment with
  deterministic timing, suppression, bounded parsing and packed Cap'n Proto
  and compact framing. Ordinary P3 Cells exercise controlled and loopback
  multicast Topics. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Run the native Fast check jobs in parallel with the lockfiles admission
  job instead of serialized behind it. Every Rust build job keeps `--locked`
  enforcement, the fuzz lane verifies its workspace lockfile in-lane, and
  the Test gate still requires the full sweep
  ([#1252](https://github.com/wetware/ww/issues/1252)).

- Offer optional OS PATH setup in eligible interactive R3 installations with a
  default-Yes `[Y/n]` prompt. The prompt shows the exact destination file and
  proposed addition; a completed Enter or `y`/`yes` line accepts, while explicit
  refusal, unterminated/partial input, EOF, interruption, timeout and invalid
  responses leave shell files untouched.
  `WW_CONFIGURE_PATH=0` skips the prompt. It never configures `WW_PATH`
  ([#1028](https://github.com/wetware/ww/issues/1028)).

- Keep pull request Rust caches restore-only while branch pushes and release
  qualification continue saving shared base-branch caches
  ([#1253](https://github.com/wetware/ww/issues/1253)).

- Connect Linux and macOS interface observation to opt-in multicast grants.
  The Host withdraws retired grants before joining workers. Stock discovery
  remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add `Interfaces.watch` and a bounded Host capability server for discovery
  snapshots. Retiring a generation revokes its grants independently of
  snapshot reads. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Reuse compiled Wasmtime components within the Fast P3 Topic/Datagram
  integration step using an isolated runner-temporary cache
  ([#1253](https://github.com/wetware/ww/issues/1253)).

- Reuse compiled Wasmtime components for the Fast P3 Composer `image_check`
  tests using an isolated runner-temporary cache
  ([#1253](https://github.com/wetware/ww/issues/1253)).

- Add an untrusted dictionary example with ordinary P3 Cells. The owner Cell
  retains full dictionary authority; a client Cell receives a runtime membrane
  allowlist that refuses updates at the capability boundary
  ([#1088](https://github.com/wetware/ww/issues/1088)).

- Create missing optional CID inputs in the native Cargo target before Fast P3
  native builds. This avoids repeated compilation of `ww` test and CLI
  executables in the same job ([#1253](https://github.com/wetware/ww/issues/1253)).

- Report an early native Fast aggregate in pull request checks. The required
  Test gate and every existing check remain unchanged
  ([#1252](https://github.com/wetware/ww/issues/1252)).

- Qualify Tidepool bounded HTTP fetch and link extraction against the canonical
  fixture with a loopback reference server. The qualification enforces the
  workload's 64 KiB application-level response bound and leaves the runtime's
  existing 16 MiB response limit unchanged.

- Add a manual installed-Host qualification fixture for the Rust Tidepool WAGI
  handler. It uses an operator test PID0 overlay, explicit
  `HttpListener.listen` delegation and a pre-bound handler Executor to verify
  canonical responses, query metadata, same-prefix replacement and stock
  reboot teardown without changing production PID0 or application provisioning.

- Add the canonical Tidepool HTTP test fixture with five pinned response
  bodies, a SHA-256 manifest and the expected crawl graph under
  `tests/fixtures/tidepool/` ([#1272](https://github.com/wetware/ww/pull/1272)).

- Add regression tests for content-loaded `Runtime.load` Executor ownership
  and retained Process attribution across credential rotation and policy
  replacement ([#926](https://github.com/wetware/ww/issues/926)).

- Report proposed CI integration coverage in an advisory pull request summary
  ([#1252](https://github.com/wetware/ww/issues/1252)).

- Regenerate standalone standard-library bindings after a CI cache restore.
  Keep unrelated compiled dependencies available ([#1250](https://github.com/wetware/ww/issues/1250)).

- Compose named-command search from `WW_PATH`. Unset implies `@host`; an
  explicit empty value disables named lookup; otherwise colon-separated local
  directories, directory CIDs, `/ipfs/` and `/ipns/` paths keep their order,
  with `@host` expanded in place to the policy-selected directories. Only
  verified absence advances. Local-only configurations do not read policy
  paths, and search configuration grants no execution or retrieval authority
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- Route ordinary explicit local components, CIDs, IPFS and IPNS operands
  through the authenticated user Terminal. `Runtime` sessions load immutable
  inputs on the Host; unique image-bound `command.executor` sessions verify
  exact local or Kubo-resolved bytes. Preserve directory `main.wasm`, IPNS
  resolution and `argv[0]` conventions. Ordinary admission no longer uses the
  legacy command client ([#1152](https://github.com/wetware/ww/issues/1152)).

- Resolve named commands through the authenticated user Terminal and
  `WW_PATH`. `ww run NAME` searches local or immutable directories in configured
  order, requires the session `Runtime` for immutable entries, and checks the
  exact Executor bytecode CID. `WW_EXECUTOR_FD` retains its existing delegated
  path ([#1152](https://github.com/wetware/ww/issues/1152)).

- Add `Membrane.graft.commandPath` for policy-selected directory CIDs. The
  stock owner session discloses the effective generation's `/bin` directory
  when present. Disclosure grants no execution authority
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- Add `ww image materialize` for Stem publishers. Compose an explicit FHS base
  and ordered overlays, consume whiteouts, and print the recursively retained
  image CID after static PID0 validation ([#1178](https://github.com/wetware/ww/issues/1178)).

- Add opt-in Linux and macOS interface observation for discovery generations.
  Stock discovery remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add Host interface-generation management for injected observations.
  Discontinuities retire affected owners even when addresses and indices
  repeat. Healthy owners have no time limit. Stock
  discovery remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Select one complete FHS image for boot and image check. Use `--root-cid`
  or a Stem to select an alternative to the installed image. Apply Composer
  whiteouts through explicit overlays ([#1178](https://github.com/wetware/ww/issues/1178)).

- Retain an interrupted command spawn until its reply or deadline. Report
  unconfirmed cleanup when the caller cannot verify termination through
  the owning Process ([#1152](https://github.com/wetware/ww/issues/1152)).

- Share exact component checks, process ownership and command I/O between
  delegated Executors and the authenticated user session. Public `ww run`
  admission remains unchanged ([#1152](https://github.com/wetware/ww/issues/1152)).

- Add explicit Host ownership of interface-bound IPv4 multicast Topics on
  Linux and macOS. Each generation owns separate receive and transmit
  sockets. Stock discovery remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Extend discovery `SocketAddress` with a validated IPv6 representation.
  IPv4 wire compatibility holds in both directions. Rust callers must
  replace `get_ipv4()` with `require_ipv4()?` or `ip()?`. Legacy readers
  cannot distinguish IPv6 from IPv4. Discovery transport remains
  IPv4-only ([#1043](https://github.com/wetware/ww/issues/1043)).

- Use a shared user Terminal client for `ww auth check` and `ww stat`.
  Each invocation opens its own pinned session. Ctrl-C can now cancel the
  initial dial and protocol negotiation. Command admission remains unchanged
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- Add a bounded in-memory `Topic(Datagram)` adapter with independent
  ingress and egress limits. Only the Host supplies receive metadata.
  Stock discovery remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add shared native and guest bindings for IPv4 `SocketAddress`, `Datagram`
  and `CandidateSink`. The P3 fixture uses the shared schema. Stock discovery
  remains inactive ([#1043](https://github.com/wetware/ww/issues/1043)).

- Record the verified `/bin` directory CID during kernel preparation for each
  effective FHS root. An absent `/bin` leaves authentication unchanged
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- **Breaking** — `Runtime.load` now accepts `Executable` and returns a
  pipelineable `Executor` and typed `LoadOutcome`. General Runtime grants
  cover bytecode, verified raw blocks and UnixFS files by CID or rooted path.
  Rebuild Hosts and guests together and update method allowlists.
  Image-bound Executor grants retain their scope ([#1152](https://github.com/wetware/ww/issues/1152)).

- Propose `0.2.1` for fresh installations. Release descriptor schema 2 signs
  the FHS file inventory, including the bundled `welcome` command. The installer
  requires an independently pinned schema 2 verifier.

### Security

- Let PID0 register an execution ceiling for the trusted policy Cell.
  The user Terminal binds staged Runtime and image-bound Executor grants
  to the policy's validated `UserId` only when login commits. Cancellation,
  disconnect, deadlines and generation retirement discard pending grants.
  Stock PID0 registers a general ceiling for each selected policy within
  Host limits. Review replacement policies before explicit migration
  ([#925](https://github.com/wetware/ww/issues/925),
  [#926](https://github.com/wetware/ww/issues/926)).

- Bind user login proofs to the pinned Host PeerID and the reserved
  `/ww/0.2.0/terminal` service. Upgrade user Terminal clients and Hosts
  together. There is no fallback. Application and command authentication
  stay unchanged ([#925](https://github.com/wetware/ww/issues/925)).

- Add a personal owner policy for explicit development mounts. Stock PID0
  can admit the Host principal through the user Terminal using the existing
  identity. Each owner login receives a user-bound Runtime under stock
  PID0. Node signing, registration and issuance remain private. Existing
  installations require explicit migration ([#1151](https://github.com/wetware/ww/issues/1151)).

- Require PID0 to register a policy before the Host reports readiness when
  the effective FHS contains `/boot/auth.wasm`. The Host then gates the
  user Terminal and command listener on readiness. Each retains its own
  authorization policy.

- Stock PID0 now launches and supervises the policy Cell selected by
  `/boot/auth.wasm`. The Cell can read configuration from the effective
  FHS through `WW_ROOT`. Stock PID0 supplies public `peerId` metadata and
  keeps node signing private. Failed initialization blocks readiness. Any policy
  exit retires the generation. With no policy file, boot behavior stays
  unchanged ([#925](https://github.com/wetware/ww/issues/925)).

- Revoke epoch-scoped grants when PID0 exits or the Host cancels supervision.
  Pending logins cannot commit after retirement. Late cleanup leaves the next
  generation's grants intact.

- Update the Cell engine to Wasmtime 48.0.11 LTS and its component, compiler,
  filesystem and fuel-accounting fixes. Recompile cached guest code on upgrade.

- Add opt-in work limits to release package admission. Cached blocks count
  toward logical traversal, and each artifact path retains its integrity checks.

- Check the locked Wasmtime fork and compiler sources against reviewed upstream
  advisory evidence in pull request CI and release admission.

- Verify explicit guest `/ipfs/<cid>` file reads and named UnixFS traversal
  before cache publication or descriptor issuance. Failed verification leaves
  no staged file and a later valid read can retry.

- Stage guest CID reads without creating persistent Kubo pins. File size counts
  toward the Host cache budget. Deployment pins survive cache eviction.

- Preserve privileged IPNS publisher history across Host restarts. Namespace
  and CLI mounts reject stale sequences and conflicting values at the same
  sequence. Publishers can restore earlier content with a higher signed sequence.

- Apply outbound HTTP grants to the actual connection address on the initial
  request and each redirect. Repeat `--http-dial` for DNS names, IP literals,
  CIDR ranges, or wildcards. Each grant accepts an optional port. Wildcards
  exclude Host-local, link-local, and private addresses. Exact DNS names can
  resolve to internal services. HTTPS retains the URL hostname.

- Direct node-key creation to `ww keygen --output ~/.ww/identity`. On Unix,
  reject key files with group or other permissions and explain how to repair the mode.

- Derive the outbound HTTP request authority from the grant-checked URL on
  the initial request and each redirect. The Host ignores guest `Host` headers.

- Keep live Vat connections charged across Host listener replacement. An
  authenticated connection holds its slot through RPC teardown.

- Authenticate named boot layers against the configured IPNS key and signed
  expiry before selecting privileged image content. Host-owned `ww` namespaces
  select their configured immutable publication target.
- Limit concurrent login proofs to two per Terminal and 64 per process.
  Excess logins return `overloaded` before the Terminal calls the signer.

- Check the Vat registration epoch before handing a bootstrap capability to a
  new connection. A Terminal from a retired registration rejects new logins.
- Pin release workflow actions and cross-build inputs. Verify the Cap’n Proto
  source archive before extracting it on native and cross-build paths.
- Verify UnixFS blocks before returning image directory entries or file bytes to a
  Cell. Disk-cached listings undergo the same verification as live listings.
- Bound Kubo downloads during installation and runtime reads. Check each chunk
  against its byte limit and stop transfers that stall or exceed their deadline.

- Require an expected chain ID for Atom deployments. The Host authenticates remote
  RPC with HTTPS and reads `Atom.head()` at the trusted node's finalized block hash.
  RPC authentication or state-check errors preserve the last accepted deployment.
- Bind raw outbound negotiations and established `ByteStream` pumps to the
  invoking Cell. Cell cleanup withdraws queued opens, waits for claimed
  negotiations, and joins both pumps even when another holder retains the
  stream (#904).
- Require a `NewUpgradeCandidate` in `UpgradeRequest`. Candidate selection rereads
  the independent keyring. Rollback verifies the exact retained generation (#839).
- Update workspace dependencies affected by RustSec advisories, including Quinn,
  rustls, and zstd. Remove two obsolete `hickory-proto` audit exceptions.

- Limit WAGI ingress to 64 concurrent requests and 64 MiB of admitted request
  body capacity. Stream each body to Cell stdin while draining stdout. Start
  the 30-second deadline at admission and retain disconnected child slots
  through confirmed cleanup.

- Ignore guest-provided `X-Wetware-Cell` response headers case-insensitively.
  WAGI responses emit one Host-derived Executor CID and retain unrelated
  repeated headers.

### Changed

- Cancel superseded Fast CI runs for the same pull request
  ([#1251](https://github.com/wetware/ww/issues/1251)).

- Finder and new application stream dials share a bounded peer address store.
  New stream dials exclude expired and backed-off routes. They try up to
  two routes concurrently so one stalled negotiation can no longer block
  the second route. Rust callers constructing `host::Behaviour` can set
  `stream` to `host::Streams::default()` instead of `libp2p_stream::Behaviour::new()`.
  `Net::stream_control()` and `stream.new_control()` keep their signatures.

- Update libp2p to 0.57.1 with the existing networking features.

- Summarize confirmed swarm TCP and QUIC listeners by port in compact Host
  logs. Log address additions and expirations at DEBUG (#1033).

- Use faint metadata and terminal-native severity colors in compact Host logs.

- Pass the CLI stdout terminal hint to each `ww run` invocation. The welcome
  Cell colors terminal output automatically, honors `NO_COLOR`, and prints
  plain text when redirected. Both modes include project links.

- Match `ww upgrade` terminal headings to `ww image upgrade`. A diamond (◇)
  marks an available Host upgrade and a check mark (✓) marks a completed
  upgrade. Redirected output stays plain and JSON output is unchanged.

- Use `ww image upgrade` for signed FHS upgrades. The compatibility alias
  `ww image update` and the version 1 JSON format remain available.

- Clarified how the Host remembers privileged IPNS publisher history across restarts.

- Find a usable OpenSSL 3 or later installation for release verification,
  including Homebrew locations, and improve feedback when IPFS is offline or
  a transfer stalls (#988).

- Reject malformed argument or environment lists at `Executor.spawn` before
  child admission. Valid omitted, empty, and ordered lists remain accepted (#951).

- Build the release Host without embedding kernel and status components. Installation
  reads the FHS from the selected package or an existing installation receipt.

- `HttpClient.post` now pulls a one-shot request body from the Cell in chunks
  of up to 64 KiB, with a 16 MiB total limit. POST returns 307 and 308
  responses to the caller. GET and POST retain the streaming response ABI.
  Rebuild Cells that call the HTTP dialer against the new schema.

- Regenerate the static deployment-test kernel fixture with
  `wetware:kernel-runtime/boot@2.0.0` and retain explicit boot-v1 rejection coverage.
- Cover recipient revocation through a real guest RPC connection. A child
  admitted before revocation remains live, while a later spawn prepared before
  revocation and sent afterward is rejected before `Executor` dispatch (#932).
- Build the Host, FHS and examples with plain `make` without publishing the
  std namespace. Use `make publish-std` to publish it explicitly (#847).
- Require PID0 to export `wetware:kernel-runtime/boot@2.0.0`. The Host commits
  readiness after service installation succeeds and reports typed boot errors (#903).
- Verify that queued filesystem work retains Host logical and foreground
  capacity after waiter drop and releases both permits after backend settlement (#920).
- Build the native P3 launcher test fixture with the PID0 boot interface so
  filesystem lifecycle tests reach their native and Kubo client witnesses (#785).
- Skip queued process filesystem setup when the initiating Cell closes before
  native entry. Entered setup retains ownership through result disposal and
  rollback. Late setup errors reach the initiating filesystem root (#908).
- Withdraw a shared Kubo pin request when its final Cell or Host consumer leaves
  before submission. Submitted requests retain ownership through backend cleanup (#907).
- Withdraw queued native P3 file reads, writes, and appends when their initiating
  Cell closes. Entered native work retains ownership through actual completion
  and late failure reporting (#905).
- Require R2 kernels to export bounded PID0 initialization. The Host checks the
  component before execution and waits up to 30 seconds for the first generation
  readiness commit after admission (#903).
- Withdraw queued Cell-owned VAT negotiations when the Cell closes or its dial
  caller drops. After handler claim, retain the admission charge through native
  completion and worker join. Sibling dials keep their connection (#785).
- Set the Host package version to `0.2.0` for R2 qualification. The selected
  GNU ARM64 upgrade fixture starts at `87cdb530`. Native upgrade and rollback
  between the published R1 Host and this Host are unsupported.
- Limit new GNU ARM64 Linux `ww.service` registrations to three starts per
  budget, including manual starts. Native upgrade preflight rejects unbounded
  retry policies before stopping the running Host (#739).
- Carry each Cell’s 10,000-unit executor handoff allowance across fuel grants
  and epoch renewals. Use synchronized positive refills and a 1,024-unit reserve
  independent of the 8 MiB executable admission limit (#881).
- Consume a Cell’s single execution admission on the first poll of its run
  future. The execution owner retires its final grant after the driver releases
  the Store. Native callers can inspect terminal fuel evidence through
  `Proc::terminal_fuel()`. Direct mutable `Proc::store` access is private (#881).
- Fix the default desired fuel quantum at 1,000,000. A one-shot spawn clamps
  it once to its normalized `minPerEpoch` and `maxPerEpoch`. A floor above
  1,000,000 can now raise the first grant. Lifetime and epoch balances still cap
  every grant. Ordinary linked imports retain the active grant. Synchronized
  epoch callbacks debit the old allowance before renewal (#881).
- Include an ordinary terminal return in exact settled units when a single
  raw Wasm activation returned across startup and execution, the typed call and
  event loop succeeded, and the live installation has a matching positive
  balance. Uncertain installations retain a separate lower bound or unavailable
  amount. Typed WASI exit preserves its selected status (#881).
- Use `FuelScheduler` and `Builder::with_fuel_scheduler` in native callers.
  The former names `FuelEstimator` and `Builder::with_fuel_estimator` are
  deprecated. An explicit native quantum now applies throughout the invocation.
  Rename direct `ComponentRunStates::fuel_estimator` field access to
  `fuel_scheduler`. Remove the EWMA ratio getter, scale, snapshot fields,
  trace field and test observations. Migrate uses of the removed native
  diagnostics and `HostReturn` receipt using the
  [fuel inspector compatibility notes](doc/designs/fuel-inspector.md#native-diagnostic-compatibility) (#881).
- Exercise the installed CLI upgrade between two `ww boot`-capable fixture Hosts
  with independent signers. Check rollback after a failed startup and retry the same release (#739).
- Start the foreground Host with `ww boot [OPTIONS] [MOUNT...]`. This breaking change
  frees `ww run` for Cell execution. Replace `run` in service definitions,
  container overrides, and startup scripts. Both Hosts in a managed upgrade or
  rollback must support the same `boot` service definition (#862).
- Run real WASI P3 transport, filesystem and guest cancellation tests on ordinary PRs. Fast Rust also runs the native `system` and `discovery` suites (#823).
- Show progress during signed release discovery and manifest verification. After
  PATH setup, show how to use Wetware in the current shell.
- Report effective Host listener addresses at startup and print `[kernel][INFO] ready` after PID0 commits readiness. JSON logs identify listener announcements with event code 112.
- Run fixture-independent checks on pushes and pull requests. Full Host, WASI,
  container and five-platform qualification now require an exact-SHA dispatch.
- Run the IPFS and Kad integration suites against the configured CI Kubo daemon.
  Required runs fail when the daemon is unavailable.
- Run mandatory source-container qualification alongside native release builds,
  retaining exact-revision checks and publication gates. Add a validation-only
  dispatch mode for branch measurements without publication.
- Reuse the CI Wasmtime compilation cache across PID0 lifecycle tests while
  preserving the metrics test's empty private cache and isolated node state.
- Rename the public `ww-release` library to `release` and move operational package/signing tooling to private infrastructure. Public CI emits checksummed Host/FHS inputs and source receipts for private assembly; release formats, independent verification and Host identities remain unchanged.
- Adopt the Wasmtime 48.0.1 descriptor-factory backport. Shared staged descriptors
  retain their generation through attached factories and active-operation owners.
  Custom results retain ownership through installation or disposal. Native
  duplicates explicitly retain their source descriptor; naked native clones no
  longer carry backing-content ownership automatically.

### Added

- Add an opt-in Composer profile for whiteout manifests. Composer applies
  deletions before merging the layer payload and produces a compact UnixFS
  root ([#1178](https://github.com/wetware/ww/issues/1178)).

- Add an opt-in test for concurrent reauthentication after policy replacement.
  Document how inbound stream drops and TCP connection limits affect recovery
  ([#1113](https://github.com/wetware/ww/issues/1113)).

- Add regression tests for execution ownership across concurrent logins,
  credential replacement and delegated Executors. The tests also check
  fuel limits, login cancellation and policy generation replacement
  ([#926](https://github.com/wetware/ww/issues/926)).

- Add `ww auth check` and `ww stat` for the local user Terminal. Each command
  pins the Host from `~/.ww/identity` and authenticates once. `ww stat`
  requires the policy to grant `Stat`
  ([#925](https://github.com/wetware/ww/issues/925)).

- Record the immediate local spawning Cell's `CellInstanceId` through child
  cleanup. Parentage remains unknown without a live local invocation origin
  ([#926](https://github.com/wetware/ww/issues/926)).

- Return a fresh `CellInstanceId` alongside the owning `Process` from
  `Executor.spawn`. Copying the ID grants no authority and does not keep
  the Cell alive ([#926](https://github.com/wetware/ww/issues/926)).

- Test administrative attribution across Cap’n Proto RPC delegation. A service
  uses its own and a delegated `Executor` on one connection. Transferring a
  `Process` preserves the recorded owner through cleanup
  ([#926](https://github.com/wetware/ww/issues/926)).

- Preserve the administrative `UserId` of privately issued execution grants
  through `Runtime.load`, `Executor.withLimits` and spawn. Grants can share
  compiled code while retaining separate fuel limits. Existing public
  constructors still issue unattributed grants ([#926](https://github.com/wetware/ww/issues/926)).

- Test experimental in-memory Topic capabilities with ordinary Rust Cells.
  The fixture checks ordered delivery, cancellation, delegation and independent
  revocation for same-name topics ([#1075](https://github.com/wetware/ww/issues/1075)).

- Compare streaming and acknowledged Topic callbacks under overload.
  Test bounded queues, cancellation races and subscription cleanup on
  Cell exit, disconnection, revocation and epoch retirement in the P3 fixture
  ([#1075](https://github.com/wetware/ww/issues/1075)).

- Add shared native and guest bindings for `Topic(T)`. Publishers can
  observe admission or rejection. Consumers acknowledge deliveries
  independently. The schema adds no bootstrap grant
  ([#1075](https://github.com/wetware/ww/issues/1075)).

- Add a bounded in-memory `Topic(Payload)` server to `rpc`. Publishers
  await admission only. Each subscriber has an independent queue and one
  outstanding callback. Cancellation, revocation and epoch retirement
  stop delivery ([#1075](https://github.com/wetware/ww/issues/1075)).

- Add `Subscription.wait()` to observe Topic subscription termination.
  Concurrent waits permit final reference release. Valid handles retain
  the termination result ([#1075](https://github.com/wetware/ww/issues/1075)).

- Qualify production Topic grants through `Membrane.extras` with ordinary
  Rust Cells over P3. Test recursive attenuation, bounded fan-out and
  registration cleanup ([#1075](https://github.com/wetware/ww/issues/1075)).

- Add interface-bound IPv4 TCP dialing to the Host. Retiring a generation
  cancels pending attempts through connection admission. Ordinary dials
  to the same peer can use independent routes. Discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Qualify experimental `Topic(Datagram)` and `CandidateSink` grants with
  ordinary Rust P3 Cells. The fixture tests IPv4 multicast on loopback and
  overlapping Linux links. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add `AuthPolicy.authorize` and a typed `UserId` to the Cap’n Proto schema.
  A test PID0 launches a Rust policy Cell that issues live sessions. The
  fixture checks method restrictions through delegation and retires
  issued grants when PID0 stops ([#925](https://github.com/wetware/ww/issues/925)).

- Add portable `UserId` values and `TerminalServer::with_user_policy` to
  `wetware-authority`. Trusted policies can map multiple login keys to one
  user and issue epoch-bound sessions. Rotating a login key preserves the
  user ID ([#925](https://github.com/wetware/ww/issues/925)).

- Resolve UnixFS directory operands in `ww run` to their immediate `main.wasm`.
  Preserve the immutable root, relative executable path, and application
  arguments. Directory and explicit file operands use the existing command
  grant checks ([#1068](https://github.com/wetware/ww/issues/1068)).

- Add test coverage for package-bound supervisor launch and delegation of an
  image-bound Executor. Document the proposed application launch contract (#1059).
- Add an on-demand two-Host fixture for authenticated remote Cell execution,
  result capability delegation, and Process ownership cleanup.
- Add a test-only ARM64 bootstrap for fresh installs without Python.
  The public installer and its verifier pins remain unchanged.
- On macOS, the preview installer can add `~/.ww/bin` to an existing
  `~/.zshrc` with your consent. Set `WW_CONFIGURE_PATH=1` for the installer,
  answer `y` and open a new terminal (#1028).
- Create a private caller key on install and reuse it on rerun. Keep the
  Host identity separate (#1026).
- On a fresh preview install with no saved Host setting, pin the local Host
  and grant the installed caller access only to the authenticated bundled
  `welcome` Cell. Run `ww boot`, then `ww run welcome` in another terminal.
  The grant survives Host restarts and reinstall. A change to the kernel
  or welcome bytes disables it. Explicit settings take precedence (#1028).
- Save the default Host multiaddr with its Peer ID in `~/.ww/command-host`
  and the recipient key path in `~/.ww/command-identity`. `ww run` still
  requires a Host grant. Each command environment variable overrides its file.
- Run bundled commands by name with `ww run NAME`. For example, `ww run welcome`
  selects `/bin/welcome.wasm` in the selected Host’s effective FHS. The caller
  still needs a grant for that executable. Use `./welcome` for a local file.
- Include the welcome command Cell in new signed FHS packages and track its
  installed bytes through repair, image updates and uninstall (#987).
- Add the welcome command Cell and a v0.2.0 walkthrough for printing the Host
  Peer ID with local, IPFS and IPNS launches (#987).
- Add `Executor.withLimits` to restrict lifetime and per-epoch fuel independently
  for each Cell. Legacy `spawn` inherits the receiving Executor's ceilings.
  Add exact fuel metrics for the four limit combinations (#881).
- Install a local Host with `make install-dev` on a managed installation.
  Keep signed rollback history and use `ww upgrade` to return to a signed release.
- Support authenticated native Host upgrades and rollback for explicitly
  bootstrapped, receipt-owned ARM64 macOS LaunchAgents. Recovery restores the
  original running or stopped disposition (#740).
- Record the ratified Glia command ABI, byte I/O and frontend contracts. Add handwritten ABI fixtures and check the source corpus structure in CI (#865, #866).
- Document the Glia language and first-command subset, with conformance fixtures and archived Banjul evidence (#864).
- Run a command Cell on an already-running Host with `ww run SOURCE [ARG...]`.
  Stock PID0 grants one configured recipient an image-bound Executor. The Unix
  CLI accepts a local file, file CID, IPFS path or IPNS path and forwards the
  Cell's streams and exit status (#863).
- Show the installation location, full release CID, and shell-specific next steps after a signed installation. Offer interactive users a default-No PATH configuration prompt (#856).
- Discover the signed release through `ww-release` when installing without arguments on macOS or Linux.
- Add the R1 public release keyring at `doc/release-keys` with its SPKI fingerprint
  and independent trust-distribution instructions.
- Filesystem-retention regression coverage for child descriptors after parent
  drop and cache eviction, including sibling content and final cleanup.
  Consolidated duplicate test fixtures and removed one redundant relative-base
  test while retaining coverage in the existing multi-descriptor test.
- **Authenticated IPNS release selection (#742).** Let explicit `ww upgrade`
  resolve a configured release IPNS identity through existing signed-proof and
  persistent freshness validation. Preserve historical immutable-CID selection.
  Genuine signed R1/R2 end-to-end acceptance remains pending; signing,
  publication, and production activation remain held.
- **Recoverable native Host-upgrade integration (#739).** Authenticate native
  replacement, retain bounded rollback, and support explicit authenticated
  recovery after updater interruption. Operators own unattended supervision;
  production acceptance and publication remain separately gated.
- Portable agent execution policy and Markdown session handoff contract. Track
  `AGENTS.md` and ignore temporary `.context/` artifacts.
- **Offline native qualification foundation (#739).** Verify current diagnostic
  build receipts, source identity and package equivalence with generated fixtures.
  Historical A/B binaries, fixed producer policy and custody CI have been removed.
  A committed-artifact guard rejects native headers and blobs over 1 MiB.
  Live native qualification remains unavailable until the runtime integration stage.
- **Reusable release and readiness foundations.** Capture and reauthenticate
  signed release proofs, retain immutable configuration and mount inputs, and
  verify executable custody and epoch-fenced readiness. Native service upgrades
  remain disabled pending their separate integration gates.
- **Disposable genuine release rehearsal (#742).** Verify original five-platform
  producer receipts, reconstruct signed releases, exercise bounded CAR transfer
  and rejection controls, and retain command-level evidence. A separate consumer
  rehearsal checks authenticated installation and FHS update behavior with
  isolated Kubo and installation state. Native service upgrade and production
  publication retain their acceptance gates.
- **Separate software and daemon CLI lifecycles (#740).** Use `ww install`,
  `ww image upgrade`, `ww upgrade`, and `ww uninstall`; `perform` has no aliases.
  Installation creates Host/FHS/identity without a daemon or publication.
  FHS updates retain complete recovery generations and never restart the Host.
  Daemon registration uses shared `run` options and starts disabled; removal
  stops/disables the service and saves its definition. Software removal preserves
  user state. Signed shell bootstrap uses `--release`; `--recover` authenticates
  an exact recorded Host generation and enters the native recovery owner.
  Native replacement, automatic channel freshness, and production activation
  retain their integration gates. The shell uninstaller delegates to `ww`
  without a separate Python dependency or data-purge path.
- **Recoverable native Host transaction engine (#739).** Stage and verify exact
  executable bytes, retain the previous artifact, journal replacement and
  recovery, and preserve installation ownership. Installation and service-file
  mutations share an exclusive lock, including the legacy shell uninstaller
  (now requiring Python 3). The production upgrade command remains disabled
  pending authenticated selection, compatibility, and native restart admission.

### Fixed

- Reserve one pending stream and two live VAT permits for the Host-controlled
  user Terminal within the existing limits. With a two-permit ceiling, reserve
  one live permit. An authenticated generation requires at least two permits.
  Keep raw VAT permits charged through RPC driver teardown
  ([#1204](https://github.com/wetware/ww/issues/1204)).

- Bound pending inbound application streams per registration and Host.
  At capacity, shorter queues can claim space from longer queues. Expire
  stalled streams and discard work when a listener retires. Report
  stream and connection rejection reasons separately
  ([#1204](https://github.com/wetware/ww/issues/1204)).

- Fix Fast CI owner-policy startup timeouts by sharing compiled Wasmtime
  components within the job. Keep a separate release-profile check that starts
  each Host with an empty compilation cache.

- Recover relay reservation capacity after a failed request or a closed relay
  listener. The Host can reserve a replacement without restarting.

- Keep shared listen addresses in Host snapshots and advertisements until the
  last listener expires the address or closes. Ignore duplicate address events
  when updating advertisements.

- Honor `FHS_DIR` in `make run-kernel` and group the CI checks and fixtures in the Makefile.
- Make `ww image upgrade` verify and recover the complete signed FHS inventory,
  including the welcome Cell, without replacing or restarting the Host.

- Use the independently pinned v0.2.0 verifier when installing the published
  v0.2.0 release, so its native installer checks the boot-v2 kernel contract.

- Precompile replacement fixtures before testing PID0 route takeover.

- Compile the streaming test fixture through the production
  `CompilationService` before the request deadline starts. The harness had
  deferred compilation into `Executor::spawn`, so a cold compile cache could
  consume the whole ten-second watchdog and time out a healthy bounded pipe.

- Correct the shared-cache descriptor test fixture and check that eviction
  occurs while the child directory descriptor is open.

- Restore PID0 lifecycle sentinels after verified Kubo file reads moved from
  `cat` to `block/get`. Arm the sentinels after image pinning so they retain
  their runtime-installation race boundary without changing Host deadlines.

- Correct the guest listener documentation. The Host leaves `WW_CELL_MODE` to the caller (#953).

- Cancel a Cell's pending Kubo file reads when its filesystem root closes.
  Settle accepted writes before removing private staging files, and check the
  root again before publishing a completed file (#906).

- Terminating a Cell cancels its pending Kubo directory listing and releases
  its logical permit after the local request is disposed. Sibling Cells and
  Host prewarm can finish their own listings for the same CID (#785).

- Reject overlapping native filesystem submissions under one foreground transaction.
  Canceling a waiter leaves the producer occupied until native work finishes (#841).

- Retain the Host filesystem drain across waiter cancellation. Ordinary service
  shutdown waits for driver drain and reaper join.
  Emergency service shutdown returns the filesystem owner for later drain (#842).

- Release the selected executor worker’s scheduler count when an admitted Cell
  finishes or its queued request is discarded (#836).
- Report the Host Cargo package version in `ww --version`.
- Authenticate the installed Host and restore the exact retained Host after an updater
  exits between executable rename and directory sync. Inconsistent `Replacing`
  evidence leaves the journal pending. Recovery preserves the original executable
  UID, GID and mode, including nondefault groups and owner-only access (#739).
- Recover a pre-stop Host upgrade journal after systemd restarts the authenticated Host
  under a new PID. Keep the journal pending if readiness verification fails (#739).
- Align shell installer status messages and let Kubo alone render transfer progress.
- Accept valid explicit release CIDs in the shell installer with Debian 12's default `mawk`.
- Download producer WASM artifacts after Rust cache restoration so partial-cache
  cleanup cannot remove the FHS inputs before packaging.
- Installer-test setup now reuses an authenticated package with independent
  per-test copies and a bounded finalization budget for real debug Host binaries.
  The offline corruption test now supplies its own `restore_checksums()` stub.
- Correct required timeouts and align optional release consumer rehearsal refusal
  and journal assertions with the current upgrade CLI. Production upgrade behavior
  and native recovery guarantees are unchanged.
- Pin the host Rust toolchain and CI selectors to 1.99.1. Preserve the separate
  nightly requirements and defer Rust/Cargo 1.100 compatibility changes.
- Create private installation and daemon directories under group-writable umasks.
  Existing directories retain their permissions and remain subject to custody
  checks.
- **Bind shell bootstrap and recovery to the requested release (#805).** Verify
  the raw release root CID and its direct signed-manifest link before executing
  any downloaded Host. A different validly signed release cannot satisfy this
  check. Unsupported root or manifest layouts fail closed.
- **Authenticated IPFS release manifests (#412).** Sign exact checksum manifest
  bytes with Ed25519 and verify them against independently provisioned release
  keys before executing fetched payloads. Reject unsigned releases and preserve
  explicit SHA-256 identity. Native upgrade remains disabled; legacy OCI import
  now refuses unauthenticated archives. Production signing remains on hold.
- **Atom head reads reject malformed ABI return data.** Bound the encoded CID
  length before Alloy decoding to avoid arithmetic overflow in checked builds.
  Validate ABI words, offsets, padding, and trailing data while preserving
  sequence and CID bytes from valid Solidity responses.
- Bound retained-materialization test startup and cleanup waits, observe early
  materialization failures, and report unresolved worker shutdowns explicitly.
  Production filesystem behavior is unchanged.
- **Cell-owned outbound RPC lifecycle (#792).** The initiating Cell owns
  admitted negotiations and established RPC sessions, including calls through
  delegated capabilities. Finite Cell and process admission orders submission
  and delivery against closure. Cleanup waits for actual worker completion;
  lost completion evidence reports failure and retains capacity.
- **Ordinary-child stderr draining (#155).** Fixed-size byte reads replace
  line buffering. Teardown drains through EOF under one cooperative one-second
  deadline, then aborts and joins the reader if the deadline expires. One bounded
  summary reports Host-assigned Cell identity, consumed bytes and the drain
  outcome without including guest text. Resource cleanup remains distinct from
  complete output consumption; unexpected reader loss withholds cleanup
  certification. Guest message access and PID0 isolation remain separate work;
  #155 remains open.
- Retry contended snapshots within a five-second deadline in the `ww-cache`
  directory-observation, cancellation, and queued-work tests. Production snapshot
  behavior is unchanged.
- **Cell-owned directory build cancellation (#787, #785).** Closing a Cell's
  filesystem root stops unnecessary CID-directory entries and rolls back private
  staging. Commit acceptance is ordered with cancellation; already accepted
  publication preserves immutable winners. Native work, rollback and results
  retain their receipts until safe completion, and rollback errors prevent false
  cleanup certification. Post-publication descriptor work observes cancellation.

### Removed
- Remove the native Rust `cell::Loader` trait and the four implementations in `cell::loaders` (#952).
- Public `ipfs::release` publication-policy and journal APIs. Official publication
  moves to private `wetware/infra`; public `ww-release` retains formats,
  authentication, offline packages and consumer freshness. Existing protocol,
  FHS and IPNS paths remain available through reexports. Production remains held.
- Obsolete kernel-selector migration handling and tests for retired CLI flags
  and routing identifiers. `--kernel` now receives Clap's ordinary unknown-argument
  error; `WW_KERNEL` has no effect. PID0 selection still uses `/boot/kernel.wasm`
  and rejects invalid selected content without fallback.
- The explicit stdout tracing initializer and unused synchronous WAGI response
  helpers. Host callers use `init_tracing`; finite WAGI handlers continue to await
  `respond_bytes_async` for output completion.

### Added
- **Authenticated release descriptors and package library (#738).** Public
  `ww-release` binds canonical descriptors to Ed25519 manifests, preserves actual
  producer provenance, verifies Host/FHS bytes and compatibility, and maintains
  consumer freshness floors. Its `package` feature supplies `ww-release-package`
  for offline construction, bounded CAR transfer, and verification. CAR transfer
  preserves release CIDs and shares the existing UnixFS builder and graph checks.
  Existing `ww::release` paths reexport
  the same protocol types. Official publication, the sole durable Owner/journal
  and protected signing move to private `wetware/infra`. Public CI builds and
  validates artifacts. `make publish` refuses; production publication remains held.
- **Durable release foundation (#737).** A bounded immutable host IPLD Map
  uses canonical DAG-CBOR and explicit blockstore persistence. A separate
  release owner journals staged retention and publication intent,
  serializes attempts, reconciles uncertain acknowledgements, and refuses
  destructive pin cleanup. #738 defines local commitment and authenticated
  integration; no production publisher is enabled.
- **Executor worker liveness (#390).** The Host metrics endpoint reports each
  worker's lifecycle, confirmed progress age, and five-second stall threshold.
  A 250 ms LocalSet heartbeat distinguishes blocked workers from Cells awaiting
  P3 I/O or cooperative fuel suspension without changing health/readiness.
- **Local Cell incident investigation (#755).** Opt-in sampled OTLP/HTTP export
  reuses the operational log redaction policy, supplies exact log-to-trace IDs,
  and bounds retained records, export queues, requests and shutdown. Fixed-label
  metrics report telemetry loss. A pinned local Grafana stack and real P3
  instantiation-timeout workload demonstrate metrics, logs and traces together.
- **Owner-coherent fuel inspection (#781, #752, #756).** Trusted hosts can request
  bounded snapshots of a Cell's fuel policy, desired quantum, grants, physical fuel, epochs,
  authority ledgers and committed decisions at Store ownership boundaries. One
  outstanding request is allowed; contention, timeout and owner termination are
  explicit. A local P3 reporter explains grant clamping without adding telemetry
  to the default fuel path.
- **Structured operational event contracts (#778, #751).** JSON and compact
  Host logs share stable event codes, typed numeric correlation, bounded error
  source chains, and a default policy that redacts free text without rendering
  it. Successful Cell and route lifecycle diagnostics use TRACE. Existing PID0
  codes retain their values; unconverted messages retain source locations and
  safe typed fields. Representative native P3 Cell probes measure log volume
  and logging cost under the installed subscriber.
- **Native P3 directory-build diagnostics (#780, #753).** Owner-local filesystem
  snapshots distinguish dropped waiters, running or completed native directory
  builds, retained transaction receipts, and cleanup phases. Eight records per
  root bound storage; omitted observations remain explicit. Launcher trace logs
  report guest-exit snapshots and the independent filesystem completion result.
- **Owner-local filesystem snapshots (#779, #756).** Host code can read bounded
  root admission, retained-work counts, cleanup phases, and recorded-failure
  presence through `FsCompletion`. Launcher trace logs sample this state after
  guest exit. Reads report contention or unavailable state explicitly; guest
  cancellation does not imply native work or cleanup has completed.
- **Wasmtime lifecycle metrics (#777, #753).** `/metrics` reports completed
  component compilation and executable instantiation outcomes and durations
  with fixed labels and histogram buckets. Preparation and command execution
  remain separate; dropped pending instantiations remain unobserved. Existing
  cache, fuel and executor metrics retain their meanings.
- **Settled fuel consumption (#752).** `/metrics` reports physical fuel units
  accounted for at settlement boundaries through
  `ww_fuel_settled_units_total{policy}`. Two fixed series distinguish scheduled
  and one-shot Cells and retain counts after termination. Counts include reserve
  overshoot and exclude terminal lower bounds and unavailable charge. Store-local
  accumulation publishes every 256 settlements, at epoch and terminal
  boundaries, and on Store destruction. Live scrapes can lag pending values.
- **Applied fuel-decision metrics (#752).** `/metrics` reports successful fuel
  grants, one-shot epoch suspensions, and terminal authority exhaustion through
  `ww_fuel_decisions_total{policy,decision}`. Six fixed series include initial
  and resumed grants and retain counts after Cells terminate. Provisional
  decisions and failed fuel installations do not increment counters.
- **ExecutorPool metrics (#752).** `/metrics` reports occupied task slots, spawn
  admission outcomes, and completion, cancellation, and panic counts with fixed
  labels. Counters persist across pool teardown; occupied slots return to zero.
- **Static image checking (#736).** `ww image check` shares boot's mount
  resolution, filesystem composition, kernel selection, and production P3
  validation without executing guest code or starting deployment services.
  Human-readable and JSON output distinguish the effective root, kernel file,
  and runtime identities. Checks support installed baselines, local and immutable
  mounts, and one-time configured heads. Kubo imports and pins can remain after
  a check because CID-based pins do not establish exclusive ownership. Shared
  kernel validation now checks the command export's async signature before
  instantiation. Passing a check does not establish runtime readiness.
- **Structured Host logs (#751).** Host diagnostics now use stderr, preserving
  stdout for command results. Interactive stderr selects compact colored logs;
  redirected stderr selects JSON Lines with typed fields and current-span context.
  `WW_LOG_FORMAT=auto|compact|json` overrides format selection, and nonempty
  `NO_COLOR` disables color. Existing `RUST_LOG` directives and internal crate
  coverage remain supported, with `warn` on a terminal and `info` otherwise.
- **FHS-selected PID0 boot (#735 Landing 3 of 3).** Bare `ww run` boots
  `/boot/kernel.wasm` from installed state without importing the current directory.
  `--fhs-root` and `WW_FHS_ROOT` configure the baseline. Each deployment freezes
  that baseline below Stem, namespaces, and explicit CLI mounts. Kernel and
  configuration overrides remain frozen across Stem updates. Valid kernel-less
  images inherit the baseline kernel; invalid selected kernels leave the epoch
  unready until a valid replacement arrives. Kernel identity describes the active
  effective root, and Host PeerId persists across replacements. Generated services
  and all container recipes use installed-state startup. `--kernel` and
  `WW_KERNEL` now fail with instructions to use targeted mounts.
- **Canonical FHS packaging and installation (#735 Landing 2 of 3).**
  Packages include canonical kernel and status components. Fresh installation
  validates payloads, preserves private state, and carries the selected Kubo API
  endpoint into generated services. Container and release packaging use the same
  canonical FHS. CI gates publication on package, installation, and boot checks.
- **Shared kernel preparation and generation identity (#735 Landing 1 of 3).**
  The library verifies immutable kernel-file selection against an explicit FHS
  root and shares native P3 static kernel validation. Current kernel identity
  reporting is bound to the active generation. PID0 compilation admits at most
  one physically outstanding compilation per Deployment and retains only the
  latest pending target. Logical cancellation is immediate; superseded native
  work can continue and holds admission until physical completion. Native
  completion and shutdown latency have no hard upper bound.
- **CLI targeted mounts and immutable Stem replay (#734 Landing C).**
  `ww run` accepts ordered `source[:/guest/target]` operations, including local
  files and directories. Startup captures all local sources once, verifies and
  retains their immutable CIDs, and replays the same operations over each Stem
  head. CLI overlays keep highest precedence. Retention failures abort startup
  and report residual pins instead of activating a partial deployment.
- **Local mount capture and verified Kubo publication (#734 Landing B).**
  The library uses bounded, descriptor-relative capture without following
  symlinks and publishes immutable UnixFS snapshots through Kubo. Strict import
  response and DAG/manifest verification, plus explicit retained-root
  acknowledgements, precede frozen-source delivery. Failure cleanup preserves
  blocks and pins with uncertain ownership.
- **Composer v1 supports immutable targeted file and directory composition (#734 Landing A).**
  Ordered operations preserve strict ancestor metadata and produce deterministic
  root CIDs. Standalone source inspection verifies cumulative sizes, and typed
  errors report deterministic composition failures.

### Fixed
- **Async span ownership (#751).** Managed RPC workers use independent connection
  spans; ordinary child Cells use independent lifecycle spans. PID0 process and
  filesystem tasks retain their Cell context. Filtered listener handler spans
  retain enabled accept context. Correlation IDs remain log/span fields only.
- **Metrics foundation cleanup (#750).** Removed unused fuel, RPC, ARC cache,
  and stream registries and their eleven HELP/TYPE declarations. `/metrics`
  exposes only the four live Wasmtime families. Real CLI Host coverage verifies
  that kernel/status compilation changes the admin endpoint's counters.
  Producer-specific instrumentation remains in #260, #752, and #754.
- **Metrics exposition correctness (#750, first landing).** `/metrics` omits
  seven unsupported ARC cache and stream samples instead of reporting zeros.
  Metric metadata and public registry interfaces remain available. Live Wasmtime
  state and counters remain exposed and have real HTTP compilation/cache tests.
  Documentation now identifies unavailable fuel and RPC measurements.
- **Cell async spans retain correct task attribution (#751).** Executor workers
  enter each Cell span only while polling or dropping its future. Concurrent
  Cells retain their executor parent without leaking spans into unrelated tasks.
- **RPC async spans retain correct task attribution (#751).** VAT handlers,
  stream supervisors, and stream pumps enter their spans only while polling or
  dropping futures. Handler spans retain their accept context without leaking
  into unrelated tasks.
- **Atom head reads decode Solidity return parameters correctly.** Standard
  `(uint64, bytes)` responses preserve both the sequence and CID bytes.
- **Evicted CID staging generations are reclaimed after their final content
  owner closes.** ARC eviction drops cache residency while publishers,
  descriptors, and native Wasmtime work retain whole-CID staged content.
  Unique generation paths make delayed cleanup safe across same-CID
  re-admission, and bounded cleanup admission rejects new staging before
  creating private state. The 128 MiB ARC target remains a pinned-entry weight
  target, not a staging-disk quota.
- **Cell filesystem work no longer blocks executor progress or outlives cleanup
  certification.** Lazy file and directory staging, descriptor access, and
  private-tree deletion run under an owned filesystem lifetime. Cancellation,
  process exit, pool shutdown, and generation replacement retain admitted work;
  cleanup acknowledgements wait for actual work and private cleanup. One finite
  Host resource authority now reaches deployment staging, caches, runtime
  factories, and every Cell; per-Cell logical limits and pre-effect cleanup-root
  reservation reject overload without creating private state. Startup failures
  and normal exit share an ordered drain that keeps executor, RPC, Host-driver,
  and dedicated cleanup scheduling alive until repeatable completion proofs are
  available.
- **Dialed streams now propagate clean peer EOF to guest reads.** The guest
  retains a usable write direction after the peer half-closes its output.
- **Finite WAGI responses now complete at the P3 stdout flush boundary.**
  Counter, snap, oracle HTTP, and status handlers await acknowledged output.
  Closed writers, final flush failures, and write failures after partial
  progress now fail the guest root instead of reporting success with truncated
  CGI output.

### Changed
- Hold legacy Kubernetes-dependent IPFS release publication during the VPS
  migration. Current workflow definitions disable the `publish` job; Rust and
  metrics CI, release validation, and GHCR publication retain their conditions.
  Historical workflows and existing writers require a separate operational fence.
- **Mount sources are explicit (#734 Landing C).** `ww run` no longer defaults
  to CWD or searches `~/.ww` for missing relative sources. Local names require
  `./`, `/`, or `~/`; bare operands must be complete CIDs. An empty namespace
  root cannot supply an image; startup needs a baseline, another image, or Stem.
  Bare startup now uses
  the installed-state contract described above. `--ws-url` remains supported.
- **Removed unsupported entry paths and reconciled guidance (#683 Landing 8).**
  The inert `--epoch-drain-secs` option now fails CLI parsing. Public
  `LocalAnnouncer` and `LocalProviderRouting::announcer()` are removed;
  deterministic provider lookup remains supported. Generated guests export
  their capability through `system::serve()` without the empty `serve` argument
  branch. Documentation now distinguishes the fixed WASI substrate, required
  Kubo backend, Host-owned epochs, and HTTP Process lifecycle, and preserves
  live advisory `--ws-url` guidance. The wit-bindgen retirement criteria link
  to #720; dependency pins and runtime lifecycle behavior are unchanged.
- Lifecycle tests use explicit service startup and worker shutdown signals.
  Executor assignment tests observe worker identities, duplicate shutdown
  coverage is removed, and session tests omit redundant RPC barriers and
  selector cases. Generated P3 cancellation coverage is unchanged.
- **Repository Cargo builds consume committed lockfiles.** Host checks, tests,
  Make targets, and native/cross releases now use locked resolution. CI checks
  all tracked lockfile owners before Rust builds, including the fuzz workspace
  whose cargo-fuzz version cannot forward `--locked`. Dependency updates remain
  an explicit workflow.
- **Development containers cache the real Cargo build.** Docker BuildKit and
  Podman 4.1+ reuse Cargo downloads and host/P3 build outputs without dummy
  sources, a duplicate workspace list, or ignored cache-warming failures.
- **RPC guests reuse shared platform bindings from `std/system`.** Six guests
  no longer generate duplicate platform schemas. Chess, oracle, discovery, and
  `ww init` generate only application-local schemas. Wire schemas, component
  imports/exports, authority policy, and runtime capability grants are unchanged.
- **Reconciled `ww build` and `ww push` around `bin/<name>.wasm` image trees.**
  Push publishes the existing tree and reports its directory-root CID without
  copying `boot/main.wasm` to `bin/main.wasm`. Run no longer creates that alias.
  Push rejects the removed, unsupported Atom flags `--stem`, `--rpc-url`, and
  `--private-key`. Build uses Cargo's reported artifact and the resolved project
  directory name, including when invoked from the project directory.
- **Renamed `Executor.cid()` to `Executor.bytecodeCid()`.** The method still
  checks the epoch and returns the canonical CIDv1/raw/BLAKE3-256 identity of
  the loaded WASM bytes. Its ordinal remains 1; the result field remains `cid`.
- **Breaking: removed the unsupported `Runtime.shutdown()` RPC.** The method
  checked the epoch but returned success without terminating any task.
  `Runtime.load` remains the supported operation. Process termination remains
  `Process.kill()` followed by
  `Process.wait()` to observe completed cleanup.
- **Wasmtime uses Wetware's exact filesystem-lifecycle merge.** The coherent
  `wasmtime`, `wasmtime-wasi`, and `wasmtime-wasi-io` pin adds synchronous
  native-filesystem admission and retained opaque ownership through actual
  work and native-result cleanup.
- **Networking dependencies use rust-libp2p 0.57.** The refreshed temporary
  `rust-ipns` V2-only fix uses the same identity generation as Wetware.
- **Finite WAGI completion regressions now cover every terminal write state.**
  Tests directly exercise zero-byte progress, dropped and cancelled output,
  early clean-session completion, and request-local completion guards.
- **Runtime and RPC prerequisites use exact Git revisions.**
  wit-bindgen 0.62.0 includes the cancellation-wake fix; capnp-rpc
  includes import reuse and connection terminalization fixes without vendoring.
- **Guest RPC sessions terminalize synchronously on cancellation.**
  Retained calls become terminal before cancellation returns, including
  cancellation before the first driver poll and extracted session fields.
- **Process capabilities now own execution lifetime.** Cloning or transmitting
  a Process shares ownership; final owner release requests termination.
  `wait()` is replayable, concurrent, and non-consuming; `kill()` acknowledges
  only a termination request. Managed RPC disconnect releases exported
  ownership on detected teardown, including cancellation and runtime-created
  transport cycles. Detach and daemon semantics remain deferred.
- **Accepted byte streams preserve delayed output after input EOF.** EOF closes
  only child stdin. One non-renewable 30-second completion grace bounds remaining
  handler work, output drain, flush, and close. Timeout and failure release
  gateway connection permits when local connection state ends, independently of
  remote backend cleanup. A final epoch check rejects stale registrations before
  spawn dispatch; one child's failure does not terminate its siblings.
- **ByteStream reads and writes now make independent progress.** Close promptly
  cancels pending I/O, repeated close succeeds, and post-close reads and writes
  have deterministic results. Dialed streams release both transport pumps on
  close and server teardown.
- **Image composition now merges immutable UnixFS/DAG-PB structures directly.**
  Composer v1 deterministically reuses unchanged CIDs and encodes only changed
  directories. Kubo imports and recursively pins generated blocks. Ordinary
  directories are supported, HAMT shards are rejected, and the former
  composition-specific temporary MFS workspace machinery is removed.
- **Composer v1 has deterministic model-based verification.** An independent
  semantic model checks 64 generated layer sequences, insertion-order
  invariance, CID reuse, metadata precedence, and a richer fixed identity
  vector without calling the production merge algorithm.
- **Composer v1 fuzz regressions now replay in CI.** Three targets exercise
  strict DAG-PB decoding, UnixFS metadata validation, and Kubo import
  acknowledgements against checked-in deterministic corpora.
- **Composer v1 verification now covers its remaining accounting and identity
  edges.** Focused tests cover generated nodes, discarded intermediate bytes,
  and shared recursive accounting; the golden vector pins exact reachable
  generated blocks, and the local fuzz workflow is documented.
- **Breaking: every Cell now bootstraps through one typed `Membrane`.**
  `Membrane.graft()` returns direct `peerId`, `Stat`, grouped `Network`,
  `Routing`, runtime, authority, identity, IPFS, and application-only `extras`
  fields. `Executor` and listeners propagate one parent-selected `Membrane`.
  The mixed guest `Host`, guest `PeerInfo`, `InitialGrants`, and
  `InitialAuthorityRecord` surfaces are removed. Status receives only
  `peerId` and `Stat`; `Stat.snapshot()` returns listen addresses and an
  aggregate connected-peer count without exposing peer topology.
- **Production Cells now use native WASI P3.** Wasmtime 48.0.1 invokes each
  asynchronous `wasi:cli/run@0.3.0` export with `Store::run_concurrent`.
  `std/system` composes the P3 transport completion, Cap'n Proto `RpcSystem`,
  and application Future under one root Future. Wasmtime owns suspension and
  resumption; the deleted P2 guest scheduler, poll loop, and compatibility path
  are not retained. Synchronous stdio Cells use the separate `sync-command`
  world and do not link `std/system` or Cap'n Proto RPC. On child teardown, the
  host drops the Store, gives the host `RpcSystem` one second to observe normal
  transport EOF, and logs and aborts the task only as a bounded malformed-peer
  fallback.
- **The P3 transport, filesystem, and build lanes are production paths.**
  `wetware:transport@0.2.0` grants one ordered byte connection with bounded
  backpressure, host flush-gated write completion, independent orderly
  half-close, and sanitized transport failures. The P3 filesystem adapter
  provides lazy read-only CidTree/IPFS materialization and writable private
  `/tmp`. Shared filesystem policy validates directory CIDs and entry names
  before staging-path use. The pinned `wasm32-wasip3` build lane applies an
  artifact-specific import allowlist and rejects WASI 0.2 and socket imports.
  Native P3 fixtures cover transport, owner-abort cleanup, filesystem policy,
  and ABI/import validation.
- **Breaking: provider routing now uses independent object capabilities.** The
  legacy broad `Routing` interface and `routing` graft are replaced by
  provider discovery through `routing::Finder` (`routing-finder`) and host
  PeerID announcement through `routing::Announcer` (`routing-announcer`).
  Finder queries enforce the requested unique-provider count, deduplicate WAN
  and LAN results, retain at most `min(count, 16)` selected results behind a
  single-slot handoff, and use a per-request token to cancel after sink
  callback failure, epoch expiry, or a 30-second deadline that includes
  swarm-command admission. Announcer
  registrations and republication now end with their final owning authority
  epoch. Guest IPNS resolution/publication and persistent UnixFS mutation are
  removed. Canonical CIDv1/raw/BLAKE3 routing-key derivation is now the
  optional pure `wetware:routing/key@0.1.0` WIT import.
- **Wetware now owns default IPNS signing and can follow an IPNS deployment
  Stem.** `ww run --ipns-stem <name>` uses locally verified raw records as the
  authoritative deployment source. Signed EOL revokes the current generation
  even during a routing outage, while durable raw-record watermarks reject
  rollback across restarts. The installed daemon derives its default IPNS name
  from `~/.ww/identity`, signs locally, persists before publication, and
  republishes through Kubo HTTP Routing V1. Kubo 0.33 operators must enable
  `Gateway.ExposeRoutingAPI` and use the Gateway listener, which defaults to
  `http://localhost:8080` and can be set with `IPFS_ROUTING_API` or
  `--ipns-routing-url`. Wetware no longer creates or requires Kubo's `"ww"`
  signing key. The host publisher remains separate from guest provider routing.
  `rust-ipns` is temporarily
  pinned to reviewed commit `02c5ae7bf3f9568c7dbbb1308ae9299cfc7ba2d9`
  pending upstream PR #503 or a release that contains its V2-only validation
  fix.
- **Default daemon images no longer publish private host state.** Installed
  daemons import only `~/.ww/fhs` as their default deployment image. Identity
  and namespace configuration remain host-side. Updates rewrite vulnerable
  service definitions and restart the daemon when image content, default FHS
  content, or the rendered service definition changes. Explicit images and
  direct `ww run` behavior remain unchanged.
- **Deployment lifecycle now has one host-side owner.** New `ww::stem` and
  `ww::deployment` modules replace `crates/stem`, `cell::epoch`, and
  `EpochService`. The Atom Source reads `Atom.head()` at finalized chain depth
  during both bootstrap and follow mode; `HeadUpdated` events no longer drive
  correctness. Deployment epochs now start at local epoch zero on every host
  process and increment independently of Atom's contract sequence.
  `authority::Epoch` no longer contains backend provenance. Deployment
  publishes `root: None` before preparation, overlaps root preparation with
  old-kernel teardown, drains superseding updates, waits for old PID0 to stop,
  then swaps `CidTree` and publishes the rooted epoch without an intervening
  await. Static startup uses this same path without a fake Source. Root
  preparation now produces an owned `PreparedRoot`; deployment owns active,
  attempt, frozen, and retained pins. The obsolete Atom `Finalizer` is removed,
  while the observed-event `AtomIndexer` remains available for separate
  consumers. `capnp/stem.capnp` is unchanged.
- **Atom deployments now prepare advisory heads before finality.** `HeadUpdated`
  events fill one newest-wins speculative slot without changing authority;
  finalized-depth HTTP polling remains authoritative. Matching ready or
  in-flight work is reused after finalized acceptance, while mismatches and
  failures use ordinary preparation. Existing deployment pin ownership releases
  unused speculative pins after the unchanged five-minute retention window.
  WebSocket and speculative failures affect preparation latency only.
- **Cell construction and kernel launch now use separate policy layers.**
  `cell::Builder` replaces `ProcBuilder` as the canonical construction
  mechanism and exposes explicit ordinary and kernel modes. `kernel::Generation`
  now owns privileged kernel lifecycle policy. The historical root `Cell`,
  `CellBuilder`, `SpawnResult`, and `KernelOutcome` Rust APIs are removed.
  Embedders must use `cell::Builder` for low-level construction or
  `kernel::Generation` for a privileged kernel Cell. `HostImpl`, `RuntimeImpl`,
  and `ExecutorImpl` now require `EpochGuard`. Production hosts always use the
  ordinary epoch watch channel seeded at epoch zero; without Stem, the channel
  does not advance. `EpochGuard::fixed()` supports embedders and tests without
  a live sender. Cap'n Proto and WIT interfaces are unchanged.
- **The repository now publishes an interactive architecture map through GitHub
  Pages.** Reviewed map metadata generates one standalone HTML artifact after
  the existing CI checks pass. The README links to the map and its maintenance
  contract documents how contributors update it.
- **Active documentation now reflects the Rust PID0 architecture after Glia
  removal.** Current references describe ABI v3, direct `/status` composition,
  Host-owned epoch replacement, and the surviving vat and stream transports.
- **The remaining Glia implementation and directly coupled assets have been
  removed.** This removes `crates/glia`, Glia fixtures and stdlib files, and
  Glia-only benches and tests. The root build now emits the existing short
  `GIT_COMMIT` value, including its `+dirty` and fallback behavior.
- **PID0 no longer exposes the obsolete compatibility membrane.** The bare
  `/ww/0.1.0` compatibility endpoint is removed while `/ww/0.1.0/vat/*` and
  `/ww/0.1.0/stream/*` remain available. The Host↔PID0 ABI advances from v2 to
  v3 without a v2 compatibility shim.
- **The legacy Glia PID0 and its direct consumers have been removed.**
  `std/kernel` is the only active kernel. `std/kernel-glia`, `std/caps`, Glia
  init scripts, legacy example flows, and their build and test staging are no
  longer present. Rust PID0 retains the `/status` composition and lifecycle
  coverage. `crates/glia` remains for the final removal tranche.
- **The Glia shell and MCP product surfaces have been removed.** The `ww shell`
  command, its `--mcp` mode, shell WASM and schema, MCP registration and doctor
  checks, and shell-specific documentation are no longer present.
  `/version.shell_wasm_blake3` has been removed. The daemon no longer writes
  `~/.ww/run/host.json`. Container builds now pass the source revision through
  `WW_BUILD_GIT_SHA`. Tag `archive/glia-final` preserves the pre-removal state.
- **The Rust PID0 is now the default kernel.** The surviving implementation is
  `std/kernel`, and the legacy Glia implementation is `std/kernel-glia`.
  Select Glia explicitly with
  `--kernel file:std/kernel-glia/bin/main.wasm`. The default remains
  `embedded:main` with no fallback. `/version.kernel_cid` changes because the
  embedded kernel bytes change.
- **Epoch replacement now uses per-generation effective roots and fail-closed
  authority ordering.** A finalized Atom head invalidates the old generation
  before Host filesystem preparation. The Host reapplies frozen boot overlays,
  gates activation on head and effective-root pins, and starts PID0 only after
  the rooted epoch broadcast. Positively classified transient Host failures use
  jittered exponential backoff while readiness remains closed. Permanent and
  unknown Host failures exit through supervision. PID0 failures retain the L1
  lifecycle policy and are not classified by the Host. `--epoch-drain-secs` is
  deprecated and inert.
- **PID0 lifecycle E2E coverage is a kernel-independent parity harness.**
  `tests/pid0_e2e.rs` now drives one shared behavioral contract — boot/serving
  identity, host-owned replacement with replacement-byte identity via
  `X-Wetware-Cell`, rapid-update convergence, initial and replacement
  composition failure, and TTY process lifetime — against both the embedded
  Glia PID0 and the explicit `file:` Rust PID0. Glia-only observables (REPL,
  SysV init.d partial-route choreography) are quarantined in `glia_specific`,
  and Terminal/`/ww/0.1.0` guest-membrane assertions in `ww_protocol_compat`,
  so retiring either surface cannot weaken the shared oracle. No production
  code changed.
- **PID0 lifecycle is host-owned and generation-scoped.** Each PID0 instance
  now uses one captured filesystem root, graft epoch, and readiness generation.
  Epoch advances terminate the old instance before a non-interactive daemon
  starts its replacement. Interactive `ww run` exits cleanly and requires an
  explicit restart or `ww shell` reconnection. Stable structured lifecycle
  event codes report replacement and initialization failures.
- **Glia-free kernel substrate helpers.** Cap'n Proto schema-to-allowlist
  resolution now lives in `wetware-membrane`, and typed named-capability graft
  lookup now lives in `std/system`, ready for reuse by the replacement kernel
  without changing current kernel behavior.
- **HttpListener routes require target preflight before becoming live.** Newly
  registered routes remain pending until `executor.bytecodeCid()` succeeds. A failed
  preflight removes the route instead of exposing it as live with an unknown
  CID. Route liveness remains a dispatch property and no longer participates
  in PID0 readiness.
- **PID0 readiness has one authoritative transition.** Trusted PID0's private
  `kernel-ready` host call commits `KernelReadyGate` after init/init.d, and
  `/readyz` reads that same gate directly. The reverse-graft error poll,
  bootstrap acknowledgement oneshot, CLI live-route poll, and composed
  route/runtime readiness state have been removed. Initial and replacement
  init.d failures exit nonzero before the commit.
- **Cell values are ordinary tagged data.** `Val::Cell` is removed; `(cell ...)`
  keeps its syntax and early grant validation but now returns an immutable
  tagged map `{:ww/type :cell, :wasm <bytes>, :grants {...}}`. Both host
  listener paths validate the full spec through one canonical activation
  parser strictly before any WASM load, rejecting malformed or forged specs
  with a structured `glia.error/invalid-cell-spec` error while preserving
  alphabetical grant wire order. A tag-only `cell?` predicate is added, and
  the MCP adapter emits structured JSON for cell specs. Deliberate
  user-visible changes: `(type cell-spec)` is `:map`, cell specs are
  inspectable and transformable as ordinary data, and zero-grant specs are
  authority-free.

### Removed
- **Obsolete Stem wire schema and generated bindings.** Removed `capnp/stem.capnp`
  and its codegen wiring because epoch lifecycle is now host-owned.
- **Obsolete kernel ABI reporting and unused runtime scaffolding.** Removed the
  kernel ABI fingerprint/version fields from builds and `/version`, together
  with disconnected architectural machinery that had no production consumers.
  Current WAGI, RPC, capability, and wire behavior is unchanged.
- **Speculative capability discovery and grant review tooling.** Removed the
  static capability catalog and syntax-based grant linter before adoption.
  Constructive explicit child grants, structural validation, and runtime
  confinement are unchanged.

### Added
- **Opt-in Rust PID0.** A standalone Glia-free `kernel-rust` component can be
  selected through the existing explicit kernel-source controls. It installs
  the shipped `/status` composition once per host-owned PID0 generation, while
  the embedded Glia PID0 remains the default.
- **Explicit pid0 kernel source resolution.** `ww run --kernel` and
  `WW_KERNEL` select a local path, Kubo CID, or the unchanged embedded default
  with CLI-first precedence and no fallback after explicit failures. The host
  resolves exact bytes once, reports their runtime CID through a late-bound
  `/version`, and fails closed when the selected component is absent or
  malformed.
- **Current embedded pid0 lifecycle baseline.** Host integration CI now builds
  the standard WASI artifacts before launching the real `ww` binary with its
  embedded Glia kernel. The baseline pins cold-boot readiness transitions,
  `/status`, TTY stdin EOF, and clean pid0 exit propagation, while missing or
  empty standard artifacts fail instead of silently skipping.
- **Production-shaped pid0 epoch-transition coverage.** Host integration tests
  now drive real Atom head updates through finalization, Kubo, epoch
  invalidation, Glia re-graft, and init.d replacement. Coverage includes
  successful, rapid, and failed replacements, structured stale authority,
  route teardown, readiness remaining closed until activation, partial-route
  cleanup, and nonzero replacement-init failure.
- **Child-authority lifecycle and substrate scenarios.** Trusted pid0 services
  now re-graft and rerun init after structured epoch staleness; epoch-owned HTTP
  route leases clean up by identity, while readiness reflects only the current
  PID0 generation commit. Real-WASM scenarios cover explicit, attenuated,
  descendant, and late-delegated grants without changing the immutable birth record.
  Byte-loaded children receive a private empty read-only root and writable
  per-child `/tmp`; optional host-wired known-CID reads expose no CAS control
  capability or fallback while retaining their network, disk, cache, and
  eviction effects. Cancellation rolls back only pin/cache state it still owns.
- **Explicit Glia child grants.** `(cell image)` now creates a child with zero
  application grants, while `(cell image :grants {...})` transfers exactly the
  named capabilities in deterministic order. Literal duplicate names,
  non-capability values, and capabilities that cannot cross the process
  boundary fail before spawn instead of being silently dropped. Shipped init
  and example registrations now declare their grant sets explicitly, and
  likely legacy lexical-capture sites receive a migration warning.
- **Constructive authority for ordinary child processes.** `Executor.spawn`
  validates named grants before process construction and gives each child only
  its immutable `InitialAuthorityRecord`; ordinary children no longer retain
  ambient host/runtime, network, epoch/signing, stream, IPFS, or HTTP inputs,
  while trusted pid0 retains the full host graft. Child lifecycle ownership now
  clears the parent-held bootstrap and releases grant references on exit, and
  HTTP/stream listeners replay fixed registration templates without widening
  authority.
- **Immutable initial authority records.** Shared RPC helpers now decode,
  validate, retain, and re-encode ordered named capabilities, while rejecting
  empty or duplicate names without invoking opaque clients. Spawn decoding,
  grants-only delivery, and listener templates use the helpers; repeated child
  delivery returns the same immutable record.
- **Child-authority confinement security harness.** A reusable real-WASM probe
  and ordinary green characterization suite now document spawned-child
  bootstrap behavior, including the Cargo.lock-pinned same-capability/two-name
  routing gate. The former T4 lexical-capture and T5 compatibility-interface
  expected-red cases are now ordinary green regressions.
- **One-command Chess authority proof.** `cargo run -p chess --example
  authority_proof` runs the full two-host libp2p authority demonstration and
  prints a fixed 30-line transcript: identities, policy, per-principal
  outcomes, an explicit scope statement, and a single terminal `PASS`. The
  command exits non-zero with a staged `FAIL` diagnostic on any proof or
  cleanup failure, and CI verifies the exact output contract.
- **Cause-monitor cache health assertions.** `ww healthcheck
  --require-cache-enabled` fails unless `/version` reports Wasmtime's
  compilation cache as enabled with a successful in-process load or store.
  `--require-cache-warm` additionally requires a cache load and therefore
  proves reuse across processes; use it after a container restart to detect an
  ephemeral or lost cache volume. These checks do not claim to detect every
  later filesystem failure without another compilation attempt.
- **Real libp2p Chess authority evidence.** A synchronized direct-dial test
  now runs two Wetware hosts through the production authenticated VatListener
  path and proves pre-auth deadline enforcement, connection-budget release,
  unknown-login denial, one successful principal per stream, Reader/Player
  method differentiation over one shared ChessEngine, epoch expiry,
  wrong-protocol rejection, and an application-owned timeout for a
  non-responsive first method call. The complementary in-process proof covers
  targeted revocation without an epoch advance.
- **Authenticated VAT publication by default.** Trusted FHS configuration now
  calls `host :serve-vat cap "service" :auth policy`; VatListener compiles the
  policy once and constructs a fresh single-use Terminal for every inbound
  libp2p stream. Each stream has an independent challenge, login deadline,
  authenticated principal, and issued session. Service names and transport
  peer IDs do not authorize recipients. Bare publication remains available
  only through the explicit `host :serve-raw-vat` escape hatch.
- **Explicit deployer-controlled Terminal construction.** Epoch-scoped kernel
  sessions retain the lower-level `authority :guard` constructor for callers
  that need a Terminal as a first-class capability. The host validates named
  method profiles, 32-byte signing keys, duplicate recipients, and profile
  references, then constructs a fresh method/epoch/revocation-guarded membrane
  per successful login.
  Service names and libp2p peer IDs are absent from the policy API. The wire
  policy accepts compiled method coordinates for trusted FHS configuration;
  Rust configuration should prefer typed `MethodProfile::allow_method`
  selectors, which remain a configuration-safety aid rather than a boundary
  against malicious deployer code.
- **Rust-native Chess identity-to-authority proof policy.** The Chess example
  now exposes a host-side `ChessAuthorization` policy mapping verified Terminal
  signing keys to typed Reader or Player method profiles. Every successful
  login creates a new membrane boundary over the same underlying game, guarded
  by both the current runtime epoch and a key-scoped targeted-revocation handle.
  The in-process two-party RPC proof shows an unknown key receives no session,
  Reader can observe but not move, Player can move, Reader observes Player's
  shared state change, targeted Reader revocation leaves Player operational,
  and an epoch advance expires an established Player session. Proof calls have
  explicit application-owned deadlines.
- **Bounded inbound RPC admission and Terminal login deadlines.** Inbound raw
  Cap'n Proto, Terminal, vat, and stream serving paths now acquire an RAII
  connection permit before spawning per-connection work, rejecting excess
  streams once the configurable budget is full and releasing capacity on
  completion or task cancellation. Each listener defaults to 64 concurrent
  connections. Daemon, named VAT, and stream listeners read
  `WW_MAX_INBOUND_RPC_CONNECTIONS`; embedded listeners may instead receive a
  shared or service-specific `ConnectionBudget`. Terminal-gated connections
  must complete one successful login within 10 seconds by default (configurable
  via `WW_TERMINAL_LOGIN_TIMEOUT_SECS`); the connection deadline is distinct
  from the authorization backend timeout and stops unauthenticated peers from
  occupying a slot indefinitely.
- **Composable call-validity guards.** The membrane now exposes `CallGuard`
  and `GuardedPolicy`, with stable machine-readable failure codes for method
  denial, targeted revocation, and stale epochs. `EpochGuard` implements the
  shared contract. `RevocationGuard` is the targeted-revocation composition
  model; targeted revocation no longer needs a global Atom epoch advance.
- **Typed Rust method profiles for capability attenuation.**
  `membrane::MethodProfile::<Client>::allow_method(Client::method_request)`
  records the interface ID and ordinal emitted by generated Cap'n Proto request
  constructors, eliminating hand-written ordinals from trusted Rust
  configuration. Selectors must construct exactly one request and fail closed
  otherwise. This is a configuration-safety feature, not a security boundary
  against malicious profile-building code.
- **Runtime health, readiness, and provenance contract.** The localhost admin
  plane now starts before Kubo-backed mount resolution and exposes
  `GET /readyz` plus `GET /version` (source revision, optional OCI runtime
  digest, embedded kernel/shell BLAKE3 hashes, cache/degraded state).
  `ww healthcheck` provides distroless-safe liveness, readiness, and revision
   checks. Serving/admin ports are pre-bound during startup, and unexpected
   supervised-service exits now fail the process instead of remaining silent.
   `scripts/deploy_verify.sh` checks both Kubernetes `pod.status.imageID` and
   the binary's source revision after a manual promotion.
- **Local admin health endpoint.** `ww run` now starts its localhost-only
  admin endpoint on `127.0.0.1:2026` by default, including `GET /healthz` for
  future distroless exec probes. Override the bind address with
  `--with-http-admin`; pass `off` to disable it.
- **Wasmtime-managed persistent compilation cache (reliability slice 1 correction).** `ww` now delegates component-cache format, compatibility, and cleanup to Wasmtime. `WW_CWASM_DIR` selects an optional host-local cache directory and `WW_CWASM_CACHE_MAX_BYTES` sets its soft cleanup threshold (default 320 MiB). The process shares one cache policy across all canonical engines; invalid or unwritable cache configuration logs a warning and compiles uncached instead of blocking boot. Removed `ww compile`, custom `.cwasm` serialization/deserialization, and CI-produced native artifacts from the image. The local metrics endpoint reports cache state, successful loads and stores, and component compilation counts.
- **Effect tracing + capability test harness (roadmap G3/G4).** `GLIA_TRACE_EFFECTS=1` traces the perform lifecycle to stderr (dispatch target + stack depth + match, resume values, and a handler-stack dump on unhandled effects) for debugging effect routing. `ww/test` gains a capability harness: `stub-handler` (canned replies scoped via `with-effect-handler`, unstubbed methods fail closed) and `recorder` (records `(:method args...)` payloads into an atom, then delegates — replay-style record/verify testing).
- **`ww/policy` stdlib module: interposition handler patterns (P1).** New Glia module with policy-pattern effect handlers — `audit` (log + delegate), `mock` (canned replies, unstubbed methods fail closed), `budget` (at most n delegated calls, then structured denial), and `attenuate-handler` (sugar over `(attenuate ...)`, the explicit bridge from local interposition to membrane-enforced boundary authority). Enabled by two new glia primitives: `(perform* target payload)` — apply-style perform so a generic handler can delegate its `(:method args...)` payload without knowing the arity — and Clojure-style atoms (`atom`/`deref`/`reset!`), identity-compared evaluator-local mutable cells (a pinned-semantics test documents that `def` inside a closure cannot provide cross-invocation state). `retry` (delegate, re-attempt on throw up to n times) ships too, enabled by the closure macro-capture fix — the "try inside a handler yields nil" failure that originally blocked it.
- **`wetware-membrane` crate: hook-level capability attenuation.** New workspace crate implementing a schema-agnostic capability membrane on `capnp`'s `ClientHook`: calls are filtered by `(interfaceId, ordinal)` at the hook level (unbypassable by casting — typed clients, casts, and promise pipelines all bottom out in the same wrapped hook), and capabilities in results, promise pipelines, and promise resolution are recursively re-wrapped. `Policy` uses `Allowlist` and `GuardedPolicy` + `RevocationGuard` in production; a fixed-window rate-limit example demonstrates stateful policy composition outside the core enforcement surface. Denials carry a stable marker plus the denied method key for structured error routing. Not yet wired into the public ABI; the Export cutover lands separately.
- **`(attenuate ...)` on capnp-backed caps now reifies into a hook-level membrane.** Glia's `Dispatch` trait gains a `reify_attenuation` hook and a `HandledCapInner` cap representation (a cap that carries its own dispatch handler plus an opaque export payload). The kernel implements the hook: method keywords are resolved against the cap's compiled canonical schema (kebab-case → camelCase; ordinal = position in the interface's method list; unknown names fail closed at attenuation time), and the underlying client hook is wrapped in a `wetware-membrane` allowlist keyed by `(interfaceId, ordinal)`. The attenuation is therefore enforced at the capability itself and travels with it across boundaries: `extract_capnp_client` returns the membraned client, so `:listen` caps forwarding and `host :serve-vat` publish the restricted cap, and typed-client casting on the receiving side stays filtered. Local `perform` routes through the kernel's typed handler rebuilt over the membraned client, gated by the same allowlist, producing structured `:glia.error/permission-denied` (with interface id + method@ordinal keys) both locally and for membrane denials. Re-attenuation intersects allowlists and collapses to a single membrane layer. Caps without a compiled schema (e.g. dialed generic caps) fail closed pending the deferred schema-association design; pure-Glia `defcap` caps keep the evaluator-local attenuation path (they cannot cross a boundary, so that path is interposition within one trust domain, not a second enforcement mechanism).
- **`wetware-membrane`: production membrane recursion (identity, flush, reentry, collapse, bench).** The membrane now preserves capability identity across round-trips and folds stacked attenuations. A data-segment sentinel `get_brand` plus a `get_ptr`-keyed registry lets it recognise its own membranes without `Any` (and without colliding with capnp-rpc connection brands, so caps can't tunnel through the filter). A call parameter that is one of our own membranes is unwrapped to the bare backing cap before reaching the backend, restoring the identity the backend exported (foreign params pass through). Results-copy failures mid-answer now surface as the call's error via an explicit flush outcome instead of a silent empty result. Attenuating an already-membraned cap collapses to a single layer when both policies are static allowlists (intersection of key sets via the new `Policy::allowlist_keys`); stateful policies stack so their per-call state survives. Adds `benches/membrane.rs`: per-call overhead is sub-microsecond and constant per hop (ping +~357 ns, cap-returning child +~437 ns), so upstream capnp cap-table work stays deferred.

### Fixed
- CidTree and deployment roots now use canonical typed CID identity. Malformed
  root encodings are rejected before activation, and alternate valid spellings
  share root routing, listing caches, and published directories without
  changing CID versions or rewriting image DAGs.
- **CidTree directory descriptors preserve descriptor-relative path identity.**
  Nested opens retain their namespace and root snapshot instead of restarting
  from the mount root. Immutable mutation intent is rejected before lookup or
  materialization, and file/directory mismatches return deterministic errors.
- CidTree directory stubs are published only after complete validation and
  population. Failed or concurrent materialization cannot reuse partial directories.
- **Kubo directory listings now fail closed on malformed responses.**
  Ordinary and MFS listings require object envelopes and object entries,
  reject duplicate recognized fields and partial entry failures, and preserve
  valid empty listings. CidTree materialization now returns listing failures
  before creating directory stubs. (#688)
- **MFS image composition validates DAG-derived metadata before mutation.**
  CID inputs are parsed and canonicalized, and malformed representations are
  rejected. Kubo API query arguments use structured encoding so filename
  punctuation cannot alter request arguments. (#674)
- **One-shot Cells now enforce cumulative fuel authority across every grant.**
  Start functions and command execution share lifetime and per-epoch ledgers.
  Temporary epoch exhaustion suspends ongoing work until renewal. A zero
  lifetime allowance rejects execution before instantiation.
- **CidTree rejects untrusted CID spellings before host-path or Kubo use.**
  Directory walking now parses and canonicalizes intermediate directory CIDs
  before cache lookup, persisted-listing access, or Kubo lookup. File
  materialization also uses the parsed CID's canonical text for its cache path.
- **Replacement pid0 generations cannot become ready before successful
  initialization.** Readiness requires an explicit commit by the trusted PID0
  kernel through its private Component Model host
  import. The host binds that call to PID0's process-local graft generation;
  the separate network-exportable Membrane never touches readiness state, so
  stale, failed, or foreign grafts cannot activate or reactivate `/readyz`.
  Generation 0 and static no-stem behavior are unchanged.
- **Atom finalizer integration setup now waits for mined transactions.** The
  shared raw-transaction helper waits for a successful receipt before tests
  read contract state, and the finalizer integration test separates acceptance
  from mining so slower CI scheduling cannot observe a stale head.
- **Namespace bootstrap configuration now fails closed.** Namespace bootstrap
  values are validated as a single CID when written or scanned, canonicalized
  to `/ipfs/<cid>`, and reject malformed CIDs and accidental subpaths before
  Kubo-backed boot resolution can mask the configuration error.
- **Authority profiles are compiled once and shared across recipients.**
  Recipient bindings that select the same method profile now share its
  immutable method set instead of deep-cloning it per signing key, preventing
  compact valid policies from amplifying into host-exhausting allocations
  while retaining independent recipient revocation state.
- **Malformed authority policies retain decoding errors.** Cap'n Proto reader
  and UTF-8 failures in profile names, method lists, recipient keys, and
  recipient profile names now surface as `PolicyCompileError::Malformed`
  instead of misleading semantic errors derived from empty defaults.
- **Abandoned MFS merge namespaces are reclaimed conservatively.** New merge
  workspaces live under a versioned private root and carry paired random owner
  and reapable markers. After 24 hours, a later boot makes a bounded,
  best-effort sweep only of positively owned workspaces whose merge attempt
  has already ended. Active, malformed, foreign-looking, and legacy paths are
  intentionally left untouched.
- **Kubo mount resolution now survives a ready-but-stalled sidecar.** After
  the bounded Kubo identity probe succeeds, each boot-only Kubo API call used
  for namespace and mount resolution receives its own 90-second no-progress
  watchdog (`WW_KUBO_BOOT_OPERATION_TIMEOUT_SECS`, which must be positive). Kubo
  transport failures, HTTP 429, and HTTP 502/503/504 retry with capped backoff under
  the independent `WW_KUBO_BOOT_RETRY_MAX_SECS` budget (`0` retries
  indefinitely), while malformed local mounts and Kubo 4xx responses other
  than 429 fail immediately. Namespace IPNS lookups use the same bounded
  retry policy before selecting their bootstrap fallback. `/healthz` stays
  available and `/readyz` stays closed during
  retries; content transfer and ordinary DHT operations do not inherit a
  global deadline.
- **Kubo readiness is bounded without truncating content operations.** The
  IPFS client limits connection attempts to five seconds, while only the small
  local Kubo identity probe has a 30-second deadline. A listener that accepts
  TCP but never returns an identity response therefore cannot wedge the
  startup-readiness loop, without imposing that deadline on DHT resolution or
  content transfer.
- **Direct-address swarm connections.** `SwarmCommand::Connect` now passes its
  explicit address list to libp2p `DialOpts`; dialing only by peer ID discarded
  that caller-supplied route and failed with `no addresses for peer`.

### Changed
- **Ordinary children now use a grants-only bootstrap.** The distinct
  `InitialGrants` interface idempotently delivers only each child's immutable
  named grants; the temporary child `Membrane.graft()` compatibility server is
  removed. Status, shell, probe, generated-app, and example guests/spawners use
  explicit grants, while pid0 and remote authenticated `Membrane` graft
  behavior is unchanged.
- **Membrane reentry is scoped to an explicit boundary lineage.** A request
  unwraps round-tripped capability parameters only when they came from the
  same session/tenant boundary. Independently membraned parameters remain
  guarded, including across two-party RPC. `membrane` creates a new boundary;
  `attenuate` narrows authority within an existing lineage so static-policy
  collapse and backend identity restoration remain available without a
  process-global unwrap bypass.
- **Terminal authorization now constructs typed sessions asynchronously.**
  `AuthPolicy<Session>::authorize` receives the verified login identity and a
  deployer-supplied session template, then returns an owned, one-shot
  `SessionGrant`. Terminal bounds policy work with a configurable deadline,
  rechecks the epoch after asynchronous work, and commits the completed grant
  synchronously. Expected outcomes use `LoginStatus` (`granted`, `denied`,
  `invalidRequest`, `invalidProof`, `staleEpoch`, `backendUnavailable`,
  `timedOut`, or `overloaded`) alongside non-normative detail; transport and
  internal failures remain RPC exceptions. The fixed-session constructor is
  retained explicitly as a compatibility policy.
- **Authority and membrane crate names now match their roles.** The
  authentication/epoch/session crate is now `wetware-authority` (`authority`,
  `crates/authority`), while the hook-level call-filtering crate is now
  `wetware-membrane` (`membrane`, `crates/membrane`). This is a mechanical,
  pre-alpha package/import rename with no runtime or wire behavior change.
- **Removed the dormant `std/mcp` WASM adapter.** `ww shell --mcp` has been
  the sole shipping MCP runtime since the process-local cutover; the unused
  guest crate, its standalone build files, and its CI-only test invocation are
  now gone. Shared MCP/Glia adapter helpers remain in `std/caps` for the live
  process-local implementation.
- **ww-master promotion is now manual.** CI still builds and publishes the
  immutable ww image plus the IPFS release tree, but no longer mutates the
  production Deployment. Operators promote a digest through the infra
  Kustomize declaration, which records the running image in Git and makes
  rollback a normal Git revert. IPNS publication may temporarily lead or lag
  the manually promoted production image during this personal-POC phase.
- **Glia host interaction is now effect-gated (pre-alpha breaking change).**
  Standard host operations are explicit `(perform :load path)`, `(perform
  :stdout value)`, and `(perform :exit nil)` effects owned by the embedding;
  bare `load`, `println`, direct exit, and kernel PATH-command fallback have
  been removed. Capability/process operations remain `(perform capability
  :method ...)`; WASI remains the guest substrate and capability membranes
  remain the authority boundary. Shell and MCP embeddings now route output and
  exit through their respective protocol-safe host handlers.
- **`ww run` waits for kubo instead of crash-looping on boot (reliability slice 2).** The boot-critical FHS resolve hard-depends on a reachable kubo (`add_dir`/`files_cp`); previously an unreachable node propagated the error straight out of `ww run`, exiting the process. In Kubernetes that is a CrashLoopBackOff, and because every boot recompiles all wasm, a restart loop reads as *sustained* CPU (the throttle signature). `ww` now polls `/api/v0/id` with capped exponential backoff (500 ms → 15 s) before resolving, turning a hot restart loop into a nearly-idle poll and surviving a kubo restart mid-life. `WW_KUBO_WAIT_MAX_SECS` tunes the deadline: default 120 s (dev fail-fast with an error naming the override), `0` = wait indefinitely (the production posture). Adds `ipfs::HttpClient::base_url()` for diagnostics.
- **Glia effect-continuation failures now carry structured `:glia.error/*` errors.** The continuation-abandonment error (handler dropped without resuming, surfaced against a dropped one-shot resume channel), the double-resume / one-shot-violation error, and `resume` arity errors are now structured `:glia.error/*` carriers instead of plain strings, so callers can match/route on error type instead of parsing prose. Added the `:glia.error/continuation-abandoned` and `:glia.error/continuation-already-resumed` taxonomy variants (constructors, tags, and canonical schema in `crates/glia/src/error.rs`); the unhandled-effect path already failed closed with a structured `Val::Effect` carrier and is unchanged. Documented the handler-abort vs resume cleanup story in `doc/designs/glia-effects.md`. No runtime-semantics change beyond error shape.
- **Glia resumable-effects handler semantics are locked in with tests + docs.** Added focused tests pinning the algebraic-effects contract — abort-on-return (body after `perform` is skipped), exact-site resume inside a larger expression, one-shot resume, handler-forwarding-skips-self, fail-closed structured `Val::Effect` carrier for unhandled effects, async-native-handler resume, and the dynamic (invocation-time) handler-stack rule for closures/macros. Rewrote `doc/designs/glia-effects.md` to present these as test-backed guarantees plus explicit non-goals (no persisted stacks, no cross-peer continuations, no multi-shot) and corrected stale `with-handler` API references. No runtime behavior change.

### Changed
- **Public capability boundaries now carry bare capabilities (Synapse ABI removed) — BREAKING.** `Membrane.Export` is now `{ name, cap :Capability }` (was `{ name, synapse }`), and `Process.bootstrap`, `VatListener.serve`, and `VatClient.dial` carry a bare `Capability` (was `Synapse`). Deleted `capnp/synapse.capnp`, the `synapse` crate, `rpc::synapse_abi`, and the internal vat `Bootstrap.get()->Synapse` shim; the vat bootstrap slot now carries the served capability directly. Graft, HTTP/stream forwarded caps, and stdio serve all set/read the capability directly (`Export.cap`) instead of a Synapse descriptor. Introspection (`schema`/`doc`/`help`) is unaffected — it reads compiled `Schema.Node` bytes, not the wire envelope. Attenuation moves to the hook-level membrane (`crates/membrane`). Absorbs the earlier descriptor-honesty and `PayloadCodec`/`Value` cleanups (the whole Synapse schema is gone). `HOST`/`RUNTIME` schema CIDs were re-pinned (their reachable capability graph — `Host.network()` returning vat caps, `Runtime`→`Executor`→`Process.bootstrap` — changed); `ROUTING`/`IDENTITY`/`HTTP_CLIENT` are unchanged. No compatibility shim (matches the #553 cutover posture).
- **Vat and WAGI service boundaries are documented more explicitly.** Clarified that vat RPC is the long-lived stateful service surface, HTTP/WAGI is a stateless per-request adapter, and `host :serve-vat` publishes an already-exported capability rather than installing a per-request handler.
- **Public capability boundaries now use the Synapse ABI.** Added the `synapse.capnp` capability currency and descriptor validation, changed membrane exports, process bootstrap, vat serve/dial, stdio serve, graft, and HTTP/stream forwarding to carry `Synapse`, and preserved Glia's effect-handler interception before backend capability invocation.
- **CI IPFS release publishing now manages release pin retention.** The publish job adds release trees with implicit Kubo pinning disabled, explicitly pins the new release CID before publishing `ww-release` IPNS, tracks only CI-owned release CIDs in `/data/ipfs/ww-release-pins.txt`, retains the latest 10 releases for rollback, and prunes/gc's stale managed pins after IPNS has moved. Local Makefile publish targets now use `ipfs add --pin=false` and pin explicitly only for durable publishes.
- **Vat transport now publishes existing capabilities by service name.** Replaced schema-CID vat listener publication with `VatListener.serve(cap, protocol)` and `VatClient.dial(peer, protocol) -> Capability`; Glia now spawns cells explicitly, imports `Process.bootstrap`, and serves the returned cap. Stream listeners can receive graft caps, and examples/docs now use ordinary service names while schema CIDs remain metadata.
- **Atom integration test dependencies are preflighted.** `make test` now initializes the `forge-std` submodule before running workspace tests, and direct `cargo test -p atom --tests` users get a clear skip reason when Foundry tools or `contracts/stem/lib/forge-std` are unavailable.
- **Host workspace dependency versions are centralized (#539).** Added shared `[workspace.dependencies]` pins for common host-workspace crates and converted member manifests to `workspace = true` where versions should move together, while leaving intentional duplicate dependency families such as `rand` 0.8/0.9 and upstream-owned parser/runtime stacks alone.
- **CI now exercises the full host workspace for Rust lint/build/test coverage (#537).** Pull request checks run clippy with `--workspace --all-targets`, build host workspace test binaries with `--workspace --tests`, and run host workspace tests instead of checking only selected packages or the root default member.
- **Epoch-guarded HTTP redirects are revalidated against the original allowlist (#533).** The RPC HTTP client follows redirects only when each target stays on `http`/`https` and matches the configured host allowlist, preserving useful redirect behavior without allowing redirects to escape host authority checks.
- **MCP/Glia adapter helpers are shared across shell and standalone MCP paths (#538).** Moved Glia string escaping, safe action validation, MCP tool-call expression rendering, `Val` JSON conversion, and structured Glia error serialization into `std/caps::mcp_adapter`; both `ww shell --mcp` and `std/mcp` now use the shared implementation while keeping their intentionally different tool surfaces table-driven.
- **Examples now default to shell-forward demos with explicit Glia snippets.** Example READMEs now guide users through daemon + `ww shell` flows (`load glia/register.glia`, plus `serve`/`consume` snippets where relevant), per-example demo wiring moved from `examples/*/etc/init.d/*.glia` into new `examples/*/glia/*.glia` snippet files, and `doc/images.md` now documents init.d boot as deployment guidance rather than the demo default.
- **AutoNAT v2 probe observability exposed with bounded history (#512).** Added a ring-buffered `nat_probe_events` surface in runtime `NetworkState` (tested address, probing server peer ID, result, timestamp), wired capture from `AutonatV2` events, and exposed operator JSON at admin `GET /host/nat` alongside existing node-level `nat_status`.
- **`system.Ipfs` read API is now stream-only (`read -> ByteStream`).** Removed `Ipfs.readStream` and changed `Ipfs.read` to return `ByteStream`, consolidating capability attenuation to a single read method while retaining chunked daemon-backed transfer semantics for `/ipfs`, `/ipns`, and `/ipld` paths.
- **`ww shell --mcp` now runs MCP process-local in the shell path (#508).** Replaced daemon-spawned `std/mcp` WASM execution with a process-local MCP JSON-RPC loop in the CLI that reuses shell dial/login/graft auth flow and local Glia evaluation, while keeping daemon-backed transport/auth/capability dispatch unchanged.
- **`system.Ipfs` now supports chunked reads for large payloads (#511).** Added `Ipfs.readStream(path)->(stream :ByteStream)` to `system.capnp`, implemented daemon-side streaming bridge over the existing grafted capability (no shell→Kubo direct coupling), and switched process-local `ww shell` IPFS-family `load` paths to consume chunked bytes with compatibility fallback to legacy `Ipfs.read`.
- **Cap'n Proto schema boundary split for `stem`/`auth`/`membrane`/`system` (#509).** Moved signer/identity/terminal/membrane/export types out of `stem.capnp` into dedicated `auth.capnp` and `membrane.capnp`, rewired `system.capnp` exports to the new membrane schema, updated build/codegen wiring across host/std/examples, and pinned key type IDs/schema CIDs in tests to guard wire/introspection compatibility during the migration.
- **Runtime WASM load size limit raised to 8 MiB.** Increased `MAX_WASM_BYTES` in the runtime load path from 2 MiB to 8 MiB so practical guest binaries (including current standard-library shells) load without tripping size validation, while retaining a global upper bound for untrusted code.
- **`ww shell` no-arg discovery is now runtime-state based (mDNS removed).** `ww run` now publishes live local dial targets to a host-state file (`$WW_HOST_STATE_PATH` override, else runtime-dir fallback) and `ww shell` resolves candidates from that file instead of multicast mDNS. This makes local attach deterministic on hosts where multicast is unavailable/restricted and keeps discovery independent of LAN policy quirks.
- **Removed deprecated Wasmtime async config calls.** Dropped no-op `Config::async_support(true)` calls across runtime/host/test engine setup to keep `clippy -D warnings` clean on current Wasmtime.
- **Routine cruft cleanup in membrane and shell code paths (no functional behavior change).** Simplified two synchronous membrane tests by dropping unnecessary async wrappers, strengthened membrane construction coverage with an explicit "builder not invoked on construction" assertion, and removed one `unwrap()` plus an internal TODO tail from `ww shell` candidate-selection error handling.
- **Glia capability authority and isolation primitives expanded (pre-alpha breakage accepted).** Capability authority now matches by per-instance `cap_id` (not `schema_cid`), `defcap` creates Glia-native capability servers with introspectable descriptors, `attenuate` enforces method allowlists with nested-intersection semantics, and `isolate` accepts flat `:env` imports in a fresh restricted context (capabilities are inferred by value type; non-cap imports must be authority-free). Closure/macro imports reject authority-bearing captures with offender diagnostics.
- **Kernel now treats `import` as a first-class capability and extends cap introspection for dynamic Glia caps.** pid0 binds `import` via the normal capability mediation path, and `schema`/`doc`/`help` resolve runtime metadata from `defcap`/attenuated capability values before falling back to the core schema registry.
- **CLI wiring cleanup and documentation alignment.** Consolidated daemon restart/remove and Claude MCP availability checks into shared helpers, and aligned runtime/CGI documentation comments with current behavior.
- **Startup resilience and build-target compatibility hardening.** Startup-critical service wiring now returns typed errors instead of panicking (swarm/epoch/executor/compiler boot), compile worker pool startup degrades safely, and build-time CID embedding now resolves from `CARGO_TARGET_DIR` when set.
- **Daemon install no longer depends on `~/.ww/config.glia`.** `ww daemon install` now renders launchd/systemd service definitions directly from flags/env/defaults, removing the extra host-side Glia config control plane.
- **Routing capability gains write-path v1 mutation surface (CID-transform API).** Added explicit mutation methods that take a base CID and return a new root CID: `mkdir`, `writeFile`, and `remove`, plus `publish` for IPNS updates with optional compare-and-set (`expectedCurrent`) conflict checks. This keeps reads on WASI paths while making writes explicit, attenuable effects with no hidden mutable daemon root.
- **`ww shell` now evaluates Glia locally while keeping remote transport/auth unchanged (#506).** `ww shell` dials `/ww/0.1.0`, authenticates through `Terminal(Membrane)` with the local identity key (`WW_IDENTITY` or `~/.ww/identity`), grafts daemon capabilities, then runs REPL eval in-process in the CLI (no daemon-side `runtime.load(shell.wasm)`, `executor.spawn`, or `process.bootstrap` on connect). `/ipfs`, `/ipns`, and `/ipld` path reads route through grafted `system.Ipfs.read`; shell still has no direct Kubo coupling.
- **`ww run` now requires a persistent identity by default.** Identity resolution no longer silently falls back to ephemeral keys when `--identity` is missing or points to a nonexistent file. Default lookup is `~/.ww/identity`; if absent, startup fails with a clear message and remediation. Operators can explicitly bypass with `--insecure-ephemeral` (named insecure on purpose), which restores prior ephemeral behavior for quick trial runs.
- **Removed `~/.ww/config.glia` daemon control-plane dependency.** Daemon service definitions are now rendered directly from CLI/env/defaults in `ww daemon install` instead of reading/writing `config.glia`. This removes overlap with pid0 Glia scripts and keeps host config source-of-truth in flags/env.
- **Admin UDS interface removed; shell transport is now libp2p-first.** The daemon-side UDS admin service remains removed, and shell connectivity is now through the replacement libp2p + terminal-auth path.
- **Filesystem data-plane contract tightened: backend is now root-layer-only and `perform fs` reads are removed.** The shell/MCP evaluation wrapper no longer routes data-plane reads through `(perform fs ...)`; filesystem reads now go through WASI path I/O (`load`, `import`, `/ipfs/...`, `/ipns/...`). The legacy `fs` handler has been removed. Backend virtual mount resolution now rejects targeted mounts (`source:/guest/path`) and accepts root layers only; `ww run` enforces this early with a CLI preflight error that lists offending mounts. Docs updated across `doc/shell.md`, `doc/capabilities.md`, and `doc/architecture.md` to reflect the single-path model.
- **CompilationService now uses a dedicated worker pool with in-flight dedupe.** The compiler subsystem moved from single-thread compile handling to a fixed worker pool (`WW_COMPILE_WORKERS`, default derived from CPU count), keys cache entries by `(wasm_blake3, engine identity)`, and coalesces concurrent duplicate compile requests so one cold compile serves all waiters.
- **Shell local discovery moved to mDNS (no lockfile/runtime-record dependency).** No-arg `ww shell` now discovers local candidates over mDNS, prefers deterministic identity matches, auto-connects only when unambiguous, and refuses to guess on multi-result ambiguity (explicit target required). Interactive multi-select UX is tracked separately in #479.
- **`ww shell` now handles multi-result mDNS discovery in both TTY and non-TTY flows.** When multiple hosts are discovered and identity preference is not decisive, TTY sessions now prompt for interactive selection. Non-interactive sessions fail with explicit next steps and support `--select <index|peer-id>` for deterministic scripting.
- **CLI integration smoke coverage for shell/daemon flows.** Added process-level tests that verify `ww shell` arg-contract errors (`--select` conflict with explicit multiaddr, identity requirement enforcement) and `ww daemon install` service-file rendering (`--listen`, `--identity`, and no `config.glia` dependency) under isolated `HOME`.
- **Deterministic non-TTY ambiguity test coverage for `ww shell` discovery.** Added a debug/test-only discovery fixture override (`WW_TEST_MDNS_CANDIDATES`) plus integration and unit tests to assert that ambiguous non-TTY discovery fails with actionable guidance (`--select` or explicit multiaddr), without relying on live mDNS timing.
- **CLI module boundary cleanup (no behavior change).** Extracted daemon-management helpers, namespace command handlers, and doctor checks from `src/cli/main.rs` into `src/cli/daemon_cmd.rs`, `src/cli/ns_cmd.rs`, and `src/cli/doctor_cmd.rs`, leaving `Commands` as thin delegators. This reduces `main.rs` surface area and improves maintainability while preserving existing command behavior.
- **Runtime load path now supports staged component precompilation via a dedicated compiler service.** Added `ProcBuilder::with_component(...)` so executor spawns can instantiate precompiled components instead of recompiling WASM on worker threads, threaded an optional compile-request channel through runtime construction, and wired daemon startup to spawn `CompilationService` and pass it into kernel/admin runtimes. This keeps behavior compatible while moving CPU-heavy compile work off the executor hot path.

### Removed
- **Duplicate Cell IPFS RPC read surface (#684).** Removed the fixed
  `Membrane.graft().ipfs` field and `system.Ipfs.read`; Cells use WASI filesystem
  paths for supported content reads. Host-internal Kubo operations and provider
  routing remain separate.
- **Glia `isolate` special form removed.** Deleted `isolate`, its `RestrictedDispatch` dispatcher, all isolate tests, and `doc/isolate.md` plus README references. `isolate` overlapped two responsibilities now owned separately — attenuation by the capability membrane and isolation by spawning a cell — and its confinement could not be made sound under Glia's dynamic effect-handler scope (a capability minted inside an isolate observed ambient handlers at its call site, and flipping to definition-time scope would reopen handler-smuggling in the other direction). Free-variable / capability-status analysis (`is_cap_free`/`compute_cap_status`) is retained; it is used by all `fn`/`macro` creation, not just `isolate`. `TODOS.md` records the bar for any future membrane-backed replacement.
- **Legacy capability schema sidecars and incomplete examples.** Removed `Export.schema`, schema-bin/`.capnpc` forwarding and lookup paths, schema-byte extra-cap tuples, and the incomplete `auction` and `mindshare` examples.
- **Stale `cell.capnp` WASM custom-section plumbing removed.** Deleted core RPC custom-section extraction/decoding, `cell.capnp` schema/codegen, public `cell_capnp` exports, and obsolete docs/comments that claimed WASM metadata selected raw/http/vat cell behavior. Listener registration now relies on explicit parameters only.
- **Farcaster Snap/JFS host plumbing removed from core.** Deleted `rpc::jfs`, `CgiRequest.verified_snap`, WAGI `X_SNAP_*` env injection, and the top-level snap HTTP listener e2e. Snap/JFS behavior now lives only in `examples/snap-hello-rs/`, which reads ordinary WAGI-forwarded HTTP headers like any other example cell.
- **Legacy `perform fs` compatibility handler removed.** The deprecated `fs-handler` fallback in `std/caps` has been deleted; callers must use WASI path I/O for reads and the routing write-path API for mutations.
- **`std/lib/ww/fs.glia` and `std/lib/ww/routing.glia` — pure-veneer modules.** Both were 1-line pass-throughs over the bound `fs` and `routing` capabilities (`(defn read-str [path] (perform fs :read-str path))` and four analogous `routing/*` shims). Zero internal callers across the repo. The wrappers obscured the canonical `(perform <cap> :<method> args)` cap-dispatch idiom without abstracting anything, and the names sustained the fiction that `ww/fs` was "the filesystem module" when `fs` is the underlying capability and the only thing doing work. Also gone: the pure-Glia `ipfs-path` / `ipns-path` constructors (trivial `(str "/ipfs/" cid)` inlines) and the incomplete `cid?` predicate (missed several valid CIDv1 multicodec prefixes — `bafr`, `bagu`, `bagy`, … — and wasn't fs-related to begin with). `doc/capabilities.md` updated: the "Content access" section now shows `(perform fs :read-str path)` directly instead of advertising `fs/read*` wrappers; the env-bindings table entry switches from "Glia functions" to "capabilities" framing. The `fs` and `routing` capabilities themselves are unchanged — still bound at env startup (`std/shell/src/lib.rs:260-274`); only the redundant module veneer is gone. Both modules were introduced earlier in `[Unreleased]` and never shipped in a release, so zero external migration burden.
- **`ww shell` "AI agents:" startup hint.** The line `AI agents:  ipfs cat /ipns/releases.wetware.run/.agents/prompt.md` is gone from `src/cli/shell.rs`. The hint pointed at a host-shell command (`ipfs cat`) that's awkward to surface from inside a Glia REPL (the user can't paste it), and the obvious Glia-form rewrite — `(perform fs :read-str "/ipns/…")` — fails today because the WASI fs interceptor (`crates/cell/src/fs_intercept.rs:481-520`) only recognizes `ipfs/<CID>/…` paths (`parse_ipfs_path` at line 72 strips the `ipfs/` prefix; there's no `ipns/` sibling). `/ipfs/<CID>/…` reads through the cap *do* work — `open_ipfs` lazily materializes content from the pinset cache — so a hint pointing at a stable CID would work today; what's missing is IPNS resolution at the intercept layer (or a sibling cap method that calls Kubo `name/resolve` first, then routes through the existing pinset path). Restoring a pasteable Glia-form hint is the natural reward for that follow-up.

### Fixed
- **Installer-facing IPNS releases can no longer roll back to older Git
  revisions through CI.** Release trees now carry their full master commit SHA,
  CI retains up to GitHub's 100-run concurrency limit, and the publisher checks
  Git ancestry before moving `ww-release`. Equal revisions are a no-op; stale,
  divergent, malformed, and non-master revisions fail closed. The remote
  publisher also rechecks the previously observed CID immediately before
  updating IPNS, so pointer changes during staging or retry fail closed.
- **IPFS release publishing ignores stale daemon pods.** The CI publisher now
  selects a non-terminating, Ready IPFS daemon pod before staging or executing
  a release publish, and reselects one for each staging or publish retry,
  rather than attempting `kubectl exec` against the first label-matched pod
  record.
- **Production `/status` route is packaged with the deploy image.** The deploy
  context now includes both the status WASM and its init.d registration script
  in the kernel layer, so the post-rollout health check exercises a registered
  WAGI route instead of receiving `404 no handler for /status`. PR CI statically
  guards that packaging contract before deployment.
- **Baked `.cwasm` artifacts are now actually used at boot (#587).** The pid0/boot compile path (`cell::proc`) compiled directly with `Component::from_binary`, bypassing the `WW_CWASM_DIR` cache that #584 wired into the `CompilationService` — so the precompile win was forfeited exactly where boot CPU is spent. The direct path now goes through `cwasm::load_or_compile` (same fallback-on-any-mismatch semantics), and the last stray duplicated wasmtime engine config (`launcher.rs`) is routed through `cell::engine::wasm_engine_config`. Verified live: boot logs `loaded precompiled component` for the kernel.
- **Kernel no longer crash-loops when a mounted cell registers an HTTP route (#586).** The status cell's `(perform host :listen ...)` panicked inside guest capnp-rpc (`write_descriptor` `unreachable!`) and pid0 exited — in production this took master.wetware.run down for ~9 minutes on 2026-07-22. Root cause (upstream capnp-rpc): receiving a `senderHosted` descriptor for an already-held import constructed a duplicate wrapper `Client`, clobbering the connection's downcast map; dropping the duplicate left a dead weak, and the next outgoing message carrying the original capability hit `Client::from_ptr() == None`. Fixed in a wetware fork of capnp-rpc 0.25.1 (`[patch.crates-io]`, host workspace + all guest workspaces): the import path now reuses the existing live wrapper (mirroring the promise path), and `write_descriptor` degrades a residual stale-map entry to a foreign-cap export instead of panicking. Regression test upstreamed with the fix (reproduces the exact panic on pristine 0.25.1). Remove the patch when the fix lands upstream (filed: capnproto/capnproto-rust#672). With the fix, the full status-cell flow works end to end — mount → init.d → route registration → WAGI spawn — verified with a live `GET /status` returning 200.
- **`ww/test` actually registers and runs tests now.** The registry used `def` from inside `deftest`, which writes the closure's own root rather than the module's — so `*tests*` never grew and `run-tests` always reported "0 tests, all pass" (false green, wetware/ww#574). The registry is now atom-backed (`reset!`/`deref`), and `run-tests`/`reset-tests` read/clear through the atom. End-to-end regression tests: registration count, a pass+fail run reporting accurate counts, assert-throws, and reset.
- **Closures now resolve macros reached through expansion.** A closure whose body called a macro that expands to reference another global (e.g. `try` → `try-catches`) returned `nil`: closures capture only their free variables, computed on the un-expanded body, so the hidden global was never captured and the expansion fell through to host dispatch. `(defn f [] (try (throw 1) (catch _ e e)))` reproduced it. Slim closure capture now also retains every macro in scope (macros are authority-free, so cap-status detection is unaffected). Unblocks effect handlers and stdlib code that use `try`/structured error handling inside a `fn`.
- **Synapse graft and process bootstrap exports now carry real invokables.** Core membrane graft exports and `Process.bootstrap()` now write Synapses backed by the actual capability clients instead of placeholder/noop invokables, preserving the public Synapse ABI while keeping the existing placeholder test helpers available.
- **WAGI cell provenance header lookup no longer panics on malformed executor CID responses (#557).** `HttpListener` now logs malformed or undecodable Executor bytecode CID results and falls back to `X-Wetware-Cell: unknown`, matching the existing RPC error fallback.
- **IPFS release publishing now fails boundedly instead of hanging indefinitely.** The GitHub publish job has a 30-minute cap, each VPS publish attempt is wrapped in a 12-minute timeout, and the release publish script applies explicit timeouts to IPFS add, pin, IPNS publish, and DHT provide operations.
- **IPFS release publishing no longer depends on flaky `kubectl cp`.** The VPS release tree is streamed into the IPFS pod as a tar archive over `kubectl exec -i`, avoiding repeated short `context deadline exceeded` failures from the Kubernetes copy helper.
- **CI IPFS release publishing now tolerates slow pod staging.** The publish helper uses a unique pod staging path, retries `kubectl cp`, keeps repo stats and pod cleanup best-effort, and logs each production publish phase so slow k3s API behavior is diagnosable without changing release pin retention semantics.
- **WAGI HTTP requests now time out and kill hung cells (#535).** `HttpListener` bounds each spawned request's stdin/stdout/wait phase with a 30s wall-clock timeout, returns `504 Gateway Timeout` on expiry, and calls `Process.kill()` best-effort while preserving the existing oversized-response kill path.
- **Epoch advances now update the live CidTree root before broadcasting (#536).** Daemon startup wires the runtime `CidTree` into `EpochService`, so epoch commit handling swaps the virtual filesystem root to the committed event CID before the delayed epoch notification is released.
- **`/status` host introspection now degrades instead of hanging during cold start (#534).** Bounded best-effort timeouts around `host.id`, `host.addrs`, and `host.peers` let slow startup host RPCs render individual JSON fields as `null` instead of blocking the status response indefinitely.
- **Membrane schema CID snapshot repaired.** Rebaselined the pinned `IDENTITY_CID` test to the current generated schema CID and corrected stale docs/comments that described schema CID as capability authority identity; capability-effect matching is by per-instance `cap_id`.
- **Executor export-policy readiness now waits on explicit bootstrap-not-ready errors.** Executor spawn now polls for export policy readiness with exact error-code matching and a bounded timeout, avoiding brittle string matching while preserving fail-fast behavior for unrelated bootstrap failures.
- **FS interception IPFS materialization now streams directly to staging files in hot paths.** `open_ipfs` and `ResolvedNode::CidFile` no longer require `Vec<u8>` fetch-then-write flows for cache materialization, and instead use direct stream-to-path cache APIs to reduce peak memory pressure under large content reads.
- **IPFS cache/pinner now supports streaming-to-path materialization to avoid forcing full in-memory payload buffers in downstream callers.** Added `fetch_to_path` and `fetch_path_to_path` across the cache/pinner substrate and implemented streaming HTTP-to-file writes in the IPFS client (`cat_to_path`), so consumers can materialize large content directly to staging files instead of requiring `Vec<u8>`-only fetch flows.
- **`ww shell` local-daemon connect path now survives bootstrap/export mismatch and stream-start timing races.** Kernel startup now exports a real bootstrap membrane via `system::serve` (instead of run-only wiring), with `KernelBootstrap` forwarding `graft()` once the host membrane is ready; this restores the expected bootstrap capability shape for shell login/graft flows. On the client side, shell stream open now retries within a short bounded readiness window to avoid premature failures while daemon-side listeners finish coming up. Also fixed an executor edge case where a dropped kill channel could busy-loop until child exit; kill-watch now disables cleanly and awaits natural process completion.
- **`ww shell` no-arg discovery is mDNS-live again.** Restored mDNS behavior wiring on both host and shell client swarms, and removed the hard disable gate that forced discovery to return no candidates outside test overrides. `ww shell` without an explicit multiaddr now performs real local mDNS discovery again.
- **Host NAT policy is now driven by AutoNAT v2 probes with hysteresis, without regressing Kad/relay side effects.** NAT state transitions now come from aggregated v2 probe outcomes (success/failure thresholds), then drive the existing side effects deterministically: `NetworkState` update, WAN Kad mode switch, and relay reservation attempts on private transition. Relay inflight accounting now unwinds on non-success terminal paths (`OutgoingConnectionError`/`ConnectionClosed`) so failed relay attempts cannot leak capacity.
- **`ww shell` now fails fast on dial errors and avoids self-dial identity collisions.** The shell client swarm now uses an ephemeral transport peer ID (while keeping the persistent local identity for terminal login signing), preventing libp2p self-dial rejection when daemon and shell share the same key. Dial failures now propagate immediately through the connection channel as actionable errors instead of surfacing as generic connect timeouts.
- **`ww shell` eval output no longer races the next prompt redraw.** The rustyline thread loops on `readline(PROMPT)`, which draws the next prompt the instant a line is forwarded over the bridge channel. The async eval loop then `eprintln!`d / `println!`d its result *after* the new prompt had already been drawn, smashing the result text onto the live prompt line (cosmetic enough that the user had to hit Enter to recover a clean cursor). Fix in `src/cli/shell.rs`: wire `rustyline::ExternalPrinter` from the editor thread back to the async loop via a `tokio::sync::oneshot` channel and replace every `eprintln!` / `println!` in the eval branch with `printer.print(format!("…\n"))`. The printer cooperates with rustyline's raw-mode state to clear the current line, write the message, and redraw the prompt — the canonical concurrent-stdout pattern for readline-style libraries.
- **`/ipfs/<cid>/<subpath>` reads now fetch the addressed subpath content instead of root CID bytes.** `open_ipfs` now routes subpath misses through a subpath-aware cache/pinner fetch path (`fetch_path`) that resolves via Kubo `cat /ipfs/{cid}/{subpath}` and stages bytes at `staging/<cid>/<subpath>`. This fixes subpath reads under directory CIDs that previously attempted to materialize flat root bytes into nested file paths.

### Changed
- **`ww shell` prompt sexified.** Replaced the plain `/ > ` with `/ ❯ ` (U+276F HEAVY RIGHT-POINTING ANGLE ORNAMENT) and dimmed the leading slash via ANSI SGR 2. New `const PROMPT` in `src/cli/shell.rs` carries the styled string; rustyline 15's `tty::width::width` (`crates.io rustyline-15.0.0/src/tty/mod.rs:122-150`) strips ANSI escape sequences from prompt-width calculation natively, so the libreadline-convention `\x01..\x02` invisible-region markers aren't needed (and emitting them puts garbage glyphs in the terminal because most emulators don't render SOH/STX as no-ops — first cut shipped with them and produced a phantom-tab gap before the cursor).
- **libp2p swarm-thread CPU relief: dial-pressure caps + inline ambient kad refresh.** Profiling (10s `sample` on a daemon running 1h13m) showed the dedicated `swarm` thread saturated with QUIC TLS handshakes — ~50% of busy-time in `curve25519_dalek::scalar_mul::vartime_double_base::spec_avx2::mul`, called via `libp2p_tls::Libp2pCertificateVerifier::verify_tls13_signature` -> `libp2p_identity::PublicKey::verify` -> `ed25519_dalek::verify`. The swarm runs on a `tokio::current_thread` runtime and rustls's verifier traits are synchronous, so Ed25519 verifies serialize through the swarm task even though 7 executor cores sit idle. Companion 5-minute peer-churn measurement confirmed the storm pattern: every ~5 minutes (matching the libp2p kad WAN `bootstrap_interval` default of 300s), conn count climbed 10->300 in under a minute with CPU spiking 50-80%, then decayed back. This change attacks the *rate* and *fan-out* of verifies; the *where they run* axis is addressed separately in #456/#457 (multi-thread runtime). The two changes are complementary: fewer verifies AND those that remain parallelize across cores. **Commit 1 (static dial-pressure caps):** added `libp2p::connection_limits::Behaviour` to `host::Behaviour` with `pending_in/out=16` and `established_in/out=64`. Values picked by surveying lighthouse (5/16 pending, ~180/220 established around `target_peers=200`), forest (300/300 around `target=75`), and kubo (`LowWater=32`, `HighWater=96`). Added `with_dial_concurrency_factor(NonZeroU8::new(1))` to the swarm config -- single most impactful change per lighthouse's prior art, since libp2p's default factor=8 means each peer with N advertised addresses fires up to 8 simultaneous handshakes per peer (happy-eyeballs). Lowered `kad::Config::set_replication_factor` from default 20 to 16 on both WAN and LAN configs (conservative reduction; surveyed projects all stay at 20, so this is the picked-value most likely to bite later if lookup completeness becomes important). Jittered the WAN periodic bootstrap interval in `[300, 600]s` seeded by the tail 8 bytes of the local PeerID: synchronized fleet starts (rolling deploy, mass restart) otherwise cause synchronized bootstrap storms on shared upstream peers; PeerID-seeded for deterministic per-host behaviour with no cross-host correlation. Startup-only jitter (not re-jittered per cycle) -- PeerIDs already produce divergent intervals across hosts, so re-jittering would require driving bootstrap manually instead of via libp2p's built-in periodic timer, which is more code for marginal gain. LAN periodic bootstrap (None) unchanged. **Commit 2 (inline ambient kad refresh):** random-walk timer in the swarm event loop's `tokio::select!` issues `kad.get_closest_peers(PeerId::random())` on both WAN and LAN DHTs with exponential backoff (1s -> 60s, doubling). Forest-inspired (ChainSafe/forest runs a similar loop in their discovery service). Random walks complement the forced periodic bootstrap (a brief synchronized burst against seed peers) with a continuous, cheap, naturally desynchronized refresh source -- bootstrap is for liveness against known peers, walks are for coverage of fresh keyspace. Inline in the swarm loop's select! rather than a spawned task posting commands through a channel: DHT maintenance is internal to the swarm, not an external command, so it doesn't belong on the `SwarmCommand` channel cells/RPC use for user-facing operations like `provide` and `find_providers`. **Known limitation:** `kad::Config::set_automatic_bootstrap_throttle` is marked `pub(crate) #[cfg(test)]` in libp2p-kad 0.47 (behaviour.rs:443), so we cannot override the identify-triggered bootstrap throttle to our preferred 30s value. The upstream default (`bootstrap::DEFAULT_AUTOMATIC_THROTTLE = 500ms`) remains in effect. The other caps in this PR (`pending_outgoing=16`, `dial_concurrency_factor=1`) bound the actual work per auto-bootstrap event, so we're not catastrophically affected. Documented inline on both kad configs. Recovery path if 500ms proves too aggressive in practice: upstream PR to make the setter public (cleanest), fork libp2p-kad (heavy), or gate identify events at our level before they hit the swarm.
- **`SwarmService` now uses a multi-thread tokio runtime so QUIC handshake Ed25519 verifies parallelize across cores (#456).** Every QUIC connection goes through `libp2p_tls::Libp2pCertificateVerifier`, which calls `libp2p_identity::PublicKey::verify` → `ed25519_dalek::verify` — a synchronous, CPU-bound ~150-300µs/call function. With the previous `current_thread` runtime, every concurrent handshake serialized through one thread; a `sample` during a kad bootstrap storm showed ~50% of swarm-thread busy time in `curve25519_dalek::scalar_mul::spec_avx2::mul` even though other cores sat idle. The fix is a single-line runtime swap in `src/services.rs::SwarmService::run`: `Builder::new_current_thread()` → `Builder::new_multi_thread().thread_name("ww-swarm-worker")`. libp2p-swarm already spawns each connection upgrade as its own `tokio::spawn` task (`libp2p-swarm-0.46.0/src/connection/pool.rs:482`); under `multi_thread`, tokio's scheduler distributes those tasks across worker threads automatically, so verification runs in parallel without any change to the verifier itself, libp2p-tls, or libp2p-quic. The Swarm's outer event loop (`select_next_some().await`) still runs on the `swarm` OS thread via `block_on` — that single task is libp2p's design and not splittable — but it no longer co-hosts the verification load. Worker threads are named `ww-swarm-worker` so `sample`/`ps`/tracing-per-thread can pin verification load to its source instead of the generic `tokio-runtime-worker`. Why this is *not* the `spawn_blocking` pattern the issue's acceptance criteria mentioned: rustls 0.23's `ServerCertVerifier` trait methods are synchronous (no `Deferred` variant, no async sibling trait), so wrapping the inner call in `spawn_blocking` forces a `block_on` on the `JoinHandle` from inside a sync function — which re-blocks the swarm thread and defeats the purpose. And libp2p-tls hard-codes its verifier in `make_client_config`/`make_server_config` while libp2p-quic stores the resulting rustls config in private fields, so there's no downstream seam to install a custom verifier without forking two crates. `multi_thread` is the simplest fix at the right layer: the spawn-per-upgrade infrastructure was already there; we were just funneling it through one thread. `Swarm<host::Behaviour>` and the `SwarmService::run` future are both `Send` (all our `NetworkBehaviour` fields are stock libp2p types with strict Send bounds), so no Send-bound regression is possible — verified via `cargo build`. Approaches 1 (rustls async escape hatch — doesn't exist), 2 (fork libp2p-tls — wouldn't help, the trait is sync), and 4 (eager bootstrap-peer verification cache — partial fix, security review pending) from the issue body are documented in `doc/runtimes.md` as deferred/not-viable. Other services keep `current_thread`: `EpochService` (single linear L1 consumer), `AdminUdsService` (Cap'n Proto RPC drivers are `!Send`), `ExecutorPool` workers (`wasmtime::Store` is `!Send`, requires `LocalSet`). Module docstring at `src/services.rs:1-12` updated to capture the SwarmService exception. New `doc/runtimes.md` covers the full thread-per-subsystem layout, the rationale for each runtime choice, and the per-connection-spawn detail that makes the multi-thread switch work without further changes.
- **CI `Require changelog entry` skips pure-docs PRs.** `.github/workflows/changelog.yml` now classifies changed files: paths matching top-level `*.md`, `doc/**`, `docs/**`, `.github/**`, or `.agents/**` are docs; anything else is code. CHANGELOG entry is only required when at least one non-docs file changed. Unblocks docs-only follow-up PRs (e.g. #453) without forcing a synthetic CHANGELOG line.
- **`ww shell` now connects over a Unix Domain Socket — `ww shell` is finally usable end-to-end.** Replaces the libp2p-based client/server pair with a UDS-only local admin gate at `~/.ww/run/<peer-id>.sock` (FS permissions on the run dir ARE the auth boundary — matching `/var/run/docker.sock`, `~/.ipfs/api`, `~/.podman/podman.sock` convention). New host-side service `src/admin_uds.rs::AdminUdsService` lives alongside `SwarmService` and `EpochService`: own thread, `current_thread` runtime + `LocalSet`, constructs its own `Runtime` client over the daemon's shared backing state (network_state, swarm_cmd_tx, ipfs_client, etc.), pre-loads `shell.wasm` at startup so per-connection spawns skip the wasmtime AOT compile, binds the UDS with stale-socket recovery (probe-then-unlink-then-rebind on `EADDRINUSE` per `ECONNREFUSED`; fail-loudly if another daemon answers the probe), and writes `<peer-id>.json` metadata alongside (peer_id, multiaddrs, started_at RFC 3339, pid, version) for `ww status`/MCP tooling consumers. Per-connection bridge: `tokio::net::UnixStream` (compat-adapted) → existing `handle_vat_connection_spawn` (generic over `AsyncRead + AsyncWrite + 'static`, no transport-specific code needed). The spawned shell cell receives the full graft membrane (`host`, `runtime`, `routing`) — admin scope is exempt from epoch-based capability expiry by design (the shell should remain usable for the daemon's lifetime regardless of stem activity), implemented via a sentinel epoch watch channel with `seq=0` that never advances. Critical wiring detail: `src/launcher.rs:359` selects between `build_membrane_rpc` (exports cell bootstrap) and `build_peer_rpc` (does NOT) based on whether the runtime has an `epoch_rx`; AdminUdsService must pass `Some(epoch_rx)` to `create_runtime_client` or `process.bootstrap_request()` returns "process did not export bootstrap" immediately. Client side: `src/cli/shell.rs` collapses from ~250 lines to ~150 — `discover_socket()` scans run-dir for `<peer-id>.sock` entries (0 → error; 1 → use it; >1 → prompt), `UnixStream::connect` → `tokio_util::compat` → `rpc::vat_dial::connect` (the paved-path helper from #451, which fixes the bootstrap-cap-resolution deadlock and removes the now-unnecessary `when_resolved` await). Forward-stable CLI stubs `ww shell <multiaddr>` and `ww shell --discover` both exit `Error: NOT IMPLEMENTED`; invalid multiaddrs caught by clap's `Option<Multiaddr>` parser before `run_shell` runs. `--help` documents the future precedence rule (multiaddr beats `--discover`). The `--identity` flag is gone — it was the *client*-side libp2p Noise identity, meaningless under UDS where FS perms authenticate; reintroduce on the client when remote shell ships. `src/discovery.rs` deletes the old lockfile machinery (`write_lockfile`, `remove_lockfile`, text-multiaddr `list_local_nodes`) and replaces it with `socket_path(peer_id)` / `metadata_path(peer_id)` helpers + a `*.sock` scanner that returns `LocalNode { peer_id, socket_path }`. `src/host.rs` no longer writes a multiaddrs lockfile on `NewListenAddr` events — AdminUdsService writes the `.json` snapshot at startup. `std/shell/etc/init.d/50-shell.glia` is deleted (shell is no longer an init.d-registered libp2p vat; when remote-shell over libp2p ships, the operator restores a `:listen` registration with whatever auth wrapping is appropriate at that time, likely the April-2 design's `Terminal(Shell)` gate). `ww perform install` / `ww perform update` no longer write `50-shell.glia` to the user's `~/.ww/etc/init.d/`. Known polish wrinkle: the very first eval after a fresh daemon connect can hit "shell not ready (initialization in progress)" — the cell's `ready.set(true)` fires inside the membrane closure after graft, racing the client's first request by a few milliseconds; user retries, works. Worth a follow-up to either block-on-ready in the cell or retry-once on the client side. Builds on #451 (which fixed #450's RPC handshake timeout via the new `vat_dial::connect` paved-path helper); this PR is the architectural follow-up that makes shell usable on a single-machine workflow without paying any libp2p tax (no Noise, no Yamux, no protocol negotiation for talking to your own daemon).
- **Narrative docs aligned with the UDS migration above.** Post-merge doc pass to the `ww shell` over UDS bullet: `doc/shell.md` was rewritten (the old version still described the libp2p connect path with `--identity` and Kubo-DHT discovery, and listed `runtime`/`identity` caps the shell cell doesn't graft today — only `host` and `routing`); `doc/cli.md`'s `ww shell` section updated to the new `[ADDR] [--discover]` signature with NOT-IMPLEMENTED notes on the remote stubs plus a short auth-model paragraph (FS perms on `~/.ww/run/` ARE the boundary, no Noise, no Terminal); `doc/architecture.md` swapped a guest-path-resolution example that referenced the deleted `etc/init.d/50-shell.glia` for `05-status.glia`; `README.md` dropped the `ww shell /dnsaddr/master.wetware.run` example (NOT IMPLEMENTED in shipped code) and the "auto-discovers via Kubo" line (was never accurate — local discovery has always been file-based, just from lockfile to socket now), with a UDS-and-FS-perms paragraph in its place; `.agents/prompt.md` updated the `ww shell` row in the CLI quick-reference table. No code change in this pass — `CHANGELOG.md` and `TODOS.md` already shipped with the feature.
- **Snap v1.5 — interactive "Ping me" button + per-click timestamp.** `examples/snap-hello-rs/` now renders a `stack` containing a `text` greeting + a `button` element ("Ping me", primary variant). Button's `on.press` is a `submit` action whose `params.target` is the cell's own URL (built at runtime from `HTTP_HOST` + `PATH_INFO`, assuming HTTPS termination). On POST, the cell renders `Hello, {viewer} — pinged at <unix> UTC (unix)` — `viewer` is `@stranger` for anonymous POSTs and `FID #N` for JFS-verified ones (POST is REQUIRED to be JFS-signed per spec, so real client button-presses always exercise the viewer-aware path). POST responses now use `Cache-Control: private, no-store` (per-viewer + freshness-sensitive); GET stays at `public, max-age=300` for the anonymous render. Why this matters: Farcaster's web + mobile renderers fetch snap GETs server-side without `X-Snap-Payload`, so the v1.0 viewer-aware GET path never fired in practice. The button gives every clicking user a way to trigger a JFS-signed POST end-to-end, which is the only way to actually demo viewer-awareness on first-party Farcaster clients today. Cell tests grew from 9 to 15 (new: stack/button/submit/target shape; anonymous + viewer-aware POST text rendering with timestamp marker; 320-char limit under worst-case FID + timestamp).

### Fixed
- **Deploy workflow stopped referencing the deleted `std/shell/etc/init.d/50-shell.glia`.** PR #452 removed the shell init.d script (shell is now a daemon built-in loaded by `AdminUdsService` at startup, not an init.d-registered vat) but `.github/workflows/rust.yml` still uploaded it as a build artifact and `cp`d it into `wetware/shell/etc/init.d/` during deploy-context assembly — the `cp` exited 1 on master and broke `Deploy to master.wetware.run`. Removed both references plus the now-empty `mkdir -p wetware/shell/etc/init.d`, and updated `Containerfile.deploy`'s image-layout comment to drop the stale `shell/etc/init.d/` line. The staging step at `rust.yml:594` already guards with `2>/dev/null || true`, so no change there.
- **`ww shell` 30s RPC handshake timeout root-caused + fixed (#450).** Two client-side dial sites (`src/cli/shell.rs` and `crates/rpc/src/vat_client.rs`) constructed a `capnp_rpc::RpcSystem`, called `rpc_system.bootstrap(Side::Server)`, then awaited `client.when_resolved()` **before** spawning the `RpcSystem` driver task. capnp-rpc-rust's `RpcSystem` is a `Future` that must be polled for every derived `Client`/`Promise` to make progress; awaiting a derived promise without polling the system registers a waker on internal state that never advances. Result: the client's Bootstrap RPC never leaves the wire, the daemon-side `peer_rpc.await` (correctly polled via `tokio::select!` in `vat_listener.rs`) waits forever for client bytes, and the client times out after 30s. Latent since #329 (Apr 3) when `ww shell` was first wired up; the 10s → 30s timeout bump in `47b3b2d` (Apr 15) misdiagnosed it as cold-WASM-compile slowness. #450's H1/H2/H3 hypotheses all focused on the daemon side because that's where the timing markers were placed; the client was silently never speaking, which is exactly why daemon traces all reported "bridge constructed" with no errors. A second, capnp-rpc-rust-internal bug compounded the first: empirical testing inside this PR (three regression tests in `vat_dial::tests`) found that even with proper spawn-first ordering, `bootstrap_cap.when_resolved()` on a fresh `PromiseClient` does not fire reliably in capnp-rpc-rust 0.25 — `Client<VatId>::when_more_resolved` keeps appending waiters to a queue that's already been drained by `PromiseClient::resolve`. The canonical [capnproto-rust hello-world client](https://github.com/capnproto/capnproto-rust/blob/master/capnp-rpc/examples/hello-world/client.rs) sidesteps this by spawning the system and going straight to method calls (the response promise IS the handshake observable). Fix: new paved-path helper `crates/rpc/src/vat_dial.rs::connect` that builds the `RpcSystem`, **spawns it on `tokio::task::spawn_local` first**, and returns a typed bootstrap client plus a `JoinHandle<Result<(), capnp::Error>>` for the detached driver — no `when_resolved()` await, no `handshake_timeout` parameter. The Bootstrap message is queued eagerly by `RpcSystem::bootstrap()` and flushed by the driver on its own; the connection is fully live the moment the driver runs. The helper mirrors the cell-side `RpcSession::connect_with_export` paved path in `std/system/src/lib.rs` and slots next to `vat_listener.rs` as the dial-side counterpart. Both bug sites refactored to use it. Behavior change: `ww shell` is immediately usable after `connect` instead of always paying a 30s wait first; a slow/broken remote now surfaces through the existing per-`eval` 30s timeout rather than at handshake. `VatClient::dial()` similarly returns the cap to the guest immediately; the guest's first method call surfaces any remote failure. Three regression tests in `crates/rpc/src/vat_dial.rs::tests` cover the bug class: (1) connect + method call succeeds within 2s — reverting to "no driver" deadlocks; (2) multiple sequential calls succeed — catches "one-shot" regressions; (3) closed transport surfaces an error on first call instead of hanging.
- **Default tracing filter silenced workspace-crate logs after #444 (#448).** PR #444 moved `src/rpc/`, `src/cell/`, `src/ipfs/` (and friends) into top-level workspace crates, so their `tracing::*` events now emit at targets like `rpc::vat_listener` and `cell::executor` instead of `ww::rpc::*` / `ww::cell::*`. The default filter in `src/config.rs` (`ww=warn`/`ww=info` depending on TTY) only matches the binary crate, so every log line from the split crates was filtered out at runtime — including the load-bearing `Registered vat subprotocol cell` and `registered HTTP route` messages emitted from `crates/rpc/src/{vat,http}_listener.rs`. Registration itself was unaffected (`/status` continued to answer JSON), but the silence made it look like the listeners weren't wiring up, blocked diagnosis of the separate 30s `ww shell` bootstrap timeout, and hid any new `tracing::info!` instrumentation added inside `handle_vat_connection_spawn`. Fix: `src/config.rs::init_tracing_to_stderr` now expands the default to a comma-separated list of all wetware-internal workspace crates (`ww`, `atom`, `cache`, `cell`, `glia`, `ipfs`, `membrane`, `rpc`, `stem`), each set to the same level (`warn` on TTY, `info` otherwise). `RUST_LOG` overrides remain untouched.
- **`std/system` `wit_bindgen!` path after workspace split.** PR #444 moved `wit/` -> `crates/cell/wit/` but missed the relative path in `std/system/src/lib.rs:65`'s `wit_bindgen::generate!` macro, which was looking at `<repo>/wit/` (gone). Master CI's `Build WASM components` job has been failing on every push since #444 merged ("failed to read path for WIT [...]: No such file or directory"), blocking IPFS publish + deploy — so master.wetware.run is still running the pre-#444 image and #445's snap v1 deploy hasn't happened. Fix: `path: "../../wit"` -> `path: "../../crates/cell/wit"`. The `Build WASM components` job is conditional on the PR-level `Detect changes` matrix, so this kind of cross-crate path breakage only fails on master push, not on the originating PR — worth a follow-up to broaden coverage.

### Added

### Changed
- **Cargo workspace split: `crates/cell`, `crates/ipfs`, `crates/rpc`.** The root `ww` crate was a 20k-LOC kitchen sink with `wasmtime` + `libp2p` (kitchen-sink feature list) + `capnp-rpc` + `axum` + `reqwest` all bolted onto one Cargo.toml — every edit to `cli/main.rs` invalidated translation units that pulled `cranelift-codegen` (304s baseline self-time), `wasmtime` (183s), and `wasmtime-wasi` (109s). Split the bulk into three workspace crates along natural seams: `crates/cell` for WASM execution (`wasmtime` + `wasmtime-wasi` + `wasmtime-wasi-io` + `cap-std`; absorbs `cell/`, `vfs.rs`, `mount.rs`, `sched.rs`, `epoch.rs`, `loaders.rs`, `image.rs`, `fs_intercept.rs`, plus `wit/` for `bindgen!`), `crates/rpc` for libp2p + capnp-rpc protocol (absorbs `rpc/`, `keys.rs`, plus the WAGI dispatch types and CGI parsing), `crates/ipfs` for the Kubo HTTP client (`reqwest` + `tar`). Result: editing `cli/main.rs` rebuilds in ~10s instead of ~30s+, and edits to `cell` no longer invalidate `rpc` (and vice versa). Required breaking a `rpc <-> cell` cycle first by lifting two wiring files (`RuntimeImpl`/`ExecutorImpl` capnp Server impls, and `cell/executor.rs`) out of both subtrees and into the bin layer where they belong (`src/launcher.rs`, `src/executor.rs`). Also: renamed `runtime.rs` to `services.rs` (it's the `Service` trait + supervisor, never the WASM runtime), and renamed the rpc submodule `membrane` to `graft` to stop shadowing the workspace `membrane` crate. No behavior change. `pub use cell;`, `pub use ipfs;`, `pub use rpc;` re-exports in `src/lib.rs` keep external paths (`ww::cell::*`, `ww::ipfs::*`, `ww::rpc::*`) stable.

### Fixed
- **`/ipns/<hash>[/<subpath>]` mount paths now work for `ww run`** (`src/image.rs`). Previously, `resolve_mounts_virtual` accepted `/ipns/` paths via `is_ipfs_path()` (which matches `/ipfs/`, `/ipns/`, `/ipld/` per `src/ipfs.rs:627-629`) but then crashed on `strip_prefix("/ipfs/")?` with "IPFS path must start with /ipfs/". Bug was hidden in production because the deployment.yaml on disk had aspirational `/ipns/.../examples/<name>` args that had never been `kubectl apply`'d to the cluster — the actual running pod had only kernel + shell mounts. Now: `/ipns/<hash>[/<subpath>]` paths resolve to `/ipfs/<cid>[/<subpath>]` via Kubo's `name/resolve` (mirrors the `/ipns/releases.wetware.run` upgrade-flow pattern in `src/cli/main.rs:2556-2565` and the namespace pattern in `src/ns.rs:131`). New `split_ipns_path` helper splits the IPNS hash from any subpath and is unit-tested across happy path, no-subpath, trailing slash, empty hash, missing prefix, and nested subpath cases (6 tests).

### Changed
- **CI IPFS publish layout: per-example cell-shaped subtrees added** (`.github/workflows/rust.yml`). Existing flat `bin/<name>.wasm` + `lib/init.d/<name>.glia` copies preserved for reference; new per-example `examples/<name>/{etc/init.d,bin}/` subtrees mirror the kernel/shell `<name>/{etc/init.d,bin}/` convention so `ww run /ipns/<key>/examples/<name>` (or `/ipfs/<cid>/examples/<name>`) mounts the cell correctly: init.d glia ends up at the merged tree's `/etc/init.d/` where the kernel discovers it (`std/kernel/src/lib.rs:1148-1188`), and `(load "bin/<name>.wasm")` inside init.d resolves relative to the merged tree root. Together with the `/ipns/` resolution fix above, this enables ww-master's `~/Infra/wetware/k8s/ww-master/deployment.yaml` to mount published example cells (counter, oracle, snap-hello-rs, etc.) via stable IPNS paths instead of stale per-release CIDs.

### Removed
- **Stale `capnp/auction.capnp` and `capnp/oracle.capnp`.** Both were orphaned: nothing in the build references them. `capnp/oracle.capnp` was a byte-identical duplicate of `examples/oracle/oracle.capnp` (the example's `build.rs` reads its local copy). `capnp/auction.capnp` was a divergent earlier draft (different schema ID, different struct shapes) — the live one is `examples/auction/auction.capnp`, used by both `examples/auction/build.rs` and `std/shell/build.rs`. Also removed the now-stale Makefile comment ("auction.capnp lives in capnp/ but is compiled by the example crate") that pointed at the deleted file. Demo-specific schemas now live exclusively under their `examples/<demo>/` subfolders; `capnp/` is core-only (`cell`, `http`, `routing`, `shell`, `stem`, `system`).

### Added
- **`examples/snap-hello-rs/` — Farcaster Snap POC over WAGI.** Static `Hello, @stranger` snap-hello cell that proves Farcaster Snaps can be hosted on a wetware HTTP cell. Implements the spec's content-negotiation contract: `GET` with `Accept: application/vnd.farcaster.snap+json` returns the snap's UI tree (`version: "2.0"`, `text` element with `content` prop, max 320 chars per spec); any other Accept returns minimal HTML with a `Link: <>; rel="alternate"; type="application/vnd.farcaster.snap+json"` header pointing back at the same URL (per RFC 3986 same-document reference) so non-snap-aware visitors and link previewers (Slack, iMessage, Discord) still get something usable. All 4 snap-spec headers always shipped: `Content-Type`, `Vary: Accept` (REQUIRED by spec), `Cache-Control: public, max-age=300`, `Access-Control-Allow-Origin: *`. Stateless cell, no graft caps used. Mounted at `/snaps/hello` via `(perform host :listen ... "/snaps/hello")` in the cell's init.d. Built via dedicated `make snap-hello-rs` target and bundled with `make examples`. Default `ww install` is unchanged (kernel + shell only — examples never ship in the user installer; same posture as `examples/counter`, `examples/oracle`).

- **`doc/positioning.md` — JTBD-anchored public positioning doc.** Captures the lead Job-To-Be-Done ("compose code I didn't write and don't trust"), anchored on Simon Willison's "lethal trifecta" framing, with a worked tax-prep agent example showing per-call capability attenuation (CID sturdyrefs into the UnixFS DAG, `http-client` gated by `--http-dial`, `identity` for signing). Names the structural differentiation vs. process-level sandbox alternatives (E2B, Modal, Daytona, Microsandbox, Cloudflare Sandboxes, Anthropic Claude Code) on five axes: per-call attenuation, composable membranes, content-addressed code, WASM-cell scale, P2P-optional substrate. Demotes capability security from pitch to proof. Honest about what we don't have yet: host-side trust, RTT-aware routing, hosted Wetware tier, wallet/fuel auctions. Public artifact for build-in-public; deeper dives tracked as follow-up issues (#437 per-call attenuation deep dive, #438 composable membranes doc) plus README overhaul (#436).

- **`tests/status_cell_http_listener_e2e.rs` — HttpListener-routed integration test.** Sibling to `status_cell_e2e.rs`. Where the existing test spawns the WASM directly via Runtime/Executor, this one routes through the full HttpListener dispatch chain: `HttpListener.listen(executor, "/status", caps)` → `route_registry` → `dispatch_loop` → `spawn_and_run` → `executor.spawn`. Seeds a non-empty `caps` list (mirrors what the kernel emits when an init.d author wraps `(perform host :listen ...)` in a `with` block) so a regression in caps forwarding through dispatch surfaces here. Asserts non-null `peer_id` — same load-bearing check as the direct-spawn test, applied to the HTTP-routed code path. Runs in ~8s. Closes the integration-coverage gap flagged when the original attempt was deleted from #430.

### Changed
- **`README.md` rewrite to align with `wetware.run` positioning.** Intro leads with the engineer-resonant rule-of-three ("Wetware lets you safely run code you didn't write, don't trust, and cannot see") plus the locked landing-page category claim ("decentralized operating system for multi-tool agent swarms"). Replaces the marketing-leaning `## Why?` section with mechanism-first `## Features` bullets (per-call attenuation with per-method granularity, composable membranes, content-addressed code, WASM cell scale, P2P capability sharing, MCP integration, Glia shell with effect system) and a tighter `## How it works` covering graft, epoch revocation, and the unified mechanism for cross-cell capability flow. Quickstart split into Install / Run a node / Boot a cell / Use it from an LLM. Container section dropped. New `doc/positioning.md` link in Learn more. The 60-second install + curl `/status` demo is preserved (JSON shape verified against `std/status/src/lib.rs`); all `doc/` links resolve; em dashes purged from prose; no AI-slop vocabulary. No source code changes.

- **`README.md` "Try it in 60 seconds" section** at the top of the file (right after "Why?"). Inlines the install + curl recipe, the JSON response, the capability-attenuation pitch, and the "your LLM can do this too" bonus footnote. Links into existing docs (`doc/capabilities.md`, `doc/architecture.md`, `.agents/prompt.md`) for readers who want the deep dive — no separate per-feature doc. Replaces the prior "Engagement starter kit -- compose-based demo" roadmap bullet (the demo shipped in #430; the compose path was cut). Roadmap now lists `ww shell` capability discovery and IPNS hot-reload as the next engagement beats.

### Added
- **`std/status/` cell + WAGI status endpoint (engagement starter kit Phase 0).** New `std/status/` crate ships a minimal HTTP-only WAGI cell that serves `GET /status` with JSON describing the running node:
  ```json
  {"status":"ok","version":"...","peer_id":"12D3Koo...","listen_addrs":[...],"peer_count":...}
  ```
  `status` and `version` are always populated. `peer_id`, `listen_addrs`, `peer_count` come from the `host` capability if it's in the cell's graft; if the cap is withheld they degrade to `null`. Cell uses `system::run` + `membrane.graft()` and looks up `host` by name with `graft_cap_opt`. Response is written via `wagi::respond_bytes` (explicit flush — `print!` would lose the body to stdout buffering on cell teardown).
- **`bin/status.wasm` embedded into the host binary** via `include_bytes!` next to `kernel.wasm` / `shell.wasm`. Resolved at runtime through `embedded_loader()` so init.d's `(load "bin/status.wasm")` finds it without an on-disk write or IPFS fetch. Also added to the `embedded_cells` array in `perform_install`/`perform_update` so the published namespace tree includes it.
- **`etc/init.d/05-status.glia` ships in the install layer.** `ww perform install` and `ww perform update` write it into `~/.ww/etc/init.d/` next to `50-shell.glia`. Single line: `(perform host :listen (cell (load "bin/status.wasm")) "/status")`. Default registration uses the kernel's default membrane; an init.d author can attenuate further by wrapping in a `with` block (now real after #429).
- **`DaemonConfig.http_listen: Option<String>` field**, written to `~/.ww/config.glia` as `:http-listen "host:port"` and emitted into the launchd plist's `ProgramArguments` and the systemd unit's `ExecStart` as `--http-listen <addr>`. `daemon_install` defaults this to `127.0.0.1:2080` when not already set, so a fresh `ww perform install` brings up the WAGI HTTP server on the standard port without manual configuration. Four new unit tests cover serialize, parse, default-omission, and roundtrip.
- **Post-install signpost.** `perform_install`'s post-install summary now ends with `curl http://localhost:2080/status` (was `ww shell`). The "wait for the daemon to actually answer" probe lives in `scripts/install.sh` — that's the cold-install entry point and the natural owner of "the daemon takes a few seconds to bind, then point the user at curl." Manual invocations of `ww perform install` outside the install script just print the URL and let the user retry as needed.
- **`scripts/install.sh` waits for `/status` post-install.** After `ww perform install` returns, the install script polls `http://127.0.0.1:2080/status` once a second for ~10 s. On success: prints "ready" and the curl command. On timeout: warns the user and points at `~/.ww/logs/ww.log`. Lets every distribution path (install.sh, manual `ww perform install`, future package managers) keep the simple "print the URL" semantics in the binary, with the wait-and-confirm UX layered on by whichever entry point owns the cold path.
- **`write_launchd_plist` / `write_systemd_unit` unit tests.** Four new tests in `src/cli/main.rs::tests` verify `--http-listen` flag emission: each writer emits the flag with the configured address when `DaemonConfig.http_listen` is `Some(_)`, and omits it entirely when `None`. The `tests/status_cell_e2e.rs` integration path bypasses these writers (it spawns via Runtime/Executor in-process), so a regression that drops the flag from `ProgramArguments` / `ExecStart` would silently disable the engagement starter kit demo without these guards firing.
- **`tests/status_cell_e2e.rs` integration test (CRITICAL gate).** Spawns the real `status.wasm` via Runtime/Executor with WAGI CGI env (`REQUEST_METHOD=GET`, `PATH_INFO=/status`), reads the CGI response, and asserts the JSON body's shape. The load-bearing assertion is that `peer_id` is a non-null base58 string starting with `12D` or `Qm` — a regression that broke capability propagation would surface as `null` here, which is exactly what the engagement starter kit's pitch can't tolerate. Skips with a clear message when `std/status/bin/status.wasm` is missing (run `make -C std/status` first).
- **`HttpListener.listen` accepts a `caps :List(Export)` parameter (engagement starter kit prerequisite).** The capnp schema (`capnp/system.capnp:88-94`) now mirrors `VatListener.listen`: WAGI cells can receive named capabilities from the init.d `with`-block, just like vat cells already could. `HttpListenerImpl` (`src/rpc/http_listener.rs`) reads the caps list, threads it through `dispatch_loop` → `handle_one_request` → `spawn_and_run`, and forwards each grant (name + capnp client + canonical `Schema.Node` bytes) into the spawned cell's `executor.spawn` request. The kernel's `host :listen` handler was updated to populate the new field, replacing the prior `// TODO: thread _caps` placeholder. Empty caps (the no-`with`-block case) is the default; existing init.d scripts continue to work unchanged. Three new unit tests in `src/rpc/http_listener.rs` cover the empty-caps, non-empty-caps, and stale-epoch paths. Until this landed, WAGI cells received the kernel's default membrane regardless of the init.d author's intent — capability attenuation for HTTP cells now matches the design.
- **Effect-based Glia exceptions (#389, Step 2).** Errors are now an effect with target `:glia.exception` over the existing `perform` / `with-effect-handler` machinery. `(throw err)` desugars to `(perform :glia.exception err)`; `(try EXPR (catch :glia.error/tag e BODY) ...)` installs a handler that dispatches on `:glia.error/type`. A non-matching catch falls through to the next clause; without a wildcard `(catch _ e ...)` the dispatcher re-throws to the next outer handler. With no handler in scope, an unhandled throw escapes eval as `Err(Val::Effect{ effect_type: "glia.exception", data: <err> })` — outer callers (kernel REPL, MCP cell, shell) unwrap via the new `glia::error::unwrap_thrown` helper.
- **`GliaError` typed enum** (`crates/glia/src/error.rs`) with `From<GliaError> for Val` as the single source of truth for the canonical schema. Variants: `Parse`, `UnboundSymbol`, `Arity`, `TypeMismatch`, `CapCall`, `Rpc`, `EpochExpired`, `PermissionDenied`, `FuelExhausted`, `Internal`, plus `User` (the construction path for `ex-info`-style user errors). The compiler enforces variant fields at every construction site; adding or renaming a variant surfaces all callers automatically.
- **`ex-info` extended to stamp the canonical schema.** `(ex-info "msg" {:type :foo, :extra 1})` now produces `{:glia.error/type :foo, :glia.error/message "msg", :type :foo, :message "msg", :extra 1}`. The user's `:type` becomes the canonical dispatch tag (so `(catch :foo e ...)` matches user-thrown errors), and the user's bare `:type` / `:message` are preserved for back-compat readers.
- **`map?` Glia builtin** — predicate that returns true if the argument is a `Val::Map`. Used internally by the new `try` dispatcher; also a Clojure-idiomatic predicate that was missing.

### Changed
- **`examples/oracle/README.md` port alignment.** All `8080` references updated to `2080` (lines 48, 53, 59, 62, 122) to match `README.md:103`'s standard ports table and the engagement starter kit's WAGI listener default. The README's worked examples now compose with the daemon's default `--http-listen 127.0.0.1:2080`.
- **Glia `ww/fs` and `ww/routing` stdlib modules.** New `std/lib/ww/fs.glia` exposes `fs/read`, `fs/read-str`, `fs/ls`, `fs/stat`, `fs/exists?` (the last never errors on missing paths). New `std/lib/ww/routing.glia` exposes `routing/resolve`, `routing/provide`, `routing/find`, `routing/hash`. The pure-Glia helpers `ipfs-path`, `ipns-path`, `cid?` move from `ww/ipfs` into `ww/fs` (path helpers belong with the filesystem module).
- **`make_fs_handler` host-side effect handler** (replaces `make_ipfs_handler`). Exposes `:read`, `:read-str`, `:ls`, `:stat`, `:exists?` methods on the `fs` cap. All error paths produce structured errors via the `glia::error::*` constructors landed in #419 (`:glia.error/cap-call-failed` for IO, `:glia.error/type-mismatch` for non-string args, `:glia.error/arity-mismatch` for missing args).
- **Structured Glia errors (#389, Item 2).** New `glia::error` module with typed constructor functions (`unbound_symbol`, `arity`, `type_mismatch`, `cap_call`, `epoch_expired`, `permission_denied`, `parse`, `rpc`, `fuel_exhausted`, `internal`) that return canonical `Val::Map` errors with namespaced keyword keys (`:glia.error/type`, `:glia.error/message`, `:glia.error/hint`, plus variant-specific fields). Inspection accessors `data`, `message`, `type_tag`, and `hint` mirror Clojure's `ex-data`/`ex-message`. Eight high-value `eval_err!` call sites in `crates/glia/src/eval.rs` (`def`, `if`, `let`, `fn` parameter, `defmacro`, `map`, `filter`, `reduce`) migrated to typed constructors. Legacy `eval_err!` macro continues to work; remaining call sites will be swept during the upcoming effect-based exceptions migration.
- **MCP structured error envelope.** The MCP cell preserves the error `Val` end-to-end and serializes it into the JSON-RPC response: structured errors gain a `structuredContent` payload with the full schema map, prefixed text with the `:glia.error/type` tag, and the recovery hint inline. Plain-string (legacy) errors fall through unchanged.
- **Glia introspection builtins `(schema cap)`, `(doc cap)`, `(help cap)`.** Pure data-lookup builtins registered by the kernel after graft. `(schema cap)` returns the cap's canonical `Schema.Node` bytes (`Val::Bytes`), sourced from the build-time registry. `(doc cap)` returns a human-readable summary. `(help cap)` returns a multi-line cap reference. Backed by 10 unit tests covering each variant's success and structured-error paths.

### Removed
- **Pre-CidTree image-materialization API (`apply_mounts`, `merge_layers`, `MergedImage`, `ImageRoot`, `try_dag_merge`, `copy_merge`, `apply_local_layer`, `apply_local_mount`, `apply_ipfs_layer`, `resolve_target`).** Production switched to `resolve_mounts_virtual` in #416 and the materializing surface had zero non-test callers since. The merge algorithm itself (`dag_merge` + `merge_overlay_recursive`) is preserved, used by `resolve_mounts_virtual`. `merge_layers` was a deprecated `pub` wrapper; deleted outright. The dropped `apply_mounts`/`merge_layers` test cases were ported to `resolve_mounts_virtual` test cases (T2/T3 audit) — exercising the real `dag_merge` path against a Kubo daemon (CI provisions one; tests print "skipping: kubo not running" locally if the daemon isn't up).
- **`CellBuilder::with_image_root`, `Cell.image_root`, `ProcBuilder::with_image_root`, `ProcInit.image_root`, and the plain-mode preopen branch in `src/cell/proc.rs`.** Pre-#416 the host materialized a merged FHS into a `TempDir` and preopened it directly to the WASI guest. After #416 every production cell uses `CidTree`, but the `image_root` plumbing stayed in code as an unreachable fallback. Removed entirely. **`Cell::spawn` now requires a `CidTree`** and surfaces a documented `bail!()` if `with_cid_tree(...)` was not called on the builder, pointing the developer at `doc/capabilities.md` for the architecture. Regression test in `src/cell/executor.rs::tests::spawn_without_cid_tree_returns_documented_error`. Performance note: an all-local-disk boot (every layer a host directory) used to skip IPFS via `copy_merge`; it now always goes through `dag_merge`, paying one `ipfs add -r` per layer at startup. Sub-second on typical image sizes.
- **`eval_err!` macro and the `:fail` effect target.** The macro and its ~107 call sites in `crates/glia/src/eval.rs` are gone, swept to typed `GliaError` constructors as part of the effect-based exceptions migration. The `:fail` keyword as an effect target is gone too — only the four prelude lines that referenced it (rewritten in this PR). Other `:fail` uses in user data (e.g. `(:status :fail)`) are unaffected.
- **`Phase 2 design doc supersession.**` `doc/designs/glia-effects.md` Phase 2 description previously claimed `try` would keep `{:ok}/{:err}` shape over `:fail`; the actual landed design uses `:glia.exception` and dispatch-by-tag catch clauses. Doc updated.
- **`std/lib/ww/ipfs.glia`** — superseded by `ww/fs` (and `ww/routing` for `resolve`). The `ls` function in the old module called `(perform :fs-readdir path)`, an effect with no host-side handler — it never worked. The new `ww/fs` module wires through the existing `make_fs_handler` (formerly `make_ipfs_handler`) and adds the missing `:stat` / `:exists?` / `:read-str` methods. No internal consumers used `ww/ipfs`, so migration is zero-burden.
- **`make_ipfs_handler`** in `std/caps/src/lib.rs` — renamed to `make_fs_handler`. Same host-side mechanism (path resolution against `$WW_ROOT`, WASI-fronted reads), broader API.
- **IPFS `UnixFS` capability.** The `ipfs.capnp` schema, `ipfs_capnp` module, `UnixFS`/`UnixFSRef` structs, `ContentStore` trait, `MemoryStore` test double, and `CellBuilder::with_content_store()` are all gone. Guests no longer see an IPFS capability; content-addressed reads flow through the WASI virtual filesystem (`CidTree`). `HttpClient::cat()` and `HttpClient::get_dir()` remain as internal host helpers. The `content_store` field on `Cell` was unread — it has been deleted along with its builder setter. `IpfsUnixfsLoader` renamed to `IpfsLoader`.
- `tests/kernel_initd_integration.rs`: test exercised `with_content_store()` but the Cell never read that field, so the test was not actually verifying init.d behavior. Deleted; proper init.d coverage belongs on the CidTree path.

### Changed
- **`doc/architecture.md` "VFS & capability model" section gains a "Two host caches operate together" subsection** with an ASCII diagram showing how `PinsetCache` (raw bytes, ARC-managed, 128 MiB budget) and `CidTree.staging_dir` (per-process dir-listing stubs) divide responsibilities behind `fs_intercept`. Makes the WASI preopen story explicit: the preopen is a protocol anchor on `staging_dir`, not a guest-visible filesystem.
- **`CidTree::staging_dir()` doc comment** clarifies the function's invariant (the path WASI-preopens as `/`; never read by callers outside `fs_intercept`; contents are dir-listing stubs, not a stable filesystem view).
- **Capability-model docs (`doc/capabilities.md`, `doc/architecture.md`).** Docs describe CID-as-capability, the three attenuation points (membrane graft / root Atom binding / Glia env bindings), epoch-based revocation, structured Glia errors, and "MCP = Glia eval" framing. The "VFS & capability model" section uses an `Atom → CidTree root → guest paths → content` diagram and makes explicit that WASI preopens are a protocol detail rather than a security boundary.
- **Glia capability rename: `ipfs` → `fs`.** The cap name `ipfs` is gone everywhere it appeared: `wrap_with_handlers` (caps crate), the kernel/shell/MCP cell handler wirings, and the cap list `["import", "routing", "fs", "host"]`. After PRs #415/#416, all content access flows through the content-addressed VFS — there's no separate "IPFS filesystem", and naming the cap `fs` matches reality. Existing init.d scripts that imported `ww/ipfs` need to switch to `ww/fs` (no internal consumers; external scripts must update).
- **Listen addresses are now hard-fail.** Previously, `ww run` bound IPv4 TCP as required and treated IPv6 TCP, IPv4 QUIC, and IPv6 QUIC as best-effort — bind failures (e.g. UDP port already in use) were silently downgraded to warnings, masking situations like two nodes coexisting with overlapping intent on the same port. Every requested listen address now must succeed; bind errors abort startup. To opt out of IPv6 or QUIC, pass an explicit `--listen` set instead of the defaults.
- **`--port` replaced with `--listen`.** `ww run` and `ww daemon install` no longer accept `--port`. Use `--listen <multiaddr>` (repeatable) or `WW_LISTEN=addr1,addr2` instead. Default unchanged: TCP+QUIC on IPv4+IPv6 at port 2025. Daemon config (`~/.ww/config.glia`): `:port 2025` is replaced by `:listen [...]` — old configs error on load with a hint to re-run `ww daemon install`.
- **Shell discovery:** `ww shell` now discovers local nodes via lockfiles in `~/.ww/run/` instead of querying Kubo's LAN DHT. Running nodes write their listen multiaddrs to `~/.ww/run/<peer_id>`. No Kubo dependency for local shell access. Interactive picker when multiple nodes are running.
- **Daemon fd limit:** launchd plist now sets `SoftResourceLimits/NumberOfFiles` to 4096 (was default 256), preventing fd exhaustion from DHT peer connections.
- **Kernel (pid0) log level:** default filter lowered to `Warn` so the operator console only sees warnings/errors. Info/debug/trace from init.d, vat registration, and runtime events no longer spam stdout by default.
- **Shell RPC handshake timeout:** raised from 10s to 30s to accommodate fresh cell spawns on cache-cold workers (WASM compile + membrane graft can take a few seconds).
- **Distribution architecture:** IPFS release tree restructured to follow Unix FHS conventions. No more full repo dump. Release tree contains only artifacts: `bin/` (WASM cells + host binary), `lib/ww/` (Glia stdlib), `lib/init.d/` (reference init scripts), `include/schema/` (.capnp source), `share/schema/` (.capnpc compiled type descriptors).
- **CI pipeline split:** Two independent lanes (std and host) trigger based on what changed. Deploy uses pre-built musl binary + WASM artifacts (~30s) instead of full Docker multi-stage build (~10 min). Cap'n Proto build extracted to composite action.
- **Compiled schema extension:** `.schema` files renamed to `.capnpc` (capnp-compiled), following the `.py`/`.pyc` pattern. Avoids naming collision with human-readable `.capnp` schema source files.
- `perform_upgrade` reads a `VERSION` file from the release tree instead of parsing `Cargo.toml`. Host binaries at `bin/ww/{os}/{arch}/ww` (was `bin/{os}/{arch}/ww`).
- `perform_update` publishes flat `bin/*.wasm` layout to IPNS (was `kernel/bin/main.wasm`, `shell/bin/shell.wasm`). No longer writes WASM to disk; embedded blobs served by EmbeddedLoader at runtime.
- Daemon mounts `~/.ww/` as a single root layer instead of separate `kernel/` and `shell/` layers.
- **Lint hygiene (#424).** Workspace-wide `cargo fmt` and `cargo clippy --fix` pass. Drops unnecessary `&mut` on `RecordingDispatch` refs in glia tests (`eval`/`eval_str`/`eval_blocking` take `&D`), uses the existing `NativeFnImpl` alias instead of an inline `Rc<dyn Fn(...)>` in one test, replaces a `paths.iter().map(|p| *p).collect()` with `paths.to_vec()` in `src/ns.rs`, collapses a single-arm `match` into `if let` in `tests/shell_e2e.rs`, and switches glia's float parse/display tests off the `3.14` literal (clippy::approx_constant treats it as PI). No behavior change.

### Fixed
- **`status` cell missing from `make std` and CI artifacts.** `build.rs` requires `std/status/bin/status.wasm` for release builds (added in #430), but the root `Makefile`'s `std:` target only built `kernel shell mcp`, and the workflow's `wasm-artifacts` upload list didn't include `status.wasm`. Result: every host-binary build matrix entry on master panicked with `Missing WASM files for embedding: std/status/bin/status.wasm`. Added `status` to the `Makefile`'s `std:` target with a parallel target stanza, added `std/status/bin/status.wasm` to the CI artifact upload, and added it to the IPFS release tree assembly so installer users get the cell too.
- **CI publish step silently no-op'd on kubectl errors.** The `Publish to IPFS via VPS` step ran an SSH-wrapped sequence of `kubectl cp` + `kubectl exec ipfs add/pin/publish` and piped the whole thing through `tee`. Because `tee` always exits 0, any failure inside (e.g. `kubectl cp` hitting `context deadline exceeded`, leaving `/tmp/release-tree` absent in the pod) was swallowed: every subsequent `ipfs` invocation failed with empty input, but the step exited 0 and the job was marked success. IPNS was never updated for several recent runs while CI claimed otherwise. Fixed by adding `set -e` inside the SSH script (so kubectl-exec failures propagate through the inner script), `set -o pipefail` in the outer step (so the SSH exit status reaches the runner past `tee`), and an explicit `[ -z "$CID" ] && exit 1` assertion after CID extraction so an empty publish fails loudly.
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- **Swarm startup errors now reach the operator.** When `host::Net::new` failed (e.g. `listen on /ip4/0.0.0.0/tcp/2025: address already in use`), the swarm thread dropped its readiness oneshot and the main thread reported only `Swarm service failed to start: channel closed`, hiding the real cause. The readiness channel now carries `Result<SwarmReady>`, so bind failures and other construction errors are forwarded verbatim with full context.
- **CI release pipeline ordering hazards (`.github/workflows/rust.yml`).**
  - **Concurrent runs raced on IPNS.** Added a workflow-level `concurrency` group (`ww-release-${{ github.ref }}`, `cancel-in-progress: false`) so master pushes serialize through deploy + IPNS publish in commit order. Previously two pushes in quick succession could land on the `ww-release` IPNS key out of order, silently rolling installer users back to an older release.
  - **`publish` raced `deploy`.** `publish` now `needs: [deploy]`, so installer-facing IPNS only flips after the VPS is serving the new code. Eliminates the window where `install.sh` could fetch a binary version different from what production is running.
  - **`host=false` republish silently degraded.** When std/ changed but host/ didn't, the publish job fetched previous binaries from IPNS via `ipfs name resolve` / `ipfs cat`, swallowing failures with `2>/dev/null || true`. A failed resolve now aborts the run instead of publishing a partial tree; a sanity loop verifies every platform binary exists and is non-empty before checksumming.
  - **`kubectl rollout restart` could pull a stale `:master` image.** Replaced with `kubectl set image deployment/ww-master '*=ghcr.io/wetware/ww:master-${{ github.sha }}'`, which pins the rollout to the SHA-tagged image. A new pre-deploy step also probes `docker manifest inspect` against GHCR (with backoff) so we don't kick a rollout before the registry replica has the manifest.
  - **DHT propagation gap after `ipfs name publish`.** The publish step now follows up with `ipfs routing provide -r $CID` (60s timeout) so external installers' `ipfs cat` doesn't stall waiting for provide records.
- **`/oracle` (and any init.d-registered HTTP route) returned "no handler":** `ww run` materialized the image to a tempdir and preopened it at `/` in the guest, but wasi-libc's absolute-path lookup through a `/` preopen was unreliable, so the kernel's `std::fs::read_dir("/etc/init.d")` failed and init.d scripts never ran. `(perform host :listen oracle "/oracle")` was silently skipped. Fixed by wiring the `CidTree` virtual filesystem (`resolve_mounts_virtual` + shared `PinsetCache`) through `run_with_mounts` so content-addressed reads route through `fs_intercept` instead of tempdir preopens. Also prefer CidTree over `open_ipfs` for paths referencing the current root CID so directory CIDs aren't mistaken for leaf blobs.
- **Install script `TMPDIR` collision:** `scripts/install.sh` shadowed the macOS system `TMPDIR` env var. If the script exited early (e.g. IPNS timeout), the cleanup trap ran `rm -rf` against the user's system temp directory (`/var/folders/.../T/`). Renamed to `WW_TMPDIR`.
- `ww perform install` now symlinks the binary to `~/.ww/bin/ww`. Previously the directory was created empty, leaving `ww` off the user's PATH.
- `ww perform install` now writes a default `50-shell.glia` init script to `~/.ww/etc/init.d/`. Previously no init scripts were installed, so the daemon had nothing to boot.
- `tests/discovery_integration.rs`: raised capnp-rpc timeouts from 10s to 60s so the two integration tests survive `cargo test`'s default parallel execution. Each test builds its own wasmtime Engine and triggers a fresh cranelift compile of the discovery component; under concurrent load the compile exceeded the old budget and `greet()` timed out before the cell served.

### Breaking
- Release tree layout changed. Users on old binaries must reinstall: `ww perform uninstall -y` then re-run the install script.

## [0.0.1.0] - 2026-04-12

### Added
- `ww perform update` refreshes WASM images, daemon config, service file, and MCP wiring to match the current binary. Safe to run repeatedly. Does not touch identity or directory structure.
- `ww shell` now auto-discovers local nodes via Kubo's LAN DHT when no address is given. The daemon advertises a well-known discovery CID; the shell queries Kubo's `findprovs` API to find it.
- `ww shell` accepts `/dnsaddr/` multiaddrs (e.g. `ww shell /dnsaddr/master.wetware.run`). Address is now a positional argument instead of `--addr`.
- Admin HTTP server (`--with-http-admin`) now exposes `GET /host/id` (peer ID) and `GET /host/addrs` (listen addresses). `MetricsService` renamed to `AdminService`.

### Changed
- `ww perform install` now detects an existing `~/.ww` and delegates to `perform_update` instead of re-running the full bootstrap. First-time install still creates directories, generates identity, provisions IPNS keys.
- `ww perform upgrade` now automatically runs `perform_update` after replacing the binary, so WASM images, daemon, and MCP wiring are refreshed without a manual step.
- WASM images use CID comparison (BLAKE3) instead of file-existence checks, so stale images from a previous install are always replaced.
- Daemon image layers no longer include the MCP cell. The MCP cell's `bin/main.wasm` was clobbering the kernel's entry point, causing the daemon to crash-loop.
- Outbound HTTP access for cells now requires explicit `--http-dial` flag. No flag means no `http-client` capability. Supports exact hosts, subdomain globs (`*.example.com`), and `*` for unrestricted access.
- Documentation overhaul: README rewritten with quick start, cell modes, AI integration, roadmap. CLI reference now covers all 12 commands. Architecture doc updated for `List(Export)` membrane, virtual WASI FS, state management, and distribution model.

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Daemon no longer crash-loops on startup. The MCP mount layer was overwriting the kernel binary; removed from daemon image layers.
- Kernel no longer crashes when `--http-dial` is not passed. The `http-client` capability is now optional in the membrane graft.
- `host :listen` now gives a clear error when passed an undefined variable instead of a cell (e.g. when `load` fails). Previously showed misleading "runtime capability required".
- IPFS release tree now includes all example WASM binaries (oracle, counter, chess, etc.), not just echo. Previously `make examples` built them but the CI artifact upload and publish steps dropped them, so `ww run /ipns/<key>/examples/oracle` failed with missing `bin/oracle.wasm`.

## [0.1.2] - 2026-04-12

### Changed
- Install is now a single command. `curl | sh` calls `ww perform install` automatically — no separate setup step. Identity, namespace, daemon, and MCP wiring all happen in one shot.
- `ww perform install` auto-starts the daemon via launchd (macOS) or systemd (Linux) instead of printing manual activation commands.
- "Publishing standard library" spinner renamed to "Indexing standard library" (it's a local IPFS operation, not a network publish).
- Post-install summary now shows `ww shell` as the next step.

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Checksum verification during install. CHECKSUMS.txt now includes both SHA-256 (universal) and BLAKE3 (when available) under labeled sections. The install script prefers BLAKE3 when `b3sum` is present, falling back to SHA-256. Previously only one format was written with no section markers, so verification silently failed on machines missing `b3sum`.

## [0.1.1] - 2026-04-10

### Added
- IPFS-first distribution: install script fetches binaries from `/ipns/releases.wetware.run` with gateway fallback. Install to `~/.ww/` directory convention.
- `ww oci import`: pull container images from IPFS and load into Docker/podman. Supports `--cid` for version pinning and `--stdout` for manual piping.
- `ww perform upgrade`: self-update via IPNS. Compares running version against Cargo.toml on IPNS, fetches platform binary, verifies blake3 checksum, atomic replace.
- CI `publish-ipfs` job: assembles repo working tree as IPFS release artifact with binaries by os/arch and container tar, pins to K8s Kubo pod via SSH proxy, publishes IPNS.
- DNSLink at `releases.wetware.run` for human-readable IPFS install path.
- `scripts/uninstall.sh` for clean removal of `~/.ww/`.
- Release stem TODO for future on-chain distribution anchoring.

### Removed
- `VERSION` file (redundant with `Cargo.toml` as single source of truth).

## [0.0.1.2] - 2026-04-10

### Added
- `ww run` now accepts `--ipfs-url` (env: `IPFS_API`) to configure the IPFS HTTP API endpoint. Defaults to `http://localhost:5001`. Enables k8s deployments where IPFS runs in a separate pod.

## [0.0.1.1] - 2026-04-09

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Container build: add `crates/schema-id` to Containerfile dependency cache layer and dummy source block, fixing workspace resolution failure during Docker builds.
- Container build: declare `wasm32-wasip2` target in `rust-toolchain.toml` so rustup installs it for whichever stable toolchain is active, fixing `can't find crate for core` during WASM compilation.

## [0.0.1.0] - 2026-04-08

### Added
- **NAT traversal stack**: AutoNAT v1/v2 client detects public reachability and promotes WAN Kad to server mode. Relay client obtains relayed addresses from Amino DHT peers (max 2 concurrent reservations with lifecycle tracking). DCUtR upgrades relayed connections to direct via hole-punching.
- **QUIC transport**: UDP-based connections alongside TCP, with ~80-90% hole-punch success rate vs ~30-40% for TCP only.
- **IPv6 dual-stack**: listens on both IPv4 and IPv6 for TCP and QUIC.
- **NAT status introspection**: `NatReachability` exposed via `NetworkState` for cells to query.
- `routing.resolve`: resolve IPNS names to `/ipfs/` paths via Kubo. Available as `(perform routing :resolve "/ipns/...")` in Glia and `(resolve ...)` in the `ww/ipfs` stdlib.

### Changed
- WAN Kad periodic re-bootstrap enabled (5-minute interval) to keep DHT routing table fresh.
- ClientSwarm (`ww shell`) gains relay + QUIC transport for dialing NATted nodes.
- TTY-aware log levels: interactive shell defaults to `ww=warn` (clean REPL), daemon/pipe defaults to `ww=info`. `RUST_LOG` overrides both.
- Kernel capability binding: membrane graft caps are now iterated directly instead of via a skip-list. `http-client` carries its real capnp client.

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Stop promoting unspecified addresses (0.0.0.0, ::) as external. Only routable addresses are advertised.
- Containerfile: add `linux-headers` for Cap'n Proto compilation on Alpine (fixes missing `<linux/futex.h>`).
- `discovery_integration` tests rewritten to use `ExecutorPool` (matching prod topology), fixing a deadlock.

### Removed
- Phantom `ipfs` capability from kernel. IPFS content access goes through WASI VFS only.

### Added
- **AI skill system**: `.agents/skills/` restructured as vendor-neutral skills with YAML frontmatter. `generate.sh` produces `.claude/skills/ww-*/SKILL.md` for native `/ww-*` slash commands. Archived skills revived. Embedded encyclopedia extracted to `doc/ai-context.md`. `make agent-skills` target.
- **Namespace resolution**: `ww` standard library ships as an IPFS UnixFS tree under an IPNS name. On boot, namespaces configured in `etc/ns/` are resolved and mounted as FHS layers. Local dev builds fall back to HostPathLoader.
- `ww ns` CLI: `list`, `add`, `remove`, `resolve` subcommands for managing namespaces.
- `make publish-std` target: assembles the `ww` namespace tree, publishes to IPFS, writes CID for embedding in the host binary.
- `ww doctor` now checks namespace config and Kubo daemon reachability.
- `ww perform install` writes `~/.ww/etc/ns/ww` with the build-time bootstrap CID, and checks for Kubo availability.
- Glia standard library (`std/lib/ww/`): 7 Clojure-aligned modules — core (combinators, threading macros), string, coll (collections), test (framework), json, ipfs, evm. Imported via `(perform import "ww/core")`.
- `crates/README.md` and updated `std/README.md` documenting the std/ vs crates/ split.
- Release pipeline: 4-platform binary matrix (linux x86_64/aarch64, macOS x86_64/aarch64) with GitHub Actions
- Multi-arch container images (linux/amd64 + linux/arm64) pushed to ghcr.io/wetware/ww
- Cosign keyless container image signing via GitHub OIDC
- CHECKSUMS.txt with multihash (BLAKE3 + SHA2-256) and raw sha256sum-compatible section
- Install script (`scripts/install.sh`): one-liner installer with OS/arch detection and checksum verification
- `Cross.toml` for Cap'n Proto cross-compilation on aarch64-unknown-linux-gnu
- `Containerfile.release` for fast container builds from pre-built binaries
- Install script test suite (`tests/test_install.sh`)

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- **Security:** Identity private key no longer exposed to WASM guests. `resolve_identity()` reads identity directly from `--identity` path, never from the merged FHS tree (which is preopened to guests via WASI and published to IPFS).
- MCP wiring uses absolute binary path via `current_exe()`, fixing PATH ambiguity.
- `claude mcp add/remove` now handles idempotent exit codes (server already exists / not found) without erroring.

### Changed
- Cap'n Proto crates bumped from 0.23 to 0.25 (capnp, capnp-rpc, capnpc). Generated code now uses `GeneratedCodeArena`, removing `unsafe` from all `*_capnp.rs` output.
- **Breaking:** Kernel crate moved from `crates/kernel/` to `std/kernel/`. Now a standalone workspace-excluded crate (like shell/mcp). All path references updated.
- Moved release builds from `rust.yml` to dedicated `release.yml` workflow
- `ww perform install` suppresses internal daemon_install noise, shows clean checklist output.
- Daemon plist/systemd unit passes `--identity` as a CLI flag instead of a `path:/etc/identity` mount.
- `~/.ww/{kernel,shell,mcp}/bin/` image roots created and populated with embedded WASM on install.

## [0.0.5.0] - 2026-04-06

### Added
- `crates/stem/` crate: `StemSource` async trait abstracting epoch sources, enabling both on-chain (Atom contract) and off-chain (IPNS) epoch anchors behind a common interface.
- `AtomSource`: wraps existing `AtomIndexer` + `Finalizer` behind the `StemSource` trait.
- `IpnsSource`: polls IPNS names via IPFS HTTP API, emitting `Provenance::Timestamp` epochs for off-chain deployments.
- `StemEvent`: backend-agnostic epoch event type for the shared pin/swap/broadcast pipeline.
- `HttpClient.name_resolve()` and `name_publish()` for IPNS operations via IPFS HTTP API.

### Changed
- **Breaking:** `Epoch.adopted_block` replaced with `Epoch.provenance: Provenance` enum (variants: `Block(u64)` for on-chain, `Timestamp(u64)` for off-chain). Cap'n Proto schema updated with union-based provenance and literate documentation.
- `src/epoch.rs` refactored: `handle_epoch_advance()` is now source-agnostic, shared by all epoch backends. Legacy `run_epoch_pipeline()` preserved for backward compatibility.

## [Unreleased]

### Added
- `ww perform install`: full bootstrap (dirs, identity, daemon, MCP wiring, summary).
- `ww perform uninstall`: clean removal of daemon, MCP config, optional ~/.ww deletion.
- `EmbeddedLoader`: WASM images embedded in binary via `include_bytes!()` for pre-built distribution. ChainLoader priority: HostPath > Embedded > IPFS (local files override embedded for hot-patching).
- MCP tool responses now include `[CID: ...]` content hash for provenance tracking. CID computed from WASM bytecode via blake3, passed to guest via `WW_CELL_CID` env var.
- `ww doctor` install state checks: identity, daemon running, Claude Code MCP configured.
- CI: WASM images built before host binary (embedded via include_bytes). Container pushed to ghcr.io.
- `.agents/skills/mcp-quickstart.md`: 3-minute quickstart demonstrating provenance and capability security.
- build.rs: clear compile error when WASM files missing in release mode, empty stubs in debug mode.

### Changed
- `ww perform install` now generates identity at `~/.ww/identity` (was `~/.ww/etc/identity`).
- CI container registry switched from private registry to ghcr.io (uses GITHUB_TOKEN).
- `.agents/skills/onboard-new-user.md` rewritten for binary-first install flow.

### Removed
- `VERSION` file (version source of truth is now `Cargo.toml` only).
- `.agents/skills/{explain-concepts,browse-reference,study-examples}.md` moved to archive.

### Changed
- Val::Map now backed by persistent CHAMP trie (im::HashMap) via ValMap wrapper. O(1) clone, O(log N) insert, O(1) lookup for maps with 32+ entries (77-92% improvement). ValMap is the future seam for IPLD-backed persistent maps.
- `extract_method` moved to glia crate (was duplicated in kernel and caps), returns `(&str, &[Val])` instead of `(String, Vec<Val>)` for zero-alloc capability dispatch.
- Fn/Macro equality: `Rc::ptr_eq` identity semantics (was always-false). Functions are now equal to themselves.
- Hash + Eq implemented for Val (enables use as map keys, set elements).

### Added
- `AtomicBloom`: lock-free bloom filter for ARC cache (100K capacity, 0.001% FPR, ~244KB). `PinsetCache::probably_cached()` public API for lock-free presence checks.
- `doc/designs/fuel-scheduling.md`: EWMA ratio estimator design doc.
- Criterion benchmarks for streams, glia map, ARC cache, kernel dispatch.
- ARC cache hit/miss/eviction Prometheus counters.
- Tracing spans on RPC listeners.

### Added
- Epoch-bound Terminal login: challenge-response now signs `nonce || epoch_seq` (16 bytes), preventing both same-epoch and cross-epoch replay attacks
- Graceful epoch shutdown: configurable drain delay before epoch broadcast (SIGTERM/SIGKILL model for in-flight operations)
- `doc/replay-protection.md`: four-layer defence model documentation (domain separation, epoch binding, epoch guards, on-chain finality)

### Changed
- `Signer.sign()` now takes `(nonce, epochSeq)` instead of just `(nonce)` — old clients will fail auth (correct behavior)
- TerminalServer requires `epoch_rx: watch::Receiver<Epoch>` at construction
- EpochService accepts `drain_duration: Duration` (default 1s via `--epoch-drain-secs`)

## [0.0.5.0] - 2026-04-06

### Added
- Terminal login unit tests: matching epoch, wrong epoch_seq, epoch-advance race condition
- Epoch drain delay unit tests: deferred broadcast timing and zero-drain regression
- `EpochAdvancingSigner` test helper for simulating epoch races during auth

### Changed
- SigningDomain payload_type renamed from `/{domain}/nonce` to `/{domain}/challenge` (reflects 16-byte `nonce || epoch_seq` payload)

### Added
- `PollSet` for multiplexing extra WASI pollables (stdin, listeners) alongside RPC in guest poll_loop
- `system::run_with(poll_set, f)` entry point for guests needing concurrent async I/O
- `PollLoopExit` with cycle counter for diagnosing RPC connection drops
- 51 new tests: MCP tool dispatch, caps effect handlers, ByteStream I/O, HttpClient allowlist, membrane E2E
- `ww perform install` — bootstrap ~/.ww user layer (boot, bin, lib, etc/init.d). Idempotent.
- `ww doctor` — environment health check (rustc, cargo, wasm32-wasip2, optional Kubo/Ollama)
- MCP dynamic tools: per-capability MCP tools generated from membrane graft (host, routing, runtime, identity, http-client, import). Each tool has per-action parameter schemas. eval remains primary interface.
- MCP security: input escaping (glia_escape), action allowlisting, no generic tools for unknown capabilities
- TODOS.md: Export.schema population, MCP resources, MCP prompts, eval error improvements

### Changed
- MCP cell: async stdin via StreamReader + PollSet (fixes host:peers connection drop)
- MCP cell: tools/list returns per-cap tools dynamically instead of single static eval tool
- .agents/prompt.md: document MCP tools and ~/.ww workflow for AI agents
- Extract shared effect handlers into std/caps crate (shell + MCP share, no duplication)
- Rename NamedCap to Export in stem.capnp (membrane exports capabilities)
- Export: use Capability + Schema.Node types instead of AnyPointer + Data
- Membrane.graft() returns `List(Export)` instead of named typed fields; capabilities looked up by name
- Guest runtime: unify three duplicate poll loops (drive_rpc_only, drive_rpc_with_future, block_on) into a single generic `poll_loop<T>()`
- Guest runtime: replace `futures::noop_waker`/`poll_unpin` with `std::task::Waker::noop()`/`Pin::new().poll()`
- Glia effect handler: simplify state machine (factor out repeated handler stack push, remove no-op match)

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Shell cell: missing import handler (broke all eval with "target must be a keyword or cap")
- Shell E2E tests: WASM path mismatch (tests were silently skipping)

### Removed
- Dead code: `RpcDriver`, `DriveOutcome`, `drive_until`, `block_on` (zero callers)

### Added
- Glia: `(def m (perform import "path"))` loads and caches modules as a capability-gated effect
- `ww run --mcp`: MCP server cell (std/mcp/) with shared caps crate, Claude Code integration
- Auction example: HTTP/WAGI endpoint at /auction (curl-able JSON status)
- `HttpClient.post()`: outbound HTTP POST capability for WASM guests (domain-scoped, epoch-guarded)
- Mindshare schema + project scaffold: symmetric p2p context sharing for LLMs (`examples/mindshare/`)
- Glia shell: `(perform auction :compare)` discovers providers and compares fuel prices
- `--metrics-addr` flag: optional Prometheus metrics endpoint for fuel observability
- Fuel auction example: ComputeProvider vat cell with RFQ protocol
- `doc/guest-runtime.md`: design spec for the hand-rolled single-threaded async runtime
- `FuelPolicy` schema: `Executor.spawn()` accepts a fuel allocation policy (scheduled or oneshot)
- `FuelEstimator::new_oneshot()`: spawn cells with fixed fuel budgets that trap at exhaustion
- `Identity.verify()`: Ed25519 signature verification on the membrane (symmetric with sign)
- Init.d scripts for auction, echo, counter, and mindshare examples (all 7 examples now bootable)

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Example Makefiles: `make -C examples/foo` works from project root (CARGO variable)
- Oracle init.d: replace invalid `(with ...)` syntax with `(def http ...)` cap binding
- Counter example: remove stale schema-inject step (removed in #313)
- Shell cell: zero warnings (fix unused mut, duplicate build_dispatch call, allow dead_code on scaffolding)

## [0.0.4.1] - 2026-04-03

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- Chess and discovery examples: add missing `http.capnp` to build (required by stem.capnp import)
- Chess example: remove stale IPFS graft dependency, replay logging is now local
- Remove unused `ipfs_capnp` module from chess and discovery (stem.capnp doesn't import it)

## [0.0.4.0] - 2026-04-03

### Added
- `ww shell` CLI: connect to a running node and evaluate Glia expressions remotely
- Shell cell (`std/shell/`): WASM guest that evaluates Glia over Cap'n Proto RPC
- `Shell.eval()` interface in `shell.capnp`: send text, get result + error flag
- Client-mode libp2p swarm (`ClientSwarm`): identify + stream only, no listeners
- Shell init.d registration via VatListener spawn mode
- Prelude loaded at shell cell startup (when, and, or, defn, cond, with)
- Cap handlers for host (:id, :addrs, :peers), routing (:provide, :hash), ipfs (:cat, :ls)
- rustyline REPL with 30s eval timeout and Ctrl-D/exit support

## [0.0.3.0] - 2026-04-03

### Added
- Capability threading: `with` block grants in init.d scripts now flow into spawned cells' membranes as `extras` in the graft response
- `NamedCap` schema type for forwarding type-erased named capabilities across the spawn pipeline
- `Membrane.graft()` returns an `extras` field containing init.d-scoped capability grants
- `VatListener.listen()` and `Executor.spawn()` accept optional `caps` parameter for capability forwarding
- Dual-transport cell registration: one binary can serve both vat RPC (libp2p) and HTTP/WAGI from a single init.d script
- `with` prelude macro for capability grant bindings in glia scripts
- `Val::Cell` type: bundles wasm + schema + captured capabilities from lexical scope
- `cell` builtin: constructs Cell values, scanning the environment for `Val::Cap` bindings
- `(perform host :new-http-client)` returns an HttpClient capability to glia scripts
- `(perform host :listen <cell>)` for VatListener and `(perform host :listen <cell> "/path")` for HttpListener
- Oracle example HTTP mode: stateless per-request JSON endpoint via `curl`

## [0.0.2.0] - 2026-04-02

### Added
- Ratio-based EWMA fuel estimator replacing the binary AIMD scheduler. Tracks consumed/budget ratio via exponential moving average, sizes budgets inversely: I/O-bound cells get large budgets, compute-heavy cells get small ones.
- `src/sched.rs` module with shared scheduling constants (fuel limits, yield interval, epoch tick rate)
- Epoch-based refueling via `epoch_deadline_callback`. Compute-bound cells that don't make host calls get refueled every 10ms, preventing `Trap::OutOfFuel`. The epoch callback only updates the EWMA for cells with zero host calls that epoch, avoiding false observations for I/O cells that straddle epoch boundaries.
- Epoch tick task on executor worker 0 (calls `Engine::increment_epoch()` every 10ms on the shared Engine)
- Shared `Arc<Engine>` in `ExecutorPool` with `engine()` accessor for callers

### Changed
- AIMD fuel scheduler (`FuelScheduler`) replaced by `FuelEstimator` in `ComponentRunStates`
- Fuel budget is now the scheduling quantum: larger budget = higher effective priority
- Wasmtime engine config now enables `epoch_interruption(true)` alongside existing fuel support
- Call hook logs EWMA ratio alongside budget for observability

### Removed
- AIMD constants (`ADDITIVE_INCREMENT`, `DECREASE_FACTOR_NUM/DEN`)
- Binary 50% threshold classification (replaced by continuous ratio tracking)

## [0.0.5.0] - 2026-04-02

### Added
- `Runtime` capability with system-wide WASM compilation caching (BLAKE3-keyed, shared across all cells)
- `--runtime-cache-policy` CLI flag (`shared`/`isolated`, default `shared`, env `WW_RUNTIME_CACHE_POLICY`)
- `Executor.spawn(args, env)` now accepts per-request arguments and environment variables
- WAGI cells receive proper CGI env vars (`REQUEST_METHOD`, `PATH_INFO`, etc.) at spawn time

### Removed
- Old `Executor` interface (runBytes, echo, bind)
- `BoundExecutor` interface (collapsed into new `Executor`)
- `Host.executor` method (Runtime comes from membrane graft, not Host)
- Glia shell `(perform executor :echo ...)` command

### Changed
- Membrane graft returns `runtime :Runtime` instead of `executor :Executor`
- `Runtime.load(wasm)` is the OCAP attenuation boundary: returns a scoped `Executor` bound to one binary
- One RuntimeImpl per worker thread, shared across all cells via client cloning
- Listeners (StreamListener, VatListener, HttpListener) take `Executor` instead of `BoundExecutor`
- Kernel `:run` and `:listen` handlers use two-step `runtime.load()` → `executor.spawn()` pattern
- Cap'n Proto pipelining resolves `load()` → `spawn()` in one round-trip
- All documentation, agent prompts, example READMEs, and init.d scripts updated for Runtime API

## [0.0.4.0] - 2026-04-02

### Added
- Lazy virtual filesystem (`CidTree`) resolves guest paths through IPFS directory DAGs on demand
- 3-tier directory listing cache: in-memory LRU → staging disk → IPFS daemon
- `resolve_mounts_virtual()` produces a merged root CID without materializing files
- Atomic root-CID swap via `ArcSwap` for epoch updates (FS swap happens-before capability death)
- Pre-warm root directory listing before epoch swap

### Removed
- IPFS capability (`ipfs` field) from membrane graft response (stem.capnp)
- `EpochGuardedIpfsClient` and `EpochGuardedUnixFS` from host RPC layer
- 7 IPFS capability tests (replaced by VFS tests in fs_intercept and vfs modules)

### Changed
- Kernel ipfs handler reads through WASI virtual FS instead of Cap'n Proto RPC
- `(perform ipfs :cat path)` and `(perform ipfs :ls path)` now use `std::fs`
- `(perform ipfs :add)` returns error (deferred to stem contract)
- Kernel boot sequence (`run_initd`) uses WASI `read_dir` + `read` instead of IPFS ls/cat
- One filesystem surface: all guest content access goes through WASI virtual FS

## [0.0.3.3] - 2026-04-02

### Fixed
- **`ww run std/kernel` fails after install.** The install script only fetched the host binary; WASM cells and glia stdlib were never placed on disk. The mount resolver only checked CWD, so `std/kernel` was unresolvable from any directory other than the repo root. Fixed in three parts: (1) `resolve_source()` in `src/mount.rs` falls back to `~/.ww/<path>` when a relative mount source does not exist at CWD (resolution order: CWD → ~/.ww/ → unchanged); (2) `scripts/install.sh` now fetches kernel, shell, mcp WASM cells and glia stdlib into `~/.ww/std/` from the same IPFS release tree used for the binary; (3) `fetch_to()` cleans up empty files on `ipfs cat` failure to prevent ghost 0-byte artifacts.
- **CHECKSUMS.txt missing section headers.** The CI publish job wrote bare `sha256sum` output without `# sha256` / `# blake3` section headers, but `install.sh` greps for `^# sha256` to locate checksums — so verification was silently skipped for every IPNS installation. Added section headers matching the format used by `make publish`.
- All documentation uses correct `(perform cap :method ...)` Glia syntax
- Removed last stale references to schema-inject and custom sections from embedded context
- Example READMEs match actual init.d scripts (schema arg, subcommands)

## [0.0.3.2] - 2026-04-02

### Changed
- Cell guests dispatch on subcommands instead of envvars: no args = cell mode, `serve` / `consume` for application roles
- Init.d scripts only register cells; user starts services from the Glia shell with `(perform executor :run wasm "serve")`
- `WW_CELL_MODE` envvar is now informational only (set by kernel, not used for dispatch)
- `WW_CELL=1` envvar removed entirely

## [0.0.3.1] - 2026-04-02

### Changed
- All example READMEs rewritten with consistent hand-holding structure

## [0.0.3.0] - 2026-04-02

### Added
- `ipfs :add` handler: `(perform ipfs :add <bytes>)` returns CID
- `ww init <name>` scaffolds typed cell guest projects
- `ww build` places artifacts in bin/ (wasm + schema)
- Oracle example README
- Init.d scripts for all examples (chess, discovery, oracle, echo, counter)

### Changed
- Kernel reads schema from explicit RPC params (not WASM custom sections)
- Example Makefiles simplified (no schema-inject step)

### Removed
- `schema-inject` binary and `inject` feature from schema-id crate
- WASM custom section extraction from kernel
- Cell-building functions from schema-id (build_cell_capnp_message, etc.)
- ~900 lines of custom section infrastructure and tests

## [0.0.2.0] - 2026-04-01

### Added
- Price oracle demo — end-to-end multi-agent example with capability-scoped HTTP, Cap'n Proto RPC, and DHT discovery (#171)
  - `HttpClient` capability for domain-scoped outbound HTTP
  - `WagiService` — axum HTTP server on dedicated OS thread with channel-based CGI dispatch
  - `VatListener.serve()` for persistent capability export (no per-connection cell spawning)
  - `VatHandler` union: `spawn` (BoundExecutor) vs `serve` (AnyPointer) in system.capnp
  - `HttpListener` with `RouteRegistry` bridging axum threads to Cap'n Proto event loops
  - `--http-listen` CLI flag for enabling the HTTP server
  - Oracle example guest: dual-mode WASM binary (service + consumer), Blocknative gas price feed, schema CID pipeline, 7 unit tests
  - `AuthPolicy` trait stub for pluggable authentication (Terminal challenge-response)

## [0.0.1.1] - 2026-04-01

### Changed
- AIMD fuel scheduler uses classic `budget * 3/4` decrease instead of `consumed * 3/4`. Smoother convergence, no oscillation for guests alternating between I/O and compute.

## [0.0.1.0] - 2026-04-01

### Changed
- Every cell type now gets membrane RPC and WIT data_streams. HTTP/WAGI cells can access host capabilities (IPFS, routing, identity) through the WIT side-channel while using stdin/stdout for CGI I/O. No more "lightweight" cells that miss out on the capability system.
- One spawn path for all cell types. The `lightweight` flag and `new_lightweight()` are gone. Cell types are differentiated by stdin/stdout semantics, not by which host plumbing they get.
- Vat cells use stdin as a shutdown signal: closing stdin tells the cell to drain gracefully. No bytes are ever written (equivalent to Go's `<-chan struct{}`). `handle_vat_connection` closes stdin on all exit paths (peer disconnect, bootstrap timeout, capability extraction failure) to prevent orphaned processes.

## [Unreleased]

### Added
- Thread-per-subsystem runtime inspired by Cloudflare Pingora (#302)
  - Each subsystem (libp2p swarm, epoch pipeline, WASM executor) runs on its own OS thread with its own single-threaded tokio runtime
  - `Service` trait + `Host` supervisor for lifecycle management and coordinated shutdown
  - `ExecutorPool` with M:N cell scheduling: N worker threads, each `current_thread` + `LocalSet`, least-loaded assignment with round-robin fallback
  - `SwarmService` and `EpochService` run on dedicated threads, isolated from cell execution
  - `--executor-threads` CLI flag (0 = auto-detect CPU cores)
  - Kernel cell runs inside ExecutorPool instead of on the CLI thread
  - `SpawnRequest` struct with cell name, factory, and optional result channel for exit code piping
  - Per-cell tracing spans for readable multi-cell `RUST_LOG` output
  - Cell panic detection and logging via JoinHandle monitoring
  - `CompilationService` stub for off-thread WASM compilation with blake3-keyed cache
  - Bounded spawn channel (depth 64) with `try_send` to prevent self-deadlock
  - 14 unit tests covering host lifecycle, executor pool scheduling, round-robin distribution, panic handling, exit code piping, and bounded channel backpressure

### Changed
- `spawn_rpc_inner` and child cell spawn paths use ambient `LocalSet` instead of nested `LocalSet`, enabling proper M:N cooperative scheduling across cells on the same worker thread
- `SwarmService` and `EpochService` now respect shutdown signal via `tokio::select!`
- `ExecutorPool` stores worker `JoinHandle`s and joins them on drop for clean shutdown
- Process.kill() RPC for cell termination (#305)
  - Kill signal via watch channel, exit code 137 (SIGKILL convention)
  - Both lightweight and full spawn paths support kill via `tokio::select!`
- Lightweight spawn path for ephemeral cells (#305)
  - Skips membrane/RPC setup for WAGI/CGI cells, reducing per-request overhead
- Prerequisite spikes for thread-per-subsystem runtime (#306, refs #302)
  - Spike 1: Two cells interleave on shared LocalSet via fuel yields
  - Spike 2: Two Cap'n Proto RPC systems coexist on shared LocalSet
  - Spike 3: Off-thread WASM compilation (267x speedup via serialize/deserialize)
  - Bonus: current_thread runtime in std::thread (worker thread topology)
- WAGI adapter and guest crate for WAGI cells (#304)
  - `WagiAdapter` with `build_cgi_env()` and `parse_cgi_response()` (16 unit tests)
  - `wagi-guest` crate: zero-dependency helper library for WAGI cells
  - Counter example rewritten from 305 lines of FastCGI to 32 lines using `wagi-guest`
- AIMD fuel scheduler for cooperative M:N cell scheduling (#303)
  - Additive-increase multiplicative-decrease fuel budgeting at wasmtime host call boundaries
  - Cells yield every 10K instructions; I/O-efficient cells converge to 10M fuel, compute-heavy to 10K
  - 10 unit tests for FuelScheduler convergence and clamping behavior
