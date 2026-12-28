# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Install the regular executable `~/.ww/bin/glia` forwarder with safe-file
  ownership checks and repair across reinstall, Host upgrade/rollback and image
  upgrade/recovery. It forwards to the absolute installed `~/.ww/bin/ww glia ...`
  path without PATH lookup or fallback
  ([#868](https://github.com/wetware/ww/issues/868)).

- Add an internal user Terminal path for local components and accepted
  compiler output. Reject competing program grants and retain the selected
  Executor's limits. Stop before dispatch if the compiler observed an
  interrupt while returning its output. Public `ww run` admission remains unchanged
  ([#1152](https://github.com/wetware/ww/issues/1152)).

- Produce discovery listener suffixes and Host-wide connectivity from
  actual Host swarm events. Listener-only changes refresh metadata without
  replacing generations; only authenticated protocol-compatible Wetware
  connections set connectivity. Reconcile with production `DiscoverySink`
  and stock SmartDial discovery dialing; stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Accept newly added `changelog.d/` fragments as an alternative to direct
  CHANGELOG.md updates in the required changelog check and the pre-push
  hook, with shared fail-closed enforcement, fragment guidance in
  `doc/changelog.md`, and regression coverage. Direct CHANGELOG.md edits
  remain valid during migration
  ([#1311](https://github.com/wetware/ww/issues/1311)).
- Implement production `CandidateSink` admission for one bounded
  single-peer candidate list and stock libp2p SmartDial discovery dialing
  (QUIC preference, native staggered TCP fallback, OS routing, expected
  PeerID verification and shared bounded pending admission, duplicate
  suppression and stale-generation rejection). The custom interface-scoped
  TCP transport was removed; ordinary OS routing is accepted for R3 and
  strict outbound interface confinement is withdrawn as an R3 requirement
  (revisited only upon demonstrated need, preferably upstream). Stock
  discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).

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
  component, while Host event producers, CandidateSink Host/PID0 wiring,
  CLI/default activation and physical acceptance remain separate slices
  ([#1043](https://github.com/wetware/ww/issues/1043)).

- Add `scripts/render_changelog.py`, a deterministic renderer for `changelog.d/`
  fragments used by release curation, with regression fixtures and tests. CI
  fragment acceptance and contributor guidance remain deferred until the
  canonical changelog and release procedure are ready
  ([#1311](https://github.com/wetware/ww/issues/1311)).
- Add fixture-local Survey protocol and discovery Cell experiments: the Survey
  protocol provides deterministic timing, suppression, bounded parsing, and
  packed Cap'n Proto and compact framing; ordinary P3 Cells exercise controlled
  and loopback multicast Topics. Survey v1 carries request eligibility in the
  root data word with optional PeerID/transport suffixes and covers
  multi-interface snapshots, active/passive connectivity, overload counters and
  warnings, cancellation, epoch retirement, and partition recovery. Its
  provisional startup jitter default is the ratified 0–20 ms; the 0–14 ms and
  5–20 ms variants remain comparison evidence. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Add opt-in Linux and macOS interface observation for discovery generations,
  with Host interface-generation management for injected observations.
  Discontinuities retire affected owners even when addresses and indices repeat;
  healthy owners have no time limit. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Add `Interfaces.watch` and a bounded Host capability server for discovery
  snapshots, and connect Linux and macOS interface observation to opt-in
  multicast grants. Retiring a generation revokes its grants independently of
  snapshot reads; the Host withdraws retired grants before joining workers.
  Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Add explicit Host ownership of interface-bound IPv4 multicast Topics on Linux
  and macOS, with separate receive and transmit sockets per generation.
  Ordinary dials to the same peer can use independent routes; stock discovery
  remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Add a bounded in-memory `Topic(Datagram)` adapter with independent ingress and
  egress limits; only the Host supplies receive metadata. Share native and guest
  bindings for IPv4 `SocketAddress`, `Datagram` and `CandidateSink`, with the P3
  fixture using the shared schema. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Add shared native and guest `Topic(T)` bindings and a bounded in-memory
  `Topic(Payload)` server in `rpc`, plus `Subscription.wait()` to observe
  subscription termination. Shared bindings let publishers observe admission or
  rejection; the in-memory server awaits admission only. Each subscriber has an
  independent queue and one outstanding callback, and cancellation, revocation
  and epoch retirement stop delivery. The schema adds no bootstrap grant
  ([#1075](https://github.com/wetware/ww/issues/1075)).
- Add an untrusted dictionary example with ordinary P3 Cells. The owner Cell
  retains full dictionary authority; a client Cell receives a runtime membrane
  allowlist that refuses updates at the capability boundary
  ([#1088](https://github.com/wetware/ww/issues/1088)).
- Add the canonical Tidepool HTTP test fixture with five pinned response bodies,
  a SHA-256 manifest and the expected crawl graph under
  `tests/fixtures/tidepool/` ([#1272](https://github.com/wetware/ww/pull/1272)).
  Qualify bounded HTTP fetch and link extraction against it with a loopback
  reference server, enforcing the workload's 64 KiB application-level response
  bound while leaving the runtime's existing 16 MiB response limit unchanged.
  Add a manual installed-Host qualification fixture for the Rust Tidepool WAGI
  handler using an operator test PID0 overlay, explicit `HttpListener.listen`
  delegation and a pre-bound handler Executor; it verifies canonical responses,
  query metadata, same-prefix replacement and stock reboot teardown without
  changing production PID0 or application provisioning.
- Compose named-command search from `WW_PATH` and resolve names through the
  authenticated user Terminal. Unset implies `@host`; an explicit empty value
  disables named lookup; otherwise colon-separated local directories, directory
  CIDs, `/ipfs/` and `/ipns/` paths keep their order, with `@host` expanded in
  place to policy-selected directories. `ww run NAME` searches in configured
  order, requires the session `Runtime` for immutable entries, and checks the
  exact Executor bytecode CID; `WW_EXECUTOR_FD` initially retained its existing
  delegated path, which the legacy command-publication retirement below removes.
  Only verified absence advances; local-only configurations do not read policy
  paths, and search configuration grants no execution or retrieval authority
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- Route ordinary explicit local components, CIDs, IPFS and IPNS operands through
  the authenticated user Terminal. `Runtime` sessions load immutable inputs on
  the Host; unique image-bound `command.executor` sessions verify exact local or
  Kubo-resolved bytes. Preserve directory `main.wasm`, IPNS resolution and
  `argv[0]` conventions; ordinary admission no longer uses the legacy command
  client. Share exact component checks, process ownership and command I/O
  between delegated Executors and the authenticated user session, while public
  `ww run` admission remains unchanged
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- Record the verified `/bin` directory CID during kernel preparation for each
  effective FHS root. An absent `/bin` leaves authentication unchanged; add
  `Membrane.graft.commandPath` for policy-selected directory CIDs. The stock
  owner session discloses the effective generation's `/bin` directory when
  present, and disclosure grants no execution authority
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- Resolve UnixFS directory operands in `ww run` to their immediate `main.wasm`.
  Preserve the immutable root, relative executable path, and application
  arguments; directory and explicit file operands use the existing command grant
  checks ([#1068](https://github.com/wetware/ww/issues/1068)).
- Save the default Host multiaddr with its Peer ID in `~/.ww/command-host` and
  the recipient key path in `~/.ww/command-identity`. `ww run` still requires a
  Host grant, and each command environment variable overrides its file. Run
  bundled commands by name with `ww run NAME`; for example, `ww run welcome`
  selects `/bin/welcome.wasm` in the selected Host's effective FHS, and the
  caller still needs a grant for that executable. Use `./welcome` for a local
  file. These legacy command-specific files and settings are later rejected with
  actionable diagnostics by the retirement entry below.
- Add `ww auth check` and `ww stat` for the local user Terminal using a shared
  user Terminal client. Each command pins the Host from `~/.ww/identity` and
  opens its own pinned session to authenticate once; `ww stat` requires the
  policy to grant `Stat`, and Ctrl-C can cancel the initial dial and protocol
  negotiation. Command admission remains unchanged
  ([#925](https://github.com/wetware/ww/issues/925),
  [#1152](https://github.com/wetware/ww/issues/1152)).
- Retain an interrupted command spawn until its reply or deadline, and report
  unconfirmed cleanup when the caller cannot verify termination through the
  owning Process ([#1152](https://github.com/wetware/ww/issues/1152)).
- Return a fresh `CellInstanceId` alongside the owning `Process` from
  `Executor.spawn`. Copying the ID grants no authority and does not keep the
  Cell alive; record the immediate local spawning Cell's `CellInstanceId`
  through child cleanup, while parentage remains unknown without a live local
  invocation origin ([#926](https://github.com/wetware/ww/issues/926)).
- Preserve the administrative `UserId` of privately issued execution grants
  through `Runtime.load`, `Executor.withLimits` and spawn. Grants can share
  compiled code while retaining separate fuel limits; existing public
  constructors still issue unattributed grants
  ([#926](https://github.com/wetware/ww/issues/926)).
- Add regression tests for content-loaded `Runtime.load` Executor ownership and
  retained Process attribution across credential rotation and policy replacement
  ([#926](https://github.com/wetware/ww/issues/926)).
- Add package-bound supervisor launch test coverage for delegation of an
  image-bound Executor; document the
  [provisioned application launch contract](doc/application-launch.md) as a
  proposed extension rather than implemented behavior (#1059).
- Add `AuthPolicy.authorize` and a typed `UserId` to the Cap'n Proto schema,
  plus portable `UserId` values and `TerminalServer::with_user_policy` to
  `wetware-authority`. Trusted policies can map multiple login keys to one user
  and issue epoch-bound sessions; rotating a login key preserves the user ID. A
  test PID0 launches a Rust policy Cell that issues live sessions; the fixture
  checks method restrictions through delegation and retires issued grants when
  PID0 stops ([#925](https://github.com/wetware/ww/issues/925)).
- Add `ww image materialize` for Stem publishers. Compose an explicit FHS base
  and ordered overlays, consume whiteouts, and print the recursively retained
  image CID after static PID0 validation
  ([#1178](https://github.com/wetware/ww/issues/1178)).
- Add an opt-in Composer profile for whiteout manifests. Composer applies
  deletions before merging the layer payload and produces a compact UnixFS root
  ([#1178](https://github.com/wetware/ww/issues/1178)).
- Select one complete FHS image for boot and image check. Use `--root-cid` or a
  Stem to select an alternative to the installed image, and apply Composer
  whiteouts through explicit overlays
  ([#1178](https://github.com/wetware/ww/issues/1178)).
- Add the welcome command Cell, include it in new signed FHS packages, and track
  its installed bytes through repair, image updates and uninstall; add a v0.2.0
  walkthrough for printing the Host Peer ID with local, IPFS and IPNS launches
  (#987).
- Create a private caller key on install and reuse it on rerun, keeping the Host
  identity separate (#1026). Later R3 installs stop creating installer-generated
  command caller keys and use the single persistent `~/.ww/identity` with the
  authenticated user Terminal (see below).
- On a fresh preview install with no saved Host setting, pin the local Host and
  grant the installed caller access only to the authenticated bundled `welcome`
  Cell. Run `ww boot`, then `ww run welcome` in another terminal. The grant
  survives Host restarts and reinstall; a change to the kernel or welcome bytes
  disables it, and explicit settings take precedence (#1028). Later R3 installs
  stop creating installer-generated welcome grants and use the single persistent
  `~/.ww/identity` with the authenticated user Terminal (see below).
- Offer optional OS PATH setup in eligible interactive R3 installations with a
  default-Yes `[Y/n]` prompt. The prompt shows the exact destination file and
  proposed addition; a completed Enter or `y`/`yes` line accepts, while explicit
  refusal, unterminated/partial input, EOF, interruption, timeout, and invalid
  responses leave shell files untouched. `WW_CONFIGURE_PATH=0` skips the prompt;
  it never configures `WW_PATH`. This supersedes the earlier macOS-only opt-in
  `.zshrc` behavior with `WW_CONFIGURE_PATH=1`
  ([#1028](https://github.com/wetware/ww/issues/1028)).
- Install a local Host with `make install-dev` on a managed installation. Keep
  signed rollback history and use `ww upgrade` to return to a signed release.

### Changed

- Cancel superseded Fast CI pull request runs on `glia/first-command` while
  preserving serialized integration push qualification
  ([#1251](https://github.com/wetware/ww/issues/1251)).

- **Breaking:** Retire legacy command publication, installer-generated welcome
  grants, and `WW_EXECUTOR_FD`. `ww run`, `ww auth`, `ww stat`, and `ww boot`
  authenticate through the active `/boot/auth.wasm` user Terminal and reject
  obsolete command-specific settings and files with actionable diagnostics while
  preserving existing state
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- **Breaking:** Extend discovery `SocketAddress` with a validated IPv6
  representation. IPv4 wire compatibility holds in both directions; Rust callers
  must replace `get_ipv4()` with `require_ipv4()?` or `ip()?`. Legacy readers
  cannot distinguish IPv6 from IPv4, and discovery transport remains IPv4-only
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- Promote the discovery interface schema and bindings: bounded listener
  suffixes, TCP/QUIC v1 candidate transports, and a watchable Host-wide
  connectivity Boolean. CandidateSink uses a fresh interface ID instead of
  reusing the pre-transport interface; listener-only updates preserve
  generations and grants. Stock discovery remains inactive
  ([#1043](https://github.com/wetware/ww/issues/1043)).
- **Breaking:** `Runtime.load` now accepts `Executable` and returns a
  pipelineable `Executor` and typed `LoadOutcome`. General Runtime grants cover
  bytecode, verified raw blocks and UnixFS files by CID or rooted path. Rebuild
  Hosts and guests together and update method allowlists; image-bound Executor
  grants retain their scope
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- **Breaking:** Let PID0 register an execution ceiling for the trusted policy
  Cell. The user Terminal binds staged Runtime and image-bound Executor grants
  to the policy's validated `UserId` only when login commits; cancellation,
  disconnect, deadlines and generation retirement discard pending grants. Stock
  PID0 registers a general ceiling for each selected policy within Host limits.
  Review replacement policies before explicit migration
  ([#925](https://github.com/wetware/ww/issues/925),
  [#926](https://github.com/wetware/ww/issues/926)).
- **Breaking:** Bind user login proofs to the pinned Host PeerID and the
  reserved `/ww/0.2.0/terminal` service. Upgrade user Terminal clients and Hosts
  together; there is no fallback. Application and command authentication stay
  unchanged ([#925](https://github.com/wetware/ww/issues/925)).
- **Breaking:** Add a personal owner policy for explicit development mounts.
  Stock PID0 can admit the Host principal through the user Terminal using the
  existing identity; each owner login receives a user-bound Runtime under stock
  PID0, while node signing, registration and issuance remain private. Existing
  installations require explicit migration
  ([#1151](https://github.com/wetware/ww/issues/1151)).
- Propose `0.2.1` for fresh installations. Release descriptor schema 2 signs the
  FHS file inventory, including the bundled `welcome` command; the installer
  requires an independently pinned schema 2 verifier.
- Share a bounded peer address store between Finder and new application stream
  dials. New stream dials exclude expired and backed-off routes and try up to
  two routes concurrently so one stalled negotiation can no longer block the
  second route. Rust callers constructing `host::Behaviour` can set `stream` to
  `host::Streams::default()` instead of `libp2p_stream::Behaviour::new()`;
  `Net::stream_control()` and `stream.new_control()` keep their signatures.
- Update libp2p to `0.57.1` with the existing networking features.
- Find a usable OpenSSL 3 or later installation for release verification,
  including Homebrew locations, and improve feedback when IPFS is offline or a
  transfer stalls (#988).
- Summarize confirmed swarm TCP and QUIC listeners by port in compact Host logs,
  and log address additions and expirations at DEBUG (#1033). Use faint metadata
  and terminal-native severity colors in compact Host logs.
- Pass the CLI stdout terminal hint to each `ww run` invocation. The welcome
  Cell colors terminal output automatically, honors `NO_COLOR`, and prints plain
  text when redirected; both modes include project links.
- Use `ww image upgrade` for signed FHS upgrades. The compatibility alias
  `ww image update` and the version 1 JSON format remain available. Match
  `ww upgrade` terminal headings to `ww image upgrade`: a diamond (◇) marks an
  available Host upgrade and a check mark (✓) marks a completed upgrade;
  redirected output stays plain and JSON output is unchanged.
- Run Fast P3 component tests in three matrix shards for direct pull requests
  while keeping one serial cache-producing job on base pushes under the existing
  `fast-p3` identity. Matrix/serial inventories and event validation fail
  closed, and pull request caches remain restore-only
  ([#1253](https://github.com/wetware/ww/issues/1253)).

### Fixed

- Reserve one pending stream and two live VAT permits for the Host-controlled
  user Terminal within the existing limits. With a two-permit ceiling, reserve
  one live permit; an authenticated generation requires at least two permits.
  Keep raw VAT permits charged through RPC driver teardown
  ([#1204](https://github.com/wetware/ww/issues/1204)).
- Bound pending inbound application streams per registration and Host. At
  capacity, shorter queues can claim space from longer queues; expire stalled
  streams and discard work when a listener retires. Report stream and connection
  rejection reasons separately
  ([#1204](https://github.com/wetware/ww/issues/1204)). Recovery guidance
  records how inbound stream drops and TCP connection limits affect recovery,
  and opt-in tests cover concurrent reauthentication after policy replacement
  ([#1113](https://github.com/wetware/ww/issues/1113)).
- Recover relay reservation capacity after a failed request or a closed relay
  listener. The Host can reserve a replacement without restarting.
- Keep shared listen addresses in Host snapshots and advertisements until the
  last listener expires the address or closes. Ignore duplicate address events
  when updating advertisements.
- Make `ww image upgrade` verify and recover the complete signed FHS inventory,
  including the welcome Cell, without replacing or restarting the Host.
- Use the independently pinned v0.2.0 verifier when installing the published
  v0.2.0 release, so its native installer checks the boot-v2 kernel contract.

### Security

- Install the bundled owner authorization policy at `/boot/auth.wasm` in signed
  FHS packages, and stop creating installer-generated command caller keys or
  welcome grants. Fresh personal installations use the single persistent
  `~/.ww/identity` with the authenticated user Terminal; custom or incompatible
  installed policies are preserved and refused fail closed
  ([#1152](https://github.com/wetware/ww/issues/1152)).
- Stock PID0 launches and supervises the policy Cell selected by
  `/boot/auth.wasm`. The Cell can read configuration from the effective FHS
  through `WW_ROOT`; stock PID0 supplies public `peerId` metadata and keeps node
  signing private. Failed initialization blocks readiness, any policy exit
  retires the generation, and boot behavior stays unchanged with no policy file.
  Require PID0 to register a policy before the Host reports readiness when the
  effective FHS contains `/boot/auth.wasm`; the Host then gates the user
  Terminal and command listener on readiness while each retains its own
  authorization policy. Revoke epoch-scoped grants when PID0 exits or the Host
  cancels supervision; pending logins cannot commit after retirement, and late
  cleanup leaves the next generation's grants intact
  ([#925](https://github.com/wetware/ww/issues/925)).

## [0.2.0] - 2026-12-10

### Added

- Add `Executor.withLimits` to restrict lifetime and per-epoch fuel
  independently for each Cell. Legacy `spawn` inherits the receiving Executor's
  ceilings. Add exact fuel metrics for the four limit combinations (#881).
- Support authenticated native Host upgrades and rollback for explicitly
  bootstrapped, receipt-owned ARM64 macOS LaunchAgents. Recovery restores the
  original running or stopped disposition (#740).
- Record the ratified Glia command ABI, byte I/O and frontend contracts with
  handwritten ABI fixtures and corpus checks (#865, #866), and document the Glia
  language and first-command subset with conformance fixtures and archived
  Banjul evidence (#864).
- Run a command Cell on an already-running Host with `ww run SOURCE [ARG...]`.
  Stock PID0 grants one configured recipient an image-bound Executor. The Unix
  CLI accepts a local file, file CID, IPFS path or IPNS path and forwards the
  Cell's streams and exit status (#863).
- Installation without arguments discovers the signed release through
  `ww-release` on macOS or Linux and shows progress during signed release
  discovery and manifest verification. After a signed installation, report the
  installation location, full release CID, and shell-specific next steps, and
  offer interactive users a default-No PATH configuration prompt (#856).
- Trusted hosts can request bounded snapshots of a Cell's fuel policy, desired
  quantum, grants, physical fuel, epochs, authority ledgers and committed
  decisions at Store ownership boundaries (#781, #752, #756). One outstanding
  request is allowed; contention, timeout and owner termination are explicit. A
  local P3 reporter explains grant clamping without adding telemetry to the
  default fuel path. The v0.1.1 inspection snapshot reported the EWMA ratio
  instead of the desired quantum.
- `/metrics` reports physical fuel units accounted for at settlement boundaries
  through `ww_fuel_settled_units_total{policy}`. Two fixed series distinguish
  scheduled and one-shot Cells and retain counts after termination. Counts
  include reserve overshoot; it excludes terminal lower bounds and unavailable
  charge, whereas the `v0.1.1` wording excluded fuel left unsettled when
  execution ended. Store-local accumulation publishes every 256 settlements, at
  epoch and terminal boundaries, and on Store destruction. Live scrapes can lag
  pending values (#752).

### Changed

- **Breaking:** `HttpClient.post` now pulls a one-shot request body from the
  Cell in chunks of up to 64 KiB, with a 16 MiB total limit. POST returns 307
  and 308 responses to the caller. GET and POST retain the streaming response
  ABI. Rebuild Cells that call the HTTP dialer against the new schema.
- **Breaking:** Start the foreground Host with `ww boot [OPTIONS] [MOUNT...]`.
  This frees `ww run` for Cell execution. Replace `run` in service definitions,
  container overrides, and startup scripts. Both Hosts in a managed upgrade or
  rollback must support the same `boot` service definition (#862).
- **Breaking:** Set the Host package version to `0.2.0` for R2 qualification.
  The selected GNU ARM64 upgrade fixture starts at `87cdb530`. Native upgrade
  and rollback between the published R1 Host and this Host are unsupported.
- **Breaking:** Use `FuelScheduler` and `Builder::with_fuel_scheduler` in native
  callers; the former names `FuelEstimator` and `Builder::with_fuel_estimator`
  are deprecated. An explicit native quantum now applies throughout the
  invocation. Rename direct `ComponentRunStates::fuel_estimator` field access to
  `fuel_scheduler`. Remove the EWMA ratio getter, scale, snapshot fields, trace
  field and test observations. Migrate uses of the removed native diagnostics
  and `HostReturn` receipt using the
  [fuel inspector compatibility notes](doc/designs/fuel-inspector.md#native-diagnostic-compatibility)
  (#881).
- **Breaking:** Consume a Cell's single execution admission on the first poll of
  its run future. The execution owner retires its final grant after the driver
  releases the Store. Native callers can inspect terminal fuel evidence through
  `Proc::terminal_fuel()`. Direct mutable `Proc::store` access is private
  (#881).
- Carry each Cell's 10,000-unit executor handoff allowance across fuel grants
  and epoch renewals. Use synchronized positive refills and a 1,024-unit reserve
  independent of the 8 MiB executable admission limit (#881).
- Fix the default desired fuel quantum at 1,000,000. A one-shot spawn clamps it
  once to its normalized `minPerEpoch` and `maxPerEpoch`. A floor above
  1,000,000 can now raise the first grant; lifetime and epoch balances still cap
  every grant. Ordinary linked imports retain the active grant. Synchronized
  epoch callbacks debit the old allowance before renewal (#881).
- Include an ordinary terminal return in exact settled units when a single raw
  Wasm activation returned across startup and execution, the typed call and
  event loop succeeded, and the live installation has a matching positive
  balance. Uncertain installations retain a separate lower bound or unavailable
  amount. Typed WASI exit preserves its selected status (#881).
- Reject malformed argument or environment lists at `Executor.spawn` before
  child admission. Valid omitted, empty, and ordered lists remain accepted
  (#951).
- Build the release Host without embedding kernel and status components.
  Installation reads the FHS from the selected package or an existing
  installation receipt.
- Require PID0 to export `wetware:kernel-runtime/boot@2.0.0` with bounded
  initialization. The Host checks the component before execution and waits up to
  30 seconds for the first generation readiness commit after admission. The Host
  commits readiness after service installation succeeds and reports typed boot
  errors (#903).
- Build the Host, FHS and examples with plain `make` without publishing the std
  namespace. Use `make publish-std` to publish it explicitly (#847).
- Withdraw queued Cell-owned filesystem, VAT negotiation, and shared Kubo pin
  work when the Cell closes or its dial caller drops; entered work retains
  ownership and capacity through actual completion and late failure reporting.
  Queued filesystem work retains Host logical and foreground capacity after
  waiter drop and releases both permits after backend settlement (#785, #905,
  #907, #908, #920).
- Limit new GNU ARM64 Linux `ww.service` registrations to three starts per
  budget, including manual starts. Native upgrade preflight rejects unbounded
  retry policies before stopping the running Host (#739).
- Report effective Host listener addresses at startup and print
  `[kernel][INFO] ready` after PID0 commits readiness. JSON logs identify
  listener announcements with event code 112.

### Removed

- **Breaking:** Remove the native Rust `cell::Loader` trait and the four
  implementations in `cell::loaders` (#952).

### Fixed

- One-shot Cells now enforce cumulative fuel authority across every grant. Start
  functions and command execution share lifetime and per-epoch ledgers.
  Temporary epoch exhaustion suspends ongoing work until renewal. A zero
  lifetime allowance rejects execution before instantiation. The `v0.1.1`
  wording described shared total and per-epoch ledgers across initial, startup,
  host-return, and fuel-slice work, cumulative `maxPerEpoch`, reserve-aware
  async hook grants, adaptive re-arming, and executable instantiation behind the
  authority gate so zero-budget Cells execute no guest code and only total
  one-shot exhaustion is terminal; `0.2.0` revised the accounting and threshold
  wording.
- Cancellation and shutdown settle Cell-owned work safely: pending Kubo reads
  and directory listings cancel and release permits after local request
  disposal; accepted writes settle before private staging files are removed, and
  the root is checked again before publishing a completed file (#906);
  overlapping native filesystem submissions reject while the producer remains
  occupied until completion (#841); ordinary service shutdown waits for driver
  drain and reaper join while emergency shutdown returns the filesystem owner
  for later drain (#842); and executor scheduler counts release on completion or
  discarded admission (#836). Sibling Cells and Host prewarm can finish their
  own listings for the same CID (#785).
- Report the Host Cargo package version in `ww --version`.
- Authenticate the installed Host and restore the exact retained Host after an
  updater exits between executable rename and directory sync. Inconsistent
  `Replacing` evidence leaves the journal pending. Recover a pre-stop Host
  upgrade journal after systemd restarts the authenticated Host under a new PID,
  keeping the journal pending if readiness verification fails. Recovery
  preserves the original executable UID, GID and mode, including nondefault
  groups and owner-only access (#739).
- Align shell installer status messages, let Kubo alone render transfer
  progress, and accept valid explicit release CIDs with Debian 12's default
  `mawk`.

### Security

- Update the Cell engine to Wasmtime 48.0.11 LTS with its component, compiler,
  filesystem and fuel-accounting fixes. Recompile cached guest code on upgrade.
  Check the locked Wasmtime fork and compiler sources against reviewed upstream
  advisory evidence in pull request CI and release admission.
- Add opt-in work limits to release package admission. Cached blocks count
  toward logical traversal, and each artifact path retains its integrity checks.
- Verify explicit guest `/ipfs/<cid>` file reads and named UnixFS traversal
  before cache publication or descriptor issuance. Failed verification leaves no
  staged file and a later valid read can retry. Stage guest CID reads without
  creating persistent Kubo pins; file size counts toward the Host cache budget,
  and deployment pins survive cache eviction.
- Preserve privileged IPNS publisher history across Host restarts. Namespace and
  CLI mounts reject stale sequences and conflicting values at the same sequence.
  Publishers can restore earlier content with a higher signed sequence.
- Apply outbound HTTP grants to the actual connection address on the initial
  request and each redirect. Repeat `--http-dial` for DNS names, IP literals,
  CIDR ranges, or wildcards; each grant accepts an optional port. Wildcards
  exclude Host-local, link-local, and private addresses, while exact DNS names
  can resolve to internal services. HTTPS retains the URL hostname. Derive the
  outbound HTTP request authority from the grant-checked URL on the initial
  request and each redirect; the Host ignores guest `Host` headers.
- Direct node-key creation to `ww keygen --output ~/.ww/identity`. On Unix,
  reject key files with group or other permissions and explain how to repair the
  mode.
- Keep live Vat connections charged across Host listener replacement. An
  authenticated connection holds its slot through RPC teardown.
- Authenticate named boot layers against the configured IPNS key and signed
  expiry before selecting privileged image content. Host-owned `ww` namespaces
  select their configured immutable publication target.
- Limit concurrent login proofs to two per Terminal and 64 per process. Excess
  logins return `overloaded` before the Terminal calls the signer.
- Check the Vat registration epoch before handing a bootstrap capability to a
  new connection. A Terminal from a retired registration rejects new logins.
- Pin release workflow actions and cross-build inputs. Verify the Cap’n Proto
  source archive before extracting it on native and cross-build paths.
- Verify UnixFS blocks before returning image directory entries or file bytes to
  a Cell. Disk-cached listings undergo the same verification as live listings.
- Bound Kubo downloads during installation and runtime reads. Check each chunk
  against its byte limit and stop transfers that stall or exceed their deadline.
- Require an expected chain ID for Atom deployments. The Host authenticates
  remote RPC with HTTPS and reads `Atom.head()` at the trusted node's finalized
  block hash. RPC authentication or state-check errors preserve the last
  accepted deployment.
- Bind raw outbound negotiations and established `ByteStream` pumps to the
  invoking Cell. Cell cleanup withdraws queued opens, waits for claimed
  negotiations, and joins both pumps even when another holder retains the stream
  (#904).
- Require a `NewUpgradeCandidate` in `UpgradeRequest`. Candidate selection
  rereads the independent keyring. Rollback verifies the exact retained
  generation (#839).
- Update workspace dependencies affected by RustSec advisories, including Quinn,
  rustls, and zstd. Remove two obsolete `hickory-proto` audit exceptions.
- Limit WAGI ingress to 64 concurrent requests and 64 MiB of admitted request
  body capacity. Stream each body to Cell stdin while draining stdout. Start the
  30-second deadline at admission and retain disconnected child slots through
  confirmed cleanup.
- Ignore guest-provided `X-Wetware-Cell` response headers case-insensitively.
  WAGI responses emit one Host-derived Executor CID and retain unrelated
  repeated headers.

## [0.1.1] - 2026-11-22

_The first tagged release (R1). It consolidates the untagged April 2026 development
checkpoints (`0.0.1.0` through `0.1.2` in the pinned original; not verified
intermediate public releases) and later pre-tag work. Entries from that line
are kept for history; later Changed and Removed entries record features
removed or replaced before the `v0.1.1` tag._

### Added

- Early development added IPFS-first distribution and publishing:
  `scripts/install.sh` fetched binaries from `/ipns/releases.wetware.run` with
  gateway fallback into `~/.ww/`, with DNSLink at `releases.wetware.run`. CI
  `publish-ipfs` assembled the repository working tree as an IPFS release
  artifact with binaries by OS/arch and a container tar, pinned it through a
  Kubernetes Kubo pod over an SSH proxy, and published IPNS. Release trees
  carried four-platform binaries, multi-arch container images (`linux/amd64` and
  `linux/arm64`) pushed to `ghcr.io/wetware/ww` after switching from the private
  registry, and Cosign keyless signing via GitHub OIDC.
- Early development added the `ww perform` lifecycle. `ww perform install`
  bootstrapped `~/.ww` (directories, identity at `~/.ww/identity` after moving
  from `~/.ww/etc/identity`, IPNS keys, namespace bootstrap CID in
  `~/.ww/etc/ns/ww`, daemon, default `50-shell.glia` init script, and MCP
  wiring), checked Kubo availability, auto-started launchd/systemd, and became
  the single `curl | sh` path; it symlinked the binary to `~/.ww/bin/ww` and
  delegated to `perform_update` when `~/.ww` already existed.
  `ww perform update` idempotently refreshed WASM images (comparing BLAKE3 CIDs
  instead of checking file existence), daemon config, service file, and MCP
  wiring without touching identity or directory layout; `ww perform upgrade`
  compared its version with `Cargo.toml` on IPNS, fetched the platform binary,
  verified its BLAKE3 checksum, replaced it atomically, then ran
  `perform_update` automatically. `ww perform uninstall` and
  `scripts/uninstall.sh` removed parts, and the default `50-shell.glia` init
  script was later removed with the shell init.d surface. These early `perform`
  lifecycles were later replaced by `ww install`, `ww image update`,
  `ww upgrade`, and `ww uninstall` (see below).
- Early development added `ww oci import` to pull container images from IPFS
  into Docker/podman with `--cid` and `--stdout`; it later refused
  unauthenticated archives (see Security).
- Early development added `ww shell` for remote Glia evaluation over Cap'n Proto
  RPC through the `std/shell/` WASM cell (`Shell.eval()`), with a rustyline
  REPL, 30 s eval timeout, prelude macros, host/routing/ipfs handlers, and Kubo
  LAN DHT auto-discovery. The shell surface and its MCP mode were later removed
  before `v0.1.1` (see Removed).
- Add `ww run --ipfs-url` (environment `IPFS_API`) to configure the IPFS HTTP
  API endpoint, defaulting to `http://localhost:5001`.
- Add the NAT traversal stack: AutoNAT v1/v2 detects public reachability and
  promotes WAN Kad to server mode; relay reservations come from Amino DHT peers
  (at most two concurrent reservations with lifecycle tracking); DCUtR upgrades
  relayed connections to direct via hole-punching; and QUIC runs alongside TCP
  with IPv6 dual-stack. `NatReachability` is exposed through `NetworkState`; WAN
  Kad re-bootstraps every five minutes, and `ClientSwarm` gains relay and QUIC
  transports for dialing NATted nodes. Measured hole-punch success in the source
  was roughly 80–90% for QUIC versus 30–40% for TCP only.
- Add `routing.resolve` to resolve IPNS names to `/ipfs/` paths through Kubo,
  available as `(perform routing :resolve "/ipns/...")` in Glia and
  `(resolve ...)` in the `ww/ipfs` standard library.
- Add namespace resolution: the `ww` standard library ships as an IPFS UnixFS
  tree under an IPNS name; namespaces configured in `etc/ns/` resolve and mount
  as FHS layers on boot, with `HostPathLoader` fallback for local development.
  `ww ns` provides `list`, `add`, `remove`, and `resolve`; `make publish-std`
  publishes the namespace tree and embeds its CID.
- Add the Glia standard library (`std/lib/ww/`) with seven Clojure-aligned
  modules (`core`, `string`, `coll`, `test`, `json`, `ipfs`, `evm`) imported via
  `(perform import "ww/core")`; `(def m (perform import "path"))` loads and
  caches modules as a capability-gated effect.
- Add `EmbeddedLoader` to embed WASM images in the binary via
  `include_bytes!()`, with `ChainLoader` priority HostPath > Embedded > IPFS so
  local files override embedded images for hot-patching; release builds fail
  clearly when WASM files are missing.
- Early development added MCP integration: `ww run --mcp` served the `std/mcp/`
  cell, dynamic per-capability tools came from the membrane graft with
  per-action schemas, input escaping (`glia_escape`) and action allowlists
  prevented generic access to unknown capabilities, and responses carried a
  `[CID: ...]` bytecode hash passed as `WW_CELL_CID`. MCP wiring used
  `current_exe()`, handled idempotent `claude mcp add/remove` exit codes, and
  used async stdin via `StreamReader` and `PollSet`; daemon layers excluded the
  MCP cell after its `bin/main.wasm` clobbered the kernel entry point. The MCP
  surface was later removed before `v0.1.1` (see Removed).
- Fuel scheduling: `FuelPolicy` lets `Executor.spawn()` choose scheduled or
  one-shot allocation, and `FuelEstimator::new_oneshot()` traps at a fixed
  budget. The ratio-based EWMA `FuelEstimator` tracks consumed/budget ratio and
  sizes budgets inversely, so I/O-bound cells receive large budgets and
  compute-heavy cells small ones; epoch refueling through
  `epoch_deadline_callback` runs every 10 ms with a shared `Arc<Engine>` and an
  epoch tick task on executor worker zero. Fuel budget is the scheduling quantum
  (larger budget means higher effective priority); the epoch callback updates
  EWMA only for cells with zero host calls that epoch, avoiding false
  observations for I/O cells straddling epoch boundaries. The scheduler was
  later replaced in `0.2.0` (see that release).
- Add the `Runtime` capability with system-wide BLAKE3-keyed WASM compilation
  caching, `--runtime-cache-policy` (`shared`/`isolated`, default `shared`,
  environment `WW_RUNTIME_CACHE_POLICY`), per-request arguments and environment
  in `Executor.spawn(args, env)`, and CGI environment variables for WAGI cells.
  `Runtime.load(wasm)` is the capability attenuation boundary returning a scoped
  `Executor`; Cap'n Proto pipelining resolves `load()` → `spawn()` in one
  round-trip.
- Add the lazy virtual filesystem `CidTree`, resolving guest paths through IPFS
  directory DAGs on demand with a three-tier directory listing cache (in-memory
  LRU → staging disk → IPFS daemon), `resolve_mounts_virtual()` producing a
  merged root CID without materializing files, and an atomic `ArcSwap` root swap
  for epoch updates.
- Glia value semantics: `Val::Map` uses a persistent CHAMP trie (`im::HashMap`)
  through `ValMap` with O(1) clone, O(log N) insert, and O(1) lookup for maps
  with 32+ entries (77–92% improvement); function and macro equality uses
  `Rc::ptr_eq` identity; and `Val` implements `Hash` and `Eq` for map keys and
  set elements.
- Add `AtomicBloom`, a lock-free bloom filter for the ARC cache (100K capacity,
  0.001% false-positive rate, about 244 KiB), with
  `PinsetCache::probably_cached()` for lock-free presence checks and Prometheus
  ARC hit/miss/eviction counters.
- Glia cell values (`Val::Cell`) bundle WASM, schema, and captured capabilities;
  the `cell` builtin scans the environment for `Val::Cap` bindings, `with` block
  grants flow through `extras`, and scripts receive
  `(perform host :new-http-client)`, `(perform host :listen <cell>)`, and the
  domain-scoped `HttpClient.post()`. Dual-transport registration lets one binary
  serve both vat RPC and HTTP/WAGI from one init.d script; the oracle example
  gained a stateless per-request JSON endpoint.
- Add the price oracle demo with capability-scoped `HttpClient`, `WagiService`
  on a dedicated OS thread with channel-based CGI dispatch, persistent
  `VatListener.serve()` export, `HttpListener` route registration,
  `--http-listen`, and a dual-mode oracle guest using a Blocknative gas price
  feed (#171).
- Add the early fuel-auction and Mindshare examples: a `ComputeProvider` vat
  cell with RFQ protocol, `(perform auction :compare)` price comparison, an
  `/auction` JSON endpoint, and a symmetric p2p context-sharing schema
  (`examples/mindshare/`). The incomplete `auction` and `mindshare` examples
  were later removed (see Removed).
- Add `Identity.verify()` for Ed25519 signature verification on the membrane,
  symmetric with signing.
- Add `ww init <name>` for typed cell guest projects and `ww build` to place
  artifacts (`wasm` and schema) in `bin/`; init.d scripts made all seven
  examples bootable.
- Add `PollSet` to multiplex extra WASI pollables (stdin and listeners)
  alongside RPC in the guest poll loop, `system::run_with(poll_set, f)` for
  concurrent async I/O, and `PollLoopExit` with a cycle counter for diagnosing
  RPC drops; see [doc/guest-runtime.md](doc/guest-runtime.md).
- Add the thread-per-subsystem runtime inspired by Cloudflare Pingora (#302):
  libp2p swarm, epoch pipeline, and WASM executor each run on their own OS
  thread with a single-threaded Tokio runtime under a `Service` trait and `Host`
  supervisor, with `--executor-threads` (0 auto-detects CPU cores), an M:N
  `ExecutorPool`, panic detection, and a bounded spawn channel of depth 64.
  Prerequisite spikes validated cooperative fuel yields, coexisting Cap'n Proto
  RPC systems, and off-thread WASM compilation (267× speedup via
  serialize/deserialize) (#306, refs #302).
- Add the `Process.kill()` RPC to terminate cells through a watch channel with
  exit code 137 (SIGKILL convention) (#305).
- Add the WAGI adapter and guest crate (#304): `WagiAdapter` with
  `build_cgi_env()` and `parse_cgi_response()`, the zero-dependency `wagi-guest`
  helper library, and a counter example reduced from 305 lines of FastCGI to 32
  lines.
- `ww doctor` checks install state (identity, daemon, Claude Code MCP),
  namespace configuration, Kubo reachability, and toolchain health (rustc,
  cargo, `wasm32-wasip2`, optional Kubo and Ollama).
- Add graceful epoch shutdown with a configurable drain delay before epoch
  broadcast (default 1 s via `--epoch-drain-secs`) using a SIGTERM/SIGKILL model
  for in-flight operations.
- Add the early Stem abstraction: `crates/stem/` introduced the `StemSource`
  async trait with `AtomSource` (on-chain) and `IpnsSource` (off-chain IPNS
  polling emitting `Provenance::Timestamp`), a backend-agnostic `StemEvent`,
  `HttpClient.name_resolve()`/`name_publish()`, and source-agnostic
  `handle_epoch_advance()`. The host-owned deployment lifecycle later superseded
  this abstraction (see Changed).
- Add the `std/status/` WAGI cell (#430) serving `GET /status` JSON with
  `status`, `version`, `peer_id`, `listen_addrs`, and `peer_count`; host fields
  degrade to `null` when the `host` capability is withheld. It ships through
  `05-status.glia`, `DaemonConfig.http_listen` defaults to `127.0.0.1:2080`,
  post-install points to `http://localhost:2080/status`, `scripts/install.sh`
  polls `http://127.0.0.1:2080/status` for about 10 s, `bin/status.wasm` is
  embedded, and the cell is included in `make std`, CI, and release artifacts.
  Init.d `with`-block attenuation was wired by #429.
- `HttpListener.listen` accepts `caps :List(Export)` so WAGI cells can receive
  named capabilities from init.d `with` blocks like `VatListener` cells; empty
  caps remains the default.
- Structured Glia errors and effect-based exceptions (#389): the `glia::error`
  module provides typed constructors and canonical `Val::Map` keys
  (`:glia.error/type`, `:glia.error/message`, `:glia.error/hint`), a typed
  `GliaError` enum with `From<GliaError> for Val`, and `ex-info` stamping the
  canonical schema while preserving `:type` and `:message`; MCP serializes
  structured errors with `structuredContent`. Errors become an effect with
  target `:glia.exception`: `(throw err)` desugars to
  `(perform :glia.exception err)`, `try`/`catch` dispatches on
  `:glia.error/type` with wildcard fallthrough/rethrow, unhandled throws escape
  as `Err(Val::Effect{ effect_type: "glia.exception", data: <err> })` and unwrap
  via `glia::error::unwrap_thrown`, and `map?` was added.
- Add Glia introspection builtins `(schema cap)`, `(doc cap)`, and `(help cap)`;
  the kernel binds `import` as a first-class capability and resolves runtime
  metadata from `defcap`/attenuated capability values before the core schema
  registry.
- AutoNAT v2 probe observability (#512): ring-buffered `nat_probe_events` in
  runtime `NetworkState` (tested address, probing server peer ID, result,
  timestamp) exposed at admin `GET /host/nat`.
- Add the routing capability write-path v1 mutation surface: `mkdir`,
  `writeFile`, and `remove` take a base CID and return a new root CID, plus
  `publish` for IPNS updates with optional compare-and-set `expectedCurrent`
  conflict checks.
- Add `examples/snap-hello-rs/`, a Farcaster Snap POC over WAGI with snap
  content negotiation and required headers, later extended with a Snap v1.5
  interactive "Ping me" button and per-click timestamp.
- Add child-authority lifecycle and substrate scenarios: trusted PID0 services
  re-graft and rerun init after structured epoch staleness; epoch-owned HTTP
  route leases clean up by identity while readiness reflects only the current
  PID0 generation commit. Real-WASM scenarios cover explicit, attenuated,
  descendant, and late-delegated grants without changing the immutable birth
  record; byte-loaded children receive a private empty read-only root and
  writable per-child `/tmp`, optional host-wired known-CID reads expose no CAS
  control capability, and cancellation rolls back only owned pin/cache state.
- Add Chess authority proofs: `cargo run -p chess --example authority_proof`
  runs a two-host libp2p demonstration with a fixed 30-line transcript ending in
  `PASS` and staged failure diagnostics. A synchronized direct-dial test proves
  pre-auth deadlines, connection-budget release, unknown-login denial, one
  principal per stream, Reader/Player method differentiation over one shared
  `ChessEngine`, epoch expiry, wrong-protocol rejection, and application-owned
  timeouts. `ChessAuthorization` maps verified Terminal signing keys to typed
  Reader or Player profiles, with per-login membranes guarded by the current
  epoch and targeted revocation; in-process proofs cover unknown-key denial,
  Reader observation without move, Player move, shared-state observation,
  targeted Reader revocation leaving Player operational, and epoch expiry.
- Add the runtime health, readiness, and provenance contract. Early development
  added an admin HTTP server exposing `GET /host/id` and `GET /host/addrs`,
  renamed `MetricsService` to `AdminService`, and added `--metrics-addr`; the
  localhost admin plane now starts before Kubo-backed mount resolution, binds
  `127.0.0.1:2026` by default (`--with-http-admin`, or `off` to disable), and
  exposes `GET /healthz`, `GET /readyz`, and `GET /version` (source revision,
  optional OCI digest, embedded kernel/shell BLAKE3 hashes, cache/degraded
  state). `ww healthcheck` provides distroless-safe liveness, readiness, and
  revision checks; serving and admin ports are pre-bound, unexpected
  supervised-service exits fail the process, and `scripts/deploy_verify.sh`
  checks Kubernetes `pod.status.imageID` and the binary source revision.
- Add cache-health assertions: `ww healthcheck --require-cache-enabled` fails
  unless `/version` reports Wasmtime's compilation cache enabled with a
  successful in-process load or store; `--require-cache-warm` additionally
  requires a cache load to prove reuse across processes, useful after container
  restart to detect an ephemeral or lost cache volume. These checks do not claim
  to detect every later filesystem failure without another compilation attempt.
- Add effect tracing and the capability test harness: `GLIA_TRACE_EFFECTS=1`
  traces the perform lifecycle to stderr, and `ww/test` gains `stub-handler`
  (canned replies scoped through `with-effect-handler`; unstubbed methods fail
  closed) and `recorder` (records `(:method args...)` payloads into an atom
  before delegating).
- Add the `ww/policy` standard-library module with interposition handlers:
  `audit` logs and delegates; `mock` returns canned replies and fails closed on
  unstubbed methods; `budget` permits at most n delegated calls then returns
  structured denial; `attenuate-handler` is sugar over `(attenuate ...)`; and
  `retry` delegates and re-attempts on throw up to n times, enabled by the
  closure macro-capture fix. It adds `(perform* target payload)` for
  arity-independent generic delegation and Clojure-style atoms
  (`atom`/`deref`/`reset!`) as identity-compared evaluator-local mutable cells,
  because a pinned-semantics test shows `def` inside a closure cannot provide
  cross-invocation state.
- Add the `wetware-membrane` crate for hook-level capability attenuation on
  Cap'n Proto `ClientHook`: calls filter by `(interfaceId, ordinal)` at the
  hook, capabilities in results and promise pipelines are recursively rewrapped,
  denials carry a stable marker and denied method key, `Policy` uses `Allowlist`
  and `GuardedPolicy` with `RevocationGuard`, and a fixed-window rate-limit
  example shows stateful composition. Production recursion preserves capability
  identity across round-trips with a `get_brand` sentinel and `get_ptr`-keyed
  registry, folds static allowlists by intersection, reports mid-answer copy
  failures through an explicit flush outcome, and `benches/membrane.rs` measures
  sub-microsecond constant per-hop overhead (ping +~357 ns, cap-returning child
  +~437 ns).
- Separate software and daemon CLI lifecycles (#740): use `ww install`,
  `ww image update`, `ww upgrade`, and `ww uninstall`; `perform` has no aliases.
  Installation creates Host, FHS, and identity without a daemon or publication;
  FHS updates retain complete recovery generations and never restart the Host;
  daemon registration uses shared `run` options and starts disabled; removal
  stops or disables the service and saves its definition; software removal
  preserves user state. Signed shell bootstrap uses `--release`; `--recover`
  authenticates an exact recorded Host generation and enters the native recovery
  owner. The shell uninstaller delegates to `ww` without a separate Python
  dependency or data-purge path. Native replacement, automatic channel
  freshness, and production activation retain their integration gates.
- Add authenticated release descriptors and the package library (#738): public
  `ww-release` binds canonical descriptors to Ed25519 manifests, preserves
  actual producer provenance, verifies Host/FHS bytes and compatibility, and
  maintains consumer freshness floors. Its `package` feature supplies
  `ww-release-package` for offline construction, bounded CAR transfer, and
  verification; CAR transfer preserves release CIDs and shares the existing
  UnixFS builder and graph checks; existing `ww::release` paths reexport the
  same protocol types. Official publication, the sole durable Owner/journal, and
  protected signing move to private `wetware/infra`. Public CI builds and
  validates artifacts; `make publish` refuses; production publication remains
  held. A durable release foundation (#737) adds a bounded immutable host IPLD
  Map using canonical DAG-CBOR and explicit blockstore persistence; a separate
  release owner journals staged retention and publication intent, serializes
  attempts, reconciles uncertain acknowledgements, and refuses destructive pin
  cleanup; no production publisher is enabled.
- Add authenticated IPNS release selection (#742): explicit `ww upgrade`
  resolves a configured release IPNS identity through signed-proof and
  persistent freshness validation while preserving historical immutable-CID
  selection. Genuine signed R1/R2 end-to-end acceptance remained pending;
  signing, publication, and production activation remained held.
- Add recoverable native Host upgrades (#739): authenticate native replacement,
  stage and verify exact executable bytes, retain bounded rollback, journal
  replacement and recovery, support explicit authenticated recovery after
  updater interruption, share an exclusive lock across installation and
  service-file mutations, and preserve installation ownership. Operators own
  unattended supervision; production acceptance and publication remain
  separately gated.
- Add the release qualification foundation (#739) and rehearsal (#742): verify
  diagnostic build receipts, source identity, and package equivalence; guard
  committed artifacts over 1 MiB; verify original five-platform producer
  receipts, reconstruct signed releases, exercise bounded CAR transfer and
  rejection controls, and run a separate consumer rehearsal for authenticated
  installation and FHS update with isolated Kubo state. Historical A/B binaries,
  fixed producer policy, and custody CI were removed. Capture and reauthenticate
  signed release proofs, retain immutable configuration and mount inputs, and
  verify executable custody and epoch-fenced readiness; live native
  qualification, native service upgrades, and production publication retain
  their acceptance gates.
- Add static image checking (#736): `ww image check` shares boot's mount
  resolution, filesystem composition, kernel selection, and production P3
  validation without executing guest code or starting deployment services. Human
  and JSON output distinguish the effective root, kernel file, and runtime
  identities; checks support installed baselines, local and immutable mounts,
  and one-time configured heads. Kubo imports and pins can remain after a check
  because CID-based pins do not establish exclusive ownership; shared kernel
  validation checks the command export's async signature before instantiation,
  and a passing check does not establish runtime readiness.
- Add runtime, fuel, and executor metrics: `/metrics` reports each worker's
  lifecycle, confirmed progress age, and five-second stall threshold with a 250
  ms LocalSet heartbeat distinguishing blocked workers from P3 I/O or
  cooperative fuel suspension (#390); completed Wasmtime compilation and
  instantiation outcomes and durations with fixed labels and buckets (#777,
  #753); successful fuel grants, one-shot epoch suspensions, and terminal
  exhaustion through `ww_fuel_decisions_total{policy,decision}` (#752); and
  `ExecutorPool` occupied slots, spawn outcomes, completion, cancellation, and
  panic counts (#752). Counters persist across teardown; provisional decisions
  and failed fuel installations do not increment counters, and dropped pending
  instantiations remain unobserved.
- Add owner-local filesystem diagnostics and incident investigation:
  `FsCompletion` exposes bounded root admission, retained-work counts, cleanup
  phases, and recorded-failure presence, and launcher trace logs sample this
  state after guest exit (#779, #756); native P3 directory-build diagnostics
  distinguish dropped waiters, running or completed builds, retained transaction
  receipts, and cleanup phases with eight records per root (#780, #753); reads
  report contention or unavailable state explicitly, guest cancellation does not
  imply native work or cleanup completed, and omitted observations remain
  explicit. Opt-in sampled OTLP/HTTP export reuses the operational redaction
  policy, supplies exact log-to-trace IDs, bounds retained records, queues,
  requests, and shutdown, reports telemetry loss through fixed-label metrics,
  and pairs a pinned local Grafana stack with a real P3 instantiation-timeout
  workload (#755).
- Add structured Host logs and operational event contracts (#751, #778): early
  logging lowered the PID0 default to `Warn` and selected `warn` on a TTY versus
  `info` otherwise; Host diagnostics now use stderr, with compact colored logs
  on interactive stderr and JSON Lines with typed fields and current-span
  context when redirected. `WW_LOG_FORMAT=auto|compact|json` overrides format
  selection, nonempty `NO_COLOR` disables color, and existing `RUST_LOG`
  directives remain supported. JSON and compact logs share stable event codes,
  typed numeric correlation, bounded error source chains, and a default
  redaction policy for free text; successful Cell and route diagnostics use
  TRACE, existing PID0 codes retain their values, and unconverted messages
  retain source locations and safe typed fields. Representative native P3 Cell
  probes measure log volume and logging cost under the installed subscriber.
- Add shared kernel preparation and generation identity (#735 Landing 1): verify
  immutable kernel-file selection against an explicit FHS root and share native
  P3 static kernel validation. Kernel identity binds to the active generation;
  PID0 compilation admits at most one physically outstanding compilation per
  Deployment and retains only the latest pending target, with immediate logical
  cancellation while superseded native work continues to hold admission until
  physical completion. Native completion and shutdown latency have no hard upper
  bound.
- Add canonical FHS packaging and installation (#735 Landing 2): packages
  include canonical kernel and status components; fresh installation validates
  payloads, preserves private state, and carries the selected Kubo API endpoint
  into generated services; container and release packaging use the same FHS; and
  CI gates publication on package, installation, and boot checks.
- Composer v1 supports immutable targeted file and directory composition (#734
  Landing A) and merges immutable UnixFS/DAG-PB structures directly: ordered
  operations preserve strict ancestor metadata and produce deterministic root
  CIDs; unchanged CIDs are reused and only changed directories encoded; Kubo
  imports and recursively pins generated blocks; ordinary directories are
  supported, HAMT shards rejected, and the temporary MFS workspace machinery
  removed. Standalone source inspection verifies cumulative sizes, and typed
  errors report deterministic composition failures.
- Add local mount capture and verified Kubo publication (#734 Landing B) and CLI
  targeted mounts with immutable Stem replay (#734 Landing C): bounded
  descriptor-relative capture avoids following symlinks, publishes immutable
  UnixFS snapshots through Kubo with strict import and DAG/manifest
  verification, and requires explicit retained-root acknowledgements before
  frozen-source delivery. `ww run` accepts ordered `source[:/guest/target]`
  operations including local files and directories, captures local sources once,
  verifies and retains immutable CIDs, and replays operations over each Stem
  head; CLI overlays keep highest precedence, and retention failures abort
  startup and report residual pins.

### Changed

- **Breaking:** Early development changed `ww shell` transport and discovery
  several times: the address became positional with `/dnsaddr/` support;
  transport moved from libp2p to a UDS-only admin gate with socket-scan
  discovery, then back to libp2p with Terminal authentication; evaluation moved
  into the CLI with local Glia evaluation (#506), and `--mcp` became
  process-local (#508); local discovery moved from Kubo LAN DHT to lockfiles, to
  UDS socket scan, to mDNS (restored after a temporary disable gate) with
  interactive selection and `--select`, then to a runtime-state host file
  (`$WW_HOST_STATE_PATH`, else a runtime-directory fallback). Interactive
  selection was tracked in #479, and the UDS client used the `vat_dial`
  handshake fix from #451 for #450. The shell surface was later removed before
  `v0.1.1` (see Removed).
- **Breaking:** Outbound HTTP access for cells requires an explicit
  `--http-dial` flag; without it there is no `http-client` capability. It
  supports exact hosts, subdomain globs (`*.example.com`), and `*` for
  unrestricted access.
- **Breaking:** Early development replaced `Epoch.adopted_block` with
  `Epoch.provenance: Provenance` enum variants `Block(u64)` for on-chain and
  `Timestamp(u64)` for off-chain, with union-based Cap'n Proto schema. The
  host-owned deployment lifecycle later removed backend provenance from
  `authority::Epoch` (see below).
- **Breaking:** `Signer.sign()` now takes `(nonce, epochSeq)` instead of
  `(nonce)`, so old clients fail authentication; `SigningDomain` payload type
  was renamed from `/{domain}/nonce` to `/{domain}/challenge`, and
  `TerminalServer` requires `epoch_rx` at construction.
- **Breaking:** The kernel crate moved from `crates/kernel/` to `std/kernel/` as
  a standalone workspace-excluded crate.
- **Breaking:** The kernel `Executor` API was split: membrane graft returns
  `runtime :Runtime` instead of `executor :Executor`; `Runtime.load(wasm)`
  returns a scoped `Executor`; the old `Executor` interface (`runBytes`, `echo`,
  `bind`), `BoundExecutor`, `Host.executor`, and `(perform executor :echo ...)`
  were removed. Listeners take `Executor`, kernel `:run`/`:listen` use
  `runtime.load()` → `executor.spawn()`, and one `RuntimeImpl` runs per worker
  thread.
- **Breaking:** Early development removed the phantom `ipfs` capability from the
  membrane graft and kernel. Kernel boot and `(perform ipfs :cat/:ls)` moved to
  the WASI virtual filesystem; `(perform ipfs :add)` initially returned an error
  before an `ipfs :add <bytes>` handler returning a CID was added;
  `EpochGuardedIpfsClient` and `EpochGuardedUnixFS` were removed.
- **Breaking:** Cell guests dispatch on subcommands instead of environment
  variables: no arguments enters cell mode, `serve` and `consume` select
  application roles; `WW_CELL=1` was removed and `WW_CELL_MODE` is informational
  only; init.d scripts only register cells, and services start from the Glia
  shell.
- **Breaking:** Kernel reads schemas from explicit RPC parameters instead of
  WASM custom sections; the `schema-inject` binary and `inject` feature, WASM
  custom-section extraction, and about 900 lines of custom-section
  infrastructure and tests were removed; example Makefiles dropped the
  schema-inject step.
- **Breaking:** The `lightweight` flag and `new_lightweight()` were removed
  (superseding the earlier lightweight spawn path from #305); every cell type
  now receives membrane RPC and WIT data streams, uses one spawn path, and is
  differentiated by stdin/stdout semantics.
- **Breaking:** Early fuel scheduling reversed: the binary AIMD scheduler
  (`FuelScheduler`, initially introduced in #303 and tuned to decrease
  `budget * 3/4` instead of `consumed * 3/4`) was replaced by the ratio-based
  EWMA `FuelEstimator` (see
  [doc/designs/fuel-scheduling.md](doc/designs/fuel-scheduling.md)); AIMD
  constants and binary 50% threshold classification were removed, and fuel
  budget became the scheduling quantum. The EWMA scheduler was later replaced in
  `0.2.0`.
- Vat cells use stdin as a shutdown signal: closing stdin tells the cell to
  drain gracefully, and `handle_vat_connection` closes stdin on all exit paths
  to prevent orphaned processes.
- Vat transport publishes existing capabilities by service name: replaced
  schema-CID vat listener publication with `VatListener.serve(cap, protocol)`
  and `VatClient.dial(peer, protocol) -> Capability`; Glia spawns cells
  explicitly, imports `Process.bootstrap`, and serves the returned capability,
  while schema CIDs remain metadata.
- Raise `MAX_WASM_BYTES` in the runtime load path from 2 MiB to 8 MiB so
  practical guest binaries load while retaining a global upper bound for
  untrusted code.
- `CompilationService` uses a dedicated worker pool (`WW_COMPILE_WORKERS`,
  default derived from CPU count) keyed by `(wasm_blake3, engine identity)` with
  in-flight duplicate coalescing; `ProcBuilder::with_component(...)` supports
  precompiled components and daemon startup spawns the service.
- **Breaking:** Adopt Wasmtime-managed persistent compilation caching: `ww`
  delegates component-cache format, compatibility, and cleanup to Wasmtime;
  `WW_CWASM_DIR` selects an optional host-local cache directory and
  `WW_CWASM_CACHE_MAX_BYTES` sets its soft cleanup threshold (default 320 MiB).
  Invalid or unwritable cache configuration logs a warning and compiles uncached
  instead of blocking boot. Remove `ww compile`, custom `.cwasm`
  serialization/deserialization, and CI-produced native artifacts from the
  image; the local metrics endpoint reports cache state, successful loads and
  stores, and component compilation counts.
- **Breaking:** Split Cap'n Proto schema boundaries (#509): move signer,
  identity, Terminal, membrane, and Export types out of `stem.capnp` into
  dedicated `auth.capnp` and `membrane.capnp` files, rewire `system.capnp`
  exports, update build and codegen wiring across host, standard library, and
  examples, and pin key type IDs and schema CIDs in tests to guard
  wire/introspection compatibility during migration.
- Glia capability authority matches per-instance `cap_id` rather than
  `schema_cid`; `defcap` creates Glia-native capability servers with
  introspectable descriptors; `attenuate` enforces method allowlists with
  nested-intersection semantics; and `isolate` accepts flat `:env` imports in a
  fresh restricted context. Closure and macro imports reject authority-bearing
  captures, and the schema CID snapshot and documentation were corrected.
- **Breaking:** Glia capability `ipfs` was renamed to `fs`; `make_ipfs_handler`
  became `make_fs_handler` with `:read`, `:read-str`, `:ls`, `:stat`, and
  `:exists?`; `ww/fs` and `ww/routing` modules were added; `ww/ipfs` was
  removed; and the later pure-veneer `std/lib/ww/fs.glia` and
  `std/lib/ww/routing.glia` modules (plus `ipfs-path`/`ipns-path`/`cid?`) were
  removed. Existing init.d scripts importing `ww/ipfs` must switch to `ww/fs`;
  the rename followed the WASI VFS cutover (#415, #416) and structured errors
  (#419).
- `ww daemon install` renders launchd/systemd service definitions directly from
  flags, environment, and defaults without `~/.ww/config.glia`; launchd
  `SoftResourceLimits/NumberOfFiles` is 4096 instead of the default 256.
- **Breaking:** `ww run` requires a persistent identity by default: lookup is
  `~/.ww/identity` (or `--identity`); a missing or nonexistent identity fails
  startup with remediation; `--insecure-ephemeral` restores the previous
  ephemeral behavior.
- Cargo workspace split (#444) moved execution, IPFS, and RPC into
  `crates/cell`, `crates/ipfs`, and `crates/rpc`; editing `cli/main.rs` rebuilt
  in about 10 s instead of 30 s or more by avoiding `cranelift-codegen`,
  `wasmtime`, and `wasmtime-wasi` translation-unit invalidation. Follow-up fixes
  expanded the default tracing filter after #448 and corrected `std/system`'s
  `wit_bindgen!` path (#445).
- **Breaking:** The IPFS release tree follows Unix FHS conventions: artifacts
  live under `bin/`, `lib/ww/`, `lib/init.d/`, `include/schema/`, and
  `share/schema/`, with per-example `examples/<name>/{etc/init.d,bin}/`
  subtrees. Users on old binaries must reinstall (the early migration was
  `ww perform uninstall -y` followed by the install script; the later lifecycle
  uses `ww uninstall`). `perform_upgrade` reads a release-tree `VERSION`
  (distinct from the removed repository `VERSION` file); host binaries moved to
  `bin/ww/{os}/{arch}/ww`; `perform_update` publishes flat `bin/*.wasm` to IPNS
  with embedded loading; and the daemon mounts `~/.ww/` as one root layer.
- The CI pipeline split into independent std and host lanes. Deploy uses a
  prebuilt musl binary and WASM artifacts (about 30 s) instead of a full Docker
  multi-stage build (about 10 min).
- **Breaking:** `ww run` and `ww daemon install` replace `--port` with
  repeatable `--listen <multiaddr>` or `WW_LISTEN=addr1,addr2`; daemon
  configuration `:port 2025` becomes `:listen [...]`, and old configurations
  error with a hint to rerun `ww daemon install`. The default remains TCP and
  QUIC on IPv4 and IPv6 port 2025; every requested listen address now hard-fails
  startup on bind errors instead of downgrading IPv6 or QUIC failures.
- **Breaking:** Rename the public `ww-release` library to `release` and move
  operational package/signing tooling to private `wetware/infra`. Public CI
  emits checksummed Host/FHS inputs and source receipts for private assembly;
  release formats, independent verification, and Host identities remain
  unchanged. Remove the public `ipfs::release` publication-policy and journal
  APIs; existing protocol, FHS, and IPNS paths remain available through
  reexports.
- Publish operations changed: legacy Kubernetes-dependent IPFS release
  publication is held during the VPS migration, with current workflow
  definitions disabling the `publish` job while Rust and metrics CI, release
  validation, and GHCR publication retain their conditions; historical workflows
  and existing writers require a separate operational fence. Promotion of
  `ww-master` became manual: CI builds and publishes the immutable image and
  IPFS release tree but no longer mutates the production Deployment; operators
  promote a digest through the infra Kustomize declaration, recording the
  running image in Git so rollback is a normal revert, while IPNS may
  temporarily lead or lag the manually promoted image.
- CI IPFS release publishing manages release pin retention: publish adds release
  trees with implicit Kubo pinning disabled (`ipfs add --pin=false`), explicitly
  pins the new release CID before publishing `ww-release` IPNS, tracks CI-owned
  release CIDs in `/data/ipfs/ww-release-pins.txt`, retains the latest 10
  releases for rollback, and prunes/garbage-collects stale managed pins after
  IPNS moves. Local Makefile publish targets use `ipfs add --pin=false` and pin
  explicitly only for durable publishes. Staging uses unique pod paths, retries
  `kubectl cp`, and logs each phase.
- **Asynchronous typed Terminal sessions.** `AuthPolicy<Session>::authorize`
  receives the verified login identity and a deployer-supplied session template
  and returns an owned, one-shot `SessionGrant`. Terminal bounds policy work
  with a configurable deadline, rechecks the epoch after asynchronous work,
  commits synchronously, and reports expected outcomes through `LoginStatus`
  (`granted`, `denied`, `invalidRequest`, `invalidProof`, `staleEpoch`,
  `backendUnavailable`, `timedOut`, `overloaded`); transport and internal
  failures remain RPC exceptions. The fixed-session constructor remains as a
  compatibility policy.
- Runtime dependencies and build reproducibility advanced: Host checks, tests,
  Make targets, and native/cross releases use locked Cargo resolution
  (`--locked`), and CI checks all tracked lockfile owners, including the fuzz
  workspace whose cargo-fuzz version cannot forward `--locked`. Development
  containers cache the real Cargo build with BuildKit or Podman 4.1+; six RPC
  guests reuse shared `std/system` platform bindings (Chess, oracle, discovery,
  and `ww init` keep only application-local schemas); host toolchain and CI
  selectors pin Rust 1.99.1 while nightly remains separate. The Cap'n Proto
  crates moved from 0.23 to 0.25 with `GeneratedCodeArena`, removing `unsafe`
  from generated `*_capnp.rs` output. Wasmtime adopted the 48.0.1
  descriptor-factory backport: shared staged descriptors retain their generation
  through attached factories and active-operation owners, custom results retain
  ownership through installation or disposal, native duplicates retain their
  source descriptor, and naked native clones no longer carry backing-content
  ownership automatically. Its exact filesystem-lifecycle merge across
  `wasmtime`, `wasmtime-wasi`, and `wasmtime-wasi-io` adds synchronous
  native-filesystem admission and retained opaque ownership through actual work
  and native-result cleanup. libp2p 0.57 and exact wit-bindgen 0.62.0/capnp-rpc
  revisions include cancellation-wake, import-reuse, and
  connection-terminalization fixes.
- **Breaking:** FHS-selected PID0 boot (#735 Landing 3) makes bare `ww run` boot
  `/boot/kernel.wasm` from installed state without importing the current
  directory. `--fhs-root` and `WW_FHS_ROOT` configure the baseline; each
  deployment freezes that baseline below Stem, namespaces, and explicit CLI
  mounts; kernel and configuration overrides remain frozen across Stem updates.
  Valid kernel-less images inherit the baseline kernel; invalid selected kernels
  leave the epoch unready until replaced; kernel identity describes the active
  effective root, and Host PeerId persists across replacements. Generated
  services and container recipes use installed-state startup. This supersedes
  the earlier explicit `--kernel`/`WW_KERNEL` source resolution (local path,
  CID, embedded default, late-bound `/version`, fail-closed selection); obsolete
  kernel-selector handling is removed, so `--kernel` receives Clap's
  unknown-argument error and `WW_KERNEL` has no effect. PID0 selection still
  uses `/boot/kernel.wasm` and rejects invalid content without fallback.
- **Breaking:** Mount sources are explicit (#734 Landing C): `ww run` no longer
  defaults to CWD or searches `~/.ww` for missing relative sources. Local names
  require `./`, `/`, or `~/`; bare operands must be complete CIDs; an empty
  namespace root cannot supply an image; startup needs a baseline, another
  image, or a Stem. Bare startup uses the installed-state contract; `--ws-url`
  remains supported.
- **Breaking:** Unsupported entry paths were removed and guidance reconciled
  (#683 Landing 8): the inert `--epoch-drain-secs` option now fails CLI parsing;
  public `LocalAnnouncer` and `LocalProviderRouting::announcer()` are removed
  while deterministic provider lookup remains; generated guests export their
  capability through `system::serve()` without an empty `serve` argument branch.
  Documentation distinguishes the fixed WASI substrate, required Kubo backend,
  Host-owned epochs, and HTTP Process lifecycle; live advisory `--ws-url`
  guidance remains and wit-bindgen retirement criteria link to #720.
- **Breaking:** `ww build` and `ww push` reconcile around `bin/<name>.wasm`
  image trees. Push publishes the existing tree and reports its directory-root
  CID without copying `boot/main.wasm` to `bin/main.wasm`; run no longer creates
  that alias; Push rejects the removed Atom flags `--stem`, `--rpc-url`, and
  `--private-key`; Build uses Cargo's reported artifact and resolved project
  directory name, including when invoked from the project directory.
- **Breaking:** Rename `Executor.cid()` to `Executor.bytecodeCid()`. The method
  still checks the epoch and returns the canonical CIDv1/raw/BLAKE3-256 identity
  of the loaded WASM bytes; its ordinal remains 1 and the result field remains
  `cid`.
- **Breaking:** Every Cell now bootstraps through one typed `Membrane`
  (superseding the earlier `List(Export)` name-lookup form and
  `NamedCap`/`Export` rename). `Membrane.graft()` returns direct `peerId`,
  `Stat`, grouped `Network`, `Routing`, runtime, authority, identity, IPFS, and
  application-only `extras` fields; `Executor` and listeners propagate one
  parent-selected `Membrane`. The mixed guest `Host`, guest `PeerInfo`,
  `InitialGrants`, and `InitialAuthorityRecord` surfaces are removed. Status
  receives only `peerId` and `Stat`; `Stat.snapshot()` returns listen addresses
  and an aggregate connected-peer count without exposing peer topology.
- **Breaking:** Provider routing uses independent object capabilities. The
  legacy broad `Routing` interface and `routing` graft are replaced by provider
  discovery through `routing::Finder` (`routing-finder`) and Host PeerID
  announcement through `routing::Announcer` (`routing-announcer`). Finder
  queries enforce the requested unique-provider count, deduplicate WAN and LAN
  results, retain at most `min(count, 16)` selected results behind a single-slot
  handoff, and cancel on sink callback failure, epoch expiry, or a 30-second
  deadline including swarm-command admission. Announcer registrations and
  republication end with their final owning authority epoch. Guest IPNS
  resolution/publication and persistent UnixFS mutation are removed; canonical
  CIDv1/raw/BLAKE3 routing-key derivation is the optional pure
  `wetware:routing/key@0.1.0` WIT import.
- **Breaking:** Cell construction and kernel launch use separate policy layers:
  `cell::Builder` replaces `ProcBuilder` and exposes ordinary and kernel modes;
  `kernel::Generation` owns privileged kernel lifecycle policy; historical root
  `Cell`, `CellBuilder`, `SpawnResult`, and `KernelOutcome` Rust APIs are
  removed. Embedders use `cell::Builder` or `kernel::Generation`. `HostImpl`,
  `RuntimeImpl`, and `ExecutorImpl` require `EpochGuard`; production hosts use
  the ordinary epoch watch channel seeded at zero, while `EpochGuard::fixed()`
  supports embedders and tests. Cap'n Proto and WIT interfaces are unchanged.
- **Breaking:** PID0 no longer exposes the obsolete compatibility membrane. The
  bare `/ww/0.1.0` endpoint is removed while `/ww/0.1.0/vat/*` and
  `/ww/0.1.0/stream/*` remain; the Host↔PID0 ABI advances from v2 to v3 without
  a v2 compatibility shim.
- **Breaking:** The Rust PID0 is the default kernel. A standalone Glia-free
  `kernel-rust` component was first available through explicit kernel-source
  controls; the surviving implementation is `std/kernel`, and the legacy Glia
  implementation is `std/kernel-glia`, at that point selected explicitly with
  `--kernel file:std/kernel-glia/bin/main.wasm`. The default remains
  `embedded:main` with no fallback, and `/version.kernel_cid` changes because
  embedded kernel bytes change. `--kernel` selection was later removed (see
  FHS-selected PID0 boot).
- Production Cells use native WASI P3: Wasmtime 48.0.1 invokes each asynchronous
  `wasi:cli/run@0.3.0` export with `Store::run_concurrent`; `std/system`
  composes P3 transport completion, Cap'n Proto `RpcSystem`, and the application
  future under one root future. Wasmtime owns suspension and resumption; the
  deleted P2 guest scheduler, poll loop, and compatibility path are not
  retained. Synchronous stdio Cells use the separate `sync-command` world
  without `std/system` or Cap'n Proto RPC. On child teardown, the host drops the
  Store, gives the host `RpcSystem` one second to observe normal transport EOF,
  and logs and aborts only as a bounded malformed-peer fallback.
- The P3 transport, filesystem, and build lanes are production paths:
  `wetware:transport@0.2.0` grants one ordered byte connection with bounded
  backpressure, host flush-gated write completion, independent orderly
  half-close, and sanitized transport failures. The P3 filesystem adapter
  provides lazy read-only CidTree/IPFS materialization and writable private
  `/tmp`; shared policy validates directory CIDs and entry names before
  staging-path use. The pinned `wasm32-wasip3` build lane applies an
  artifact-specific import allowlist and rejects WASI 0.2 and socket imports;
  native P3 fixtures cover transport, owner-abort cleanup, filesystem policy,
  and ABI/import validation.
- Wetware owns default IPNS signing and can follow an IPNS deployment Stem:
  `ww run --ipns-stem <name>` uses locally verified raw records as the
  authoritative deployment source. Signed EOL revokes the current generation
  even during a routing outage, while durable raw-record watermarks reject
  rollback across restarts. The installed daemon derives its IPNS name from
  `~/.ww/identity`, signs locally, persists before publication, and republishes
  through Kubo HTTP Routing V1. Kubo 0.33 operators must enable
  `Gateway.ExposeRoutingAPI` and use the Gateway listener
  (`http://localhost:8080`, or `IPFS_ROUTING_API` / `--ipns-routing-url`).
  Wetware no longer creates or requires Kubo's `"ww"` signing key; the host
  publisher remains separate from guest provider routing. `rust-ipns` is
  temporarily pinned to reviewed commit
  `02c5ae7bf3f9568c7dbbb1308ae9299cfc7ba2d9` pending upstream PR #503 or a
  release containing its V2-only validation fix.
- Deployment lifecycle has one host-side owner: new `ww::stem` and
  `ww::deployment` modules replace `crates/stem`, `cell::epoch`, and
  `EpochService`. The Atom Source reads `Atom.head()` at finalized chain depth
  in bootstrap and follow mode; `HeadUpdated` events no longer drive
  correctness. Deployment epochs start at local epoch zero per host process and
  increment independently of Atom contract sequence; `authority::Epoch` no
  longer carries backend provenance. Deployment publishes `root: None` before
  preparation, overlaps root preparation with old-kernel teardown, drains
  superseding updates, waits for old PID0 to stop, then swaps `CidTree` and
  publishes the rooted epoch without an intervening await. Static startup uses
  the same path; root preparation produces an owned `PreparedRoot`; deployment
  owns active, attempt, frozen, and retained pins. The obsolete Atom `Finalizer`
  is removed while `AtomIndexer` remains; `capnp/stem.capnp` is unchanged.
- Atom deployments prepare advisory heads before finality: `HeadUpdated` events
  fill one newest-wins speculative slot without changing authority;
  finalized-depth HTTP polling remains authoritative. Matching ready or
  in-flight work is reused after finalized acceptance; mismatches and failures
  use ordinary preparation. Existing deployment pin ownership releases unused
  speculative pins after the unchanged five-minute retention window; WebSocket
  and speculative failures affect preparation latency only.
- Epoch replacement uses per-generation effective roots and fail-closed
  authority ordering, with host-owned generation-scoped PID0 lifecycle. A
  finalized Atom head invalidates the old generation before Host filesystem
  preparation; the Host reapplies frozen boot overlays, gates activation on head
  and effective-root pins, and starts PID0 only after the rooted epoch
  broadcast. Each PID0 instance uses one captured filesystem root, graft epoch,
  and readiness generation; epoch advances terminate the old instance before a
  non-interactive daemon starts its replacement, while interactive `ww run`
  exits cleanly and requires explicit restart or shell reconnection. Stable
  structured lifecycle event codes report replacement and initialization
  failures. Positively classified transient Host failures use jittered
  exponential backoff with readiness closed; permanent and unknown failures exit
  through supervision; PID0 failures retain the L1 lifecycle policy.
  `--epoch-drain-secs` was deprecated and inert, and was later removed from CLI
  parsing (see #683 Landing 8).
- `HttpListener` routes require target preflight before becoming live: newly
  registered routes remain pending until `executor.bytecodeCid()` succeeds;
  failed preflight removes the route instead of exposing it with an unknown CID.
  Route liveness remains a dispatch property and no longer participates in PID0
  readiness.
- **Breaking:** Cell values are ordinary tagged data. `Val::Cell` is removed;
  `(cell ...)` keeps its syntax and early grant validation but returns the
  immutable tagged map `{:ww/type :cell, :wasm <bytes>, :grants {...}}`,
  validated through one canonical activation parser before any WASM load and
  rejecting malformed or forged specs with structured
  `glia.error/invalid-cell-spec` while preserving alphabetical grant wire order.
  A tag-only `cell?` predicate is added, the MCP adapter emits structured JSON
  for cell specs, `(type cell-spec)` is `:map`, cell specs are inspectable and
  transformable as ordinary data, and zero-grant specs are authority-free.
- **Breaking:** Glia host interaction is effect-gated. Standard host operations
  are explicit `(perform :load path)`, `(perform :stdout value)`, and
  `(perform :exit nil)` effects owned by the embedding; bare `load`, `println`,
  direct exit, and kernel PATH-command fallback are removed. Capability and
  process operations remain `(perform capability :method ...)`; WASI remains the
  guest substrate and capability membranes remain the authority boundary. Shell
  and MCP embeddings route output and exit through protocol-safe host handlers.
- **Breaking:** Public capability boundaries carry bare capabilities, removing
  the Synapse ABI. `Membrane.Export` is `{ name, cap :Capability }` instead of
  `{ name, synapse }`, and `Process.bootstrap`, `VatListener.serve`, and
  `VatClient.dial` carry a bare `Capability`; `capnp/synapse.capnp`, the
  `synapse` crate, `rpc::synapse_abi`, and the internal vat
  `Bootstrap.get()->Synapse` shim are deleted. Graft, HTTP/stream forwarded
  caps, and stdio serve read and write `Export.cap` directly while introspection
  reads compiled `Schema.Node` bytes; attenuation moves to the hook-level
  membrane (`crates/membrane`). `HOST` and `RUNTIME` schema CIDs were re-pinned;
  `ROUTING`, `IDENTITY`, and `HTTP_CLIENT` are unchanged. No compatibility shim
  is provided, matching the #553 cutover posture. This supersedes the Synapse
  ABI introduced on June 8 and its real-invokable graft/bootstrap fix.
- Authority and membrane crate names match their roles: the
  authentication/epoch/session crate is `wetware-authority` (`authority`,
  `crates/authority`), and the hook-level call-filtering crate is
  `wetware-membrane` (`membrane`, `crates/membrane`), with no runtime or wire
  behavior change.
- Glia effect-continuation failures carry structured `:glia.error/*` errors.
  Continuation abandonment (handler dropped without resuming),
  double-resume/one-shot violation, and `resume` arity errors are structured
  carriers with new taxonomy variants `:glia.error/continuation-abandoned` and
  `:glia.error/continuation-already-resumed`; the unhandled-effect path remains
  a structured `Val::Effect` carrier.
  [doc/designs/glia-effects.md](doc/designs/glia-effects.md) records test-backed
  guarantees (abort-on-return, exact-site resume, one-shot resume,
  handler-forwarding-skips-self, fail-closed unhandled effects,
  async-native-handler resume, and invocation-time handler-stack scope) plus
  explicit non-goals (no persisted stacks, no cross-peer continuations, no
  multi-shot).
- Guest RPC sessions terminalize synchronously on cancellation: retained calls
  become terminal before cancellation returns, including cancellation before the
  first driver poll and extracted session fields. Process capabilities own
  execution lifetime: cloning or transmitting a `Process` shares ownership,
  final owner release requests termination, `wait()` is replayable, concurrent,
  and non-consuming, `kill()` acknowledges only a termination request, and
  managed RPC disconnect releases exported ownership on detected teardown
  including cancellation and runtime-created transport cycles. Detach and daemon
  semantics remain deferred.
- Accepted byte streams preserve delayed output after input EOF: EOF closes only
  child stdin, and one non-renewable 30-second completion grace bounds remaining
  handler work, output drain, flush, and close. Timeout and failure release
  gateway connection permits when local connection state ends, independently of
  remote backend cleanup; a final epoch check rejects stale registrations before
  spawn dispatch, and one child's failure does not terminate its siblings.
  ByteStream reads and writes make independent progress: close promptly cancels
  pending I/O, repeated close succeeds, post-close reads and writes have
  deterministic results, and dialed streams release both transport pumps on
  close and server teardown.
- Bound swarm work and parallelize handshake verification (#456, #457):
  profiling (10s `sample` on a daemon running 1h13m) found the swarm thread
  saturated with QUIC TLS handshakes — about 50% of busy time in
  `curve25519_dalek` scalar multiplication through certificate verification —
  while other cores sat idle. A companion five-minute peer-churn measurement
  showed connections climbing from 10 to 300 in under a minute with CPU spiking
  50–80% every five minutes. Add libp2p connection limits (pending in/out 16,
  established in/out 64), `with_dial_concurrency_factor(NonZeroU8::new(1))`
  versus the libp2p default factor 8 as the single most impactful dial-pressure
  change, replication factor 16 on WAN and LAN, WAN periodic bootstrap jittered
  in `[300, 600]s` from the local PeerID tail (startup-only, because
  synchronized fleet starts otherwise cause synchronized bootstrap storms), and
  inline ambient Kad random-walk refresh at `1s -> 60s` exponential backoff. Run
  `SwarmService` as `ww-swarm-worker` on a multi-thread Tokio runtime so
  synchronous Ed25519 verifications distribute across cores; synchronous rustls
  verifier traits prevent `spawn_blocking` without re-blocking the swarm, and
  other services keep `current_thread`. Known limitation: upstream
  `DEFAULT_AUTOMATIC_THROTTLE = 500ms` remains because
  `set_automatic_bootstrap_throttle` is crate-private in libp2p-kad 0.47.

### Removed

- Remove the repository `VERSION` file; `Cargo.toml` is the single version
  source of truth.
- **Breaking:** Remove legacy `perform fs` reads and the `fs-handler` fallback.
  Filesystem reads use WASI path I/O (`load`, `import`, `/ipfs/...`,
  `/ipns/...`); mutations use the routing write-path API; virtual mount
  resolution accepts root layers only and rejects targeted `source:/guest/path`
  mounts with a `ww run` CLI preflight error listing offenders.
- Remove the IPFS `UnixFS` capability (`ipfs.capnp`, `ipfs_capnp`,
  `UnixFS`/`UnixFSRef`, `ContentStore`, `MemoryStore`,
  `CellBuilder::with_content_store()`). Content-addressed reads flow through the
  WASI virtual filesystem `CidTree`, and `IpfsUnixfsLoader` was renamed
  `IpfsLoader`; `HttpClient::cat()` and `HttpClient::get_dir()` remain as
  internal host helpers, and the deleted `content_store` field was unread.
- **Breaking:** Remove pre-CidTree image-materialization APIs (`apply_mounts`,
  `merge_layers`, `MergedImage`, `ImageRoot`, `try_dag_merge`, `copy_merge`,
  `apply_local_layer`, `apply_local_mount`, `apply_ipfs_layer`,
  `resolve_target`) and `image_root` plumbing (production switched to
  `resolve_mounts_virtual` in #416); `Cell::spawn` now requires a `CidTree`, and
  calling it without `with_cid_tree(...)` returns a documented `bail!()`
  pointing developers at `doc/capabilities.md`. The merge algorithm (`dag_merge`
  and `merge_overlay_recursive`) is preserved for `resolve_mounts_virtual`.
  All-local-disk boot now pays one `ipfs add -r` per layer at startup
  (sub-second on typical images).
- **Breaking:** Remove the `eval_err!` macro (about 107 call sites) and the
  `:fail` effect target; other `:fail` uses in user data are unaffected.
  [doc/designs/glia-effects.md](doc/designs/glia-effects.md) Phase 2 now
  documents the landed `:glia.exception` dispatch-by-tag design instead of
  `{:ok}`/`{:err}` over `:fail`.
- Remove Farcaster Snap/JFS host plumbing from core (`rpc::jfs`,
  `CgiRequest.verified_snap`, WAGI `X_SNAP_*` environment injection, top-level
  snap HTTP listener e2e); Snap/JFS behavior lives in `examples/snap-hello-rs/`
  using ordinary WAGI-forwarded headers.
- Remove speculative capability discovery and grant-review tooling (static
  capability catalog and syntax-based grant linter) before adoption;
  constructive child grants, structural validation, and runtime confinement
  remain.
- Remove the Glia `isolate` special form, its `RestrictedDispatch` dispatcher,
  tests, and `doc/isolate.md`. Attenuation is owned by the capability membrane
  and isolation by spawning a cell; `isolate` confinement could not be made
  sound under dynamic effect-handler scope because a capability minted inside an
  isolate observed ambient handlers at its call site, and switching to
  definition-time scope would reopen handler smuggling in the other direction.
  Free-variable and capability-status analysis
  (`is_cap_free`/`compute_cap_status`) remains for all function and macro
  creation, and `TODOS.md` records the bar for any future membrane-backed
  replacement.
- Remove legacy capability schema sidecars and incomplete examples:
  `Export.schema`, schema-bin/`.capnpc` forwarding and lookup paths, schema-byte
  extra-cap tuples, and the incomplete `auction` and `mindshare` examples.
- Remove the dormant `std/mcp` WASM adapter; `ww shell --mcp` was the sole
  shipping MCP runtime since the process-local cutover. Shared MCP/Glia adapter
  helpers remain in `std/caps`.
- **Breaking:** Remove the legacy Glia PID0 and its direct consumers.
  `std/kernel` is the only active kernel; `std/kernel-glia`, `std/caps`, Glia
  init scripts, legacy example flows, and their staging are gone. `crates/glia`,
  Glia fixtures and standard-library files, and Glia-only benches and tests are
  also removed; the root build emits the existing short `GIT_COMMIT` value
  including `+dirty` and fallback behavior.
- **Breaking:** Remove the Glia shell and MCP product surfaces: `ww shell`, its
  `--mcp` mode, shell WASM and schema, MCP registration and doctor checks, and
  shell-specific documentation are gone. `/version.shell_wasm_blake3` and
  `~/.ww/run/host.json` are removed; container builds pass the source revision
  through `WW_BUILD_GIT_SHA`. Tag `archive/glia-final` preserves the pre-removal
  state.
- Remove obsolete kernel ABI reporting and unused runtime scaffolding: kernel
  ABI fingerprint/version fields from builds and `/version`, and disconnected
  machinery with no production consumers. Current WAGI, RPC, capability, and
  wire behavior is unchanged.
- **Breaking:** Remove the duplicate Cell IPFS RPC read surface (#684): the
  fixed `Membrane.graft().ipfs` field and `system.Ipfs.read`. Cells use WASI
  filesystem paths for supported content reads; host-internal Kubo operations
  and provider routing remain separate. This supersedes the earlier chunked
  `system.Ipfs` stream-only API and `Ipfs.readStream` bridge (#511).
- Remove the explicit stdout tracing initializer and unused synchronous WAGI
  response helpers. Host callers use `init_tracing`; finite WAGI handlers
  continue to await `respond_bytes_async` for output completion.
- **Breaking:** Remove the unsupported `Runtime.shutdown()` RPC. The method
  checked the epoch but returned success without terminating any task.
  `Runtime.load` remains the supported operation; process termination remains
  `Process.kill()` followed by `Process.wait()` to observe completed cleanup.
- **Breaking:** Remove the obsolete Stem wire schema (`capnp/stem.capnp`) and
  generated bindings because epoch lifecycle is host-owned.

### Fixed

- `ww run std/kernel` works after install: `resolve_source()` in `src/mount.rs`
  falls back to `~/.ww/<path>` when a relative mount source does not exist at
  CWD (order CWD → `~/.ww/` → unchanged), `scripts/install.sh` fetches kernel,
  shell, and MCP WASM cells plus Glia standard library into `~/.ww/std/` from
  the release tree, and `fetch_to()` cleans up empty files on `ipfs cat`
  failure.
- Kernel no longer crashes when `--http-dial` is not passed: `http-client` is
  optional in the membrane graft.
- `host :listen` reports a clear error when passed an undefined variable instead
  of a cell (for example when `load` fails) rather than the misleading "runtime
  capability required".
- The IPFS release tree includes all example WASM binaries (oracle, counter,
  chess, and others), not only echo; CI artifact upload and publish previously
  dropped them, so `ww run /ipns/<key>/examples/oracle` failed with missing
  `bin/oracle.wasm`.
- Unspecified addresses (`0.0.0.0`, `::`) are no longer promoted as external;
  only routable addresses are advertised.
- WAGI HTTP requests time out and kill hung cells (#535): `HttpListener` bounds
  stdin/stdout/wait with a 30 s wall-clock timeout, returns
  `504 Gateway Timeout`, and calls `Process.kill()` best-effort while preserving
  the oversized-response kill path.
- Epoch advances update the live `CidTree` root before broadcasting (#536):
  daemon startup wires the runtime `CidTree` into `EpochService` so epoch
  commits swap the virtual root before the delayed notification.
- `/status` host introspection degrades instead of hanging during cold start
  (#534): bounded timeouts around `host.id`, `host.addrs`, and `host.peers`
  render individual JSON fields as `null`.
- Executor export-policy readiness polls with exact bootstrap-not-ready
  error-code matching and a bounded timeout, avoiding brittle string matching
  while preserving fail-fast behavior for unrelated bootstrap failures.
- IPFS cache/pinner and FS interception stream large content directly to staging
  files via `fetch_to_path`, `fetch_path_to_path`, and `cat_to_path` instead of
  forcing full `Vec<u8>` buffers in `open_ipfs` and `ResolvedNode::CidFile`,
  reducing peak memory pressure under large content reads.
- `/ipfs/<cid>/<subpath>` reads fetch the addressed subpath through `fetch_path`
  staging at `staging/<cid>/<subpath>`, fixing directory CID reads that
  previously materialized root bytes into nested paths.
- Shell client reliability: kernel startup exports a real bootstrap membrane
  through `system::serve` and `KernelBootstrap` forwards `graft()`, shell stream
  open retries within a bounded readiness window, executor kill-watch no longer
  busy-loops on a dropped channel, dial errors fail fast, and an ephemeral
  transport peer ID avoids self-dial identity collisions while retaining the
  persistent identity for login signing. Shell eval results route through
  `rustyline::ExternalPrinter` via a `tokio::sync::oneshot` channel so they no
  longer race prompt redraw, and the shell cell again provides the import
  handler needed for evaluation. The shell surface was later removed before
  `v0.1.1` (see Removed).
- Root-caused and fixed the 30 s `ww shell` RPC handshake timeout (#450): both
  dial sites awaited `when_resolved()` before spawning the
  `capnp_rpc::RpcSystem` driver; the new `crates/rpc/src/vat_dial.rs::connect`
  spawns the driver first and returns a typed bootstrap client plus a
  `JoinHandle<Result<(), capnp::Error>>`, with no `when_resolved()` or
  `handshake_timeout` parameter, following the
  [capnproto-rust hello-world client](https://github.com/capnproto/capnproto-rust/blob/master/capnp-rpc/examples/hello-world/client.rs)
  pattern. The earlier 10 s to 30 s timeout increase misdiagnosed cold-compile
  slowness; the defect was latent since #329.
- `/ipns/<hash>[/<subpath>]` mount paths work for `ww run`, resolving through
  Kubo `name/resolve` to `/ipfs/<cid>[/<subpath>]` with the `split_ipns_path`
  helper.
- `/oracle` and other init.d-registered HTTP routes no longer fail with "no
  handler": `run_with_mounts` routes content-addressed reads through the
  `CidTree` virtual filesystem and prefers `CidTree` over `open_ipfs` for
  current-root paths.
- Startup-critical service wiring returns typed errors instead of panicking,
  compile worker pool startup degrades safely, and build-time CID embedding
  resolves from `CARGO_TARGET_DIR` when set.
- Namespace bootstrap configuration fails closed: values are validated as a
  single CID when written or scanned, canonicalized to `/ipfs/<cid>`, and reject
  malformed CIDs and accidental subpaths before Kubo-backed boot resolution can
  mask the error.
- Abandoned MFS merge namespaces are reclaimed conservatively: new workspaces
  live under a versioned private root with paired random owner and reapable
  markers; after 24 hours, a bounded best-effort sweep removes only positively
  owned workspaces whose merge attempt ended, leaving active, malformed,
  foreign-looking, and legacy paths untouched.
- Kubo startup and boot resolution resilience: `ww run` polls `/api/v0/id` with
  capped exponential backoff (500 ms to 15 s) instead of crash-looping when Kubo
  is unavailable, supporting mid-life restarts; `WW_KUBO_WAIT_MAX_SECS` tunes
  the deadline (default 120 s, `0` waits indefinitely), and
  `ipfs::HttpClient::base_url()` aids diagnostics. The IPFS client limits
  connection attempts to five seconds while only the small local identity probe
  has a 30-second deadline, so a listener that accepts TCP without responding
  cannot wedge startup readiness without imposing that deadline on DHT
  resolution or content transfer. After the probe, each boot-only Kubo API call
  for namespace and mount resolution gets a 90-second no-progress watchdog
  (`WW_KUBO_BOOT_OPERATION_TIMEOUT_SECS`, must be positive); transport failures,
  HTTP 429, and HTTP 502/503/504 retry with capped backoff under
  `WW_KUBO_BOOT_RETRY_MAX_SECS` (`0` retries indefinitely), while malformed
  local mounts and other Kubo 4xx fail immediately. Namespace IPNS lookups use
  the same bounded retry policy before fallback; `/healthz` remains available
  and `/readyz` stays closed during retries.
- Direct-address swarm connections: `SwarmCommand::Connect` now passes its
  explicit address list to libp2p `DialOpts`; dialing by peer ID alone discarded
  the caller-supplied route and failed with `no addresses for peer`.
- Host NAT policy transitions from aggregated AutoNAT v2 probe outcomes with
  success/failure hysteresis, driving `NetworkState`, WAN Kad mode, and relay
  reservation attempts deterministically; relay inflight accounting unwinds on
  `OutgoingConnectionError` and `ConnectionClosed`.
- Harden installer-facing IPNS publication and rollback checks: release trees
  carry their full master commit SHA; CI retains up to GitHub's 100-run
  concurrency limit; the publisher verifies Git ancestry before moving
  `ww-release` (equal revisions are no-ops; stale, divergent, malformed, and
  non-master revisions fail closed) and rechecks the previously observed CID
  immediately before updating IPNS. Workflow concurrency serializes publishes,
  `publish` depends on `deploy`, failed previous-binary resolution aborts
  instead of publishing a partial tree, binary sanity checks reject empty
  entries, `kubectl set image` pins the SHA-tagged image after
  `docker manifest inspect`, `ipfs routing provide -r $CID` follows publish, and
  CI fails loudly on `kubectl` errors through `set -e`, `pipefail`, and an
  empty-CID assertion.
- Bound and stabilize release publication: the publish job has a 30-minute cap,
  each VPS publish attempt a 12-minute timeout, and the release publish script
  applies explicit timeouts to IPFS add, pin, IPNS publish, and DHT provide
  operations. The publisher selects a non-terminating, Ready daemon pod before
  staging and reselects one for each staging or publish retry; the release tree
  streams into the pod as a tar over `kubectl exec -i` instead of flaky
  `kubectl cp`.
- Production `/status` route is packaged with the deploy image: deploy context
  includes the status WASM and its init.d script in the kernel layer, so the
  post-rollout health check exercises a registered WAGI route instead of
  `404 no handler for /status`; PR CI statically guards the packaging contract.
- Baked `.cwasm` artifacts are used at boot (#587): the PID0/boot compile path
  (`cell::proc`) compiled directly through `Component::from_binary`, bypassing
  the `WW_CWASM_DIR` cache wired into `CompilationService` (#584); it now goes
  through `cwasm::load_or_compile` with the same fallback-on-mismatch semantics,
  and the last duplicate Wasmtime engine configuration (`launcher.rs`) routes
  through `cell::engine::wasm_engine_config`. Boot logs
  `loaded precompiled component` for the kernel. This work was superseded the
  next day when Wasmtime-managed caching removed custom `.cwasm` serialization
  and CI-produced native artifacts (see Changed).
- Kernel no longer crash-loops when a mounted cell registers an HTTP route
  (#586): the status cell's `(perform host :listen ...)` panicked inside guest
  capnp-rpc (`write_descriptor` `unreachable!`), taking master.wetware.run down
  for about nine minutes on 2026-07-22. Upstream capnp-rpc 0.25.1 created a
  duplicate wrapper `Client` for a `senderHosted` descriptor of an already-held
  import, clobbering the connection downcast map; a Wetware fork patches the
  import path to reuse the live wrapper and degrades residual stale entries to
  foreign-cap exports, with a regression test reproducing the panic on pristine
  0.25.1. Remove the patch when the fix lands upstream
  (capnproto/capnproto-rust#672); the full status-cell flow then returns 200 for
  `GET /status`.
- Glia `ww/test` registers and runs tests: the registry used `def` inside
  `deftest`, so `*tests*` never grew and `run-tests` always reported "0 tests,
  all pass" (false green, wetware/ww#574). The registry is now atom-backed with
  `reset!`/`deref`, and `run-tests`/`reset-tests` read and clear through the
  atom; regression tests cover registration count, pass and fail counts,
  assert-throws, and reset. Closures now retain every macro in scope during
  capture, fixing a macro expansion that referenced another global (for example
  `try` to `try-catches`) returning `nil`.
- `CidTree` and Composer validation hardening: canonical typed CID identity
  rejects malformed root encodings before activation and shares root routing,
  listing caches, and published directories across alternate valid spellings;
  directory descriptors preserve descriptor-relative path identity and reject
  immutable mutation intent before lookup; directory stubs publish only after
  complete validation; Kubo directory listings fail closed on malformed
  responses (#688); MFS composition parses and canonicalizes CID inputs, rejects
  malformed representations before mutation, and uses structured query encoding
  so filename punctuation cannot alter request arguments (#674); and untrusted
  CID spellings are parsed and canonicalized before host-path, cache, or Kubo
  use.
- Replacement PID0 generations cannot become ready before successful
  initialization: the private `kernel-ready` Component Model host import commits
  `KernelReadyGate` after init/init.d, and `/readyz` reads that gate directly;
  the host binds the call to PID0's process-local graft generation, so stale,
  failed, or foreign grafts cannot activate `/readyz`. The reverse-graft error
  poll, bootstrap acknowledgement oneshot, CLI live-route poll, and composed
  route/runtime readiness state are removed; init.d failures exit nonzero before
  the commit, and generation zero and static no-stem behavior are unchanged.
- Swarm startup errors reach the operator: `host::Net::new` bind failures and
  construction errors are forwarded verbatim through the readiness channel
  instead of reporting only `Swarm service failed to start: channel closed`.
- Download producer WASM artifacts after Rust cache restoration so partial-cache
  cleanup cannot remove the FHS inputs before packaging.
- **Atom head reads decode Solidity return parameters correctly and reject
  malformed ABI return data.** Standard `(uint64, bytes)` responses preserve
  both sequence and CID bytes; bound the encoded CID length before Alloy
  decoding to avoid arithmetic overflow in checked builds, and validate ABI
  words, offsets, padding, and trailing data while preserving valid sequence and
  CID bytes.
- **Cell-owned outbound RPC lifecycle (#792).** The initiating Cell owns
  admitted negotiations and established RPC sessions, including calls through
  delegated capabilities. Finite Cell and process admission orders submission
  and delivery against closure. Cleanup waits for actual worker completion; lost
  completion evidence reports failure and retains capacity.
- **Ordinary-child stderr draining (#155).** Fixed-size byte reads replace line
  buffering. Teardown drains through EOF under one cooperative one-second
  deadline, then aborts and joins the reader if the deadline expires; one
  bounded summary reports Host-assigned Cell identity, consumed bytes, and drain
  outcome without guest text. Resource cleanup remains distinct from complete
  output consumption; unexpected reader loss withholds cleanup certification,
  and guest message access and PID0 isolation remain separate work (#155 remains
  open).
- **Cell-owned filesystem work retains ownership through cleanup certification
  (#785, #787).** Closing a Cell's filesystem root stops unnecessary
  CID-directory entries and rolls back private staging; commit acceptance is
  ordered with cancellation, and already accepted publication preserves
  immutable winners. Lazy staging, descriptor access, and private-tree deletion
  run under an owned filesystem lifetime; cancellation, process exit, pool
  shutdown, and generation replacement retain admitted work, and cleanup
  acknowledgements wait for actual work and private cleanup. One finite Host
  resource authority reaches deployment staging, caches, runtime factories, and
  every Cell; per-Cell logical limits and pre-effect cleanup-root reservation
  reject overload without creating private state; startup failures and normal
  exit share an ordered drain.
- **Evicted CID staging generations are reclaimed after their final content
  owner closes.** ARC eviction drops cache residency while publishers,
  descriptors, and native Wasmtime work retain whole-CID staged content; unique
  generation paths make delayed cleanup safe across same-CID re-admission, and
  bounded cleanup admission rejects new staging before private state. The 128
  MiB ARC target remains a pinned-entry weight target, not a staging-disk quota.
- Stream and WAGI completion boundaries: dialed streams propagate clean peer EOF
  to guest reads while preserving the write direction; finite WAGI responses
  complete at the P3 stdout flush boundary, awaiting acknowledged output for
  counter, snap, oracle HTTP, and status handlers and failing the guest root on
  closed writers or final flush/write failures. WAGI provenance header lookup
  logs malformed executor CID responses and falls back to
  `X-Wetware-Cell: unknown` (#557).
- **Async span ownership and task attribution (#751).** Managed RPC workers use
  independent connection spans; ordinary child Cells use independent lifecycle
  spans; PID0 process and filesystem tasks retain Cell context; filtered
  listener handler spans retain accept context. Executor workers, VAT handlers,
  stream supervisors, and stream pumps enter spans only while polling or
  dropping futures, so concurrent Cells retain their executor parent without
  leaking into unrelated tasks. Correlation IDs remain log and span fields only.
- **Metrics foundation and exposition cleanup (#750).** `/metrics` removes
  unused fuel, RPC, ARC cache, and stream registries and their eleven HELP/TYPE
  declarations, omits seven unsupported ARC cache and stream samples instead of
  reporting zeros, and exposes only the four live Wasmtime families. Metric
  metadata and public registry interfaces remain; live Wasmtime state and
  counters have HTTP compilation and cache tests, and documentation identifies
  unavailable fuel and RPC measurements. Producer-specific instrumentation
  remains in #260, #752, and #754.

### Security

- Identity private keys are no longer exposed to WASM guests:
  `resolve_identity()` reads the key directly from the `--identity` path, never
  from the merged FHS tree that was preopened to guests via WASI and published
  to IPFS; the daemon launchd plist and systemd unit pass `--identity` as a CLI
  flag instead of a `path:/etc/identity` mount.
- Terminal login challenges are epoch-bound: authentication signs
  `nonce || epoch_seq` (16 bytes), preventing same-epoch and cross-epoch replay
  attacks; see [doc/replay-protection.md](doc/replay-protection.md) for the
  four-layer defence model (domain separation, epoch binding, epoch guards,
  on-chain finality).
- Installer verification is enforced: `CHECKSUMS.txt` carries labeled `# sha256`
  and `# blake3` sections (multihash BLAKE3 + SHA2-256 and a raw
  `sha256sum`-compatible section), and the CI publish job writes the `# sha256`
  headers `scripts/install.sh` greps. Previously headers were missing, so
  verification was silently skipped for every IPNS installation and on machines
  without `b3sum`; the installer prefers BLAKE3 when available and falls back to
  SHA-256.
- `scripts/install.sh` uses `WW_TMPDIR` instead of shadowing macOS `TMPDIR`,
  whose cleanup trap could `rm -rf` the system temp directory on early exit.
- RPC HTTP client follows redirects only when each target stays on `http` or
  `https` and matches the configured host allowlist, preserving redirects
  without escaping host authority checks (#533).
- Add the R1 public release keyring at [doc/release-keys](doc/release-keys) with
  its SPKI fingerprint and independent trust-distribution instructions. Sign
  exact checksum manifest bytes (#412) with Ed25519 and verify against
  independently provisioned release keys before executing fetched payloads;
  reject unsigned releases, preserve explicit SHA-256 identity, and refuse
  unauthenticated legacy OCI archives. Production signing remains on hold.
- Bind shell bootstrap and recovery to the requested release (#805): verify the
  raw release root CID and its direct signed-manifest link before executing any
  downloaded Host; a different validly signed release cannot satisfy the check,
  and unsupported root or manifest layouts fail closed.
- Create private installation and daemon directories under group-writable
  umasks; existing directories retain their permissions and remain subject to
  custody checks.
- **Authenticated VAT publication by default.** Trusted FHS configuration calls
  `host :serve-vat cap "service" :auth policy`; `VatListener` compiles the
  policy once and constructs a fresh single-use `Terminal` for every inbound
  libp2p stream, each with an independent challenge, login deadline,
  authenticated principal, and issued session. Service names and transport peer
  IDs do not authorize recipients; bare publication remains available only
  through the explicit `host :serve-raw-vat` escape hatch.
- **Explicit deployer-controlled Terminal construction and typed method
  profiles.** Epoch-scoped kernel sessions retain `authority :guard`; the host
  validates named method profiles, 32-byte signing keys, duplicate recipients,
  and profile references, then constructs a fresh
  method/epoch/revocation-guarded membrane per successful login. - Recipient
  bindings sharing a method profile share its immutable method set while
  retaining independent revocation state, preventing compact valid policies from
  amplifying into host-exhausting allocations.
  `membrane::MethodProfile::<Client>::allow_method(Client::method_request)`
  records interface ID and ordinal emitted by generated Cap'n Proto
  constructors; selectors must construct exactly one request and fail closed
  otherwise. This is configuration safety, not a boundary against malicious
  deployer code; malformed reader and UTF-8 failures surface as
  `PolicyCompileError::Malformed`.
- **Composable call-validity guards.** The membrane exposes `CallGuard` and
  `GuardedPolicy` with stable machine-readable failure codes for method denial,
  targeted revocation, and stale epochs; `EpochGuard` implements the shared
  contract, and `RevocationGuard` composes targeted revocation without a global
  Atom epoch advance.
- **Bounded inbound RPC admission and Terminal login deadlines.** Inbound raw
  Cap'n Proto, Terminal, vat, and stream serving paths acquire an RAII
  connection permit before spawning per-connection work, rejecting excess
  streams at the configurable budget (default 64 concurrent connections per
  listener) and releasing capacity on completion or cancellation. Daemon, named
  VAT, and stream listeners read `WW_MAX_INBOUND_RPC_CONNECTIONS`; embedded
  listeners may receive a shared or service-specific `ConnectionBudget`.
  Terminal-gated connections must complete one successful login within 10
  seconds by default (`WW_TERMINAL_LOGIN_TIMEOUT_SECS`), distinct from the
  authorization backend timeout.
- **Explicit Glia child grants.** `(cell image)` creates a child with zero
  application grants, while `(cell image :grants {...})` transfers exactly the
  named capabilities in deterministic order. Literal duplicate names,
  non-capability values, and capabilities that cannot cross the process boundary
  fail before spawn instead of being silently dropped; shipped init and example
  registrations declare grant sets explicitly, and likely legacy lexical-capture
  sites receive a migration warning.
- **Constructive authority and grants-only bootstrap for ordinary children.**
  `Executor.spawn` validates named grants before process construction and gives
  each child only its immutable `InitialAuthorityRecord`; ordinary children no
  longer retain ambient host/runtime, network, epoch/signing, stream, IPFS, or
  HTTP inputs, while trusted PID0 retains the full host graft. Shared RPC
  helpers decode, validate, retain, and re-encode ordered named capabilities,
  rejecting empty or duplicate names without invoking opaque clients; repeated
  delivery returns the same immutable record. Ordinary children use the
  idempotent `InitialGrants` interface, and the temporary child
  `Membrane.graft()` compatibility server is removed; PID0 and remote
  authenticated `Membrane` graft behavior is unchanged. Child lifecycle
  ownership clears the parent-held bootstrap and releases grant references on
  exit, and HTTP and stream listeners replay fixed registration templates
  without widening authority.
- **Membrane reentry scoped to explicit boundary lineage.** A request unwraps
  round-tripped capability parameters only when they came from the same session
  or tenant boundary; independently membraned parameters remain guarded,
  including across two-party RPC. `membrane` creates a new boundary, while
  `attenuate` narrows authority within an existing lineage so static-policy
  collapse and backend identity restoration remain available without a
  process-global unwrap bypass.
- **Hook-level membrane attenuation for `(attenuate ...)` on Cap'n Proto-backed
  capabilities.** Glia's `Dispatch` trait gains `reify_attenuation` and a
  `HandledCapInner` representation; method keywords resolve against compiled
  canonical schema (kebab-case to camelCase, ordinal from method list; unknown
  names fail closed at attenuation time), and the client hook is wrapped in a
  `wetware-membrane` allowlist keyed by `(interfaceId, ordinal)`. Attenuation
  travels across boundaries and produces structured
  `:glia.error/permission-denied` locally and for membrane denials;
  re-attenuation intersects allowlists and collapses to one layer. Caps without
  compiled schema fail closed, while pure-Glia `defcap` caps keep
  evaluator-local attenuation.
- **Default daemon images no longer publish private host state.** Installed
  daemons import only `~/.ww/fhs` as their default deployment image; identity
  and namespace configuration remain host-side. Updates rewrite vulnerable
  service definitions and restart the daemon when image content, default FHS
  content, or the rendered service definition changes. Explicit images and
  direct `ww run` behavior remain unchanged.
