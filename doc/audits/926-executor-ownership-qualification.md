# #926 executor-ownership qualification

This audit records the #926 acceptance assessment and its remaining
qualification gaps. It is a tracked resumption artifact; the workspace-local
`.context/` copy is disposable.

## Revisions

- Initial assessment base: `f0b92507` (`origin/master`, PR #1271).
- First synchronized base: `f12eb916` (`origin/master`, PR #1280).
- Tested PR revision: `6b6c1bdf` on
  `lthibault/chiang-mai---executor-ownership`.
- Initial audit revision: `9a37c97c` on the same branch.
- Current synchronized base: `798c8535` (`origin/master`, PR #1300).
- Pre-audit synchronized head: `8416e6d0`. This audit update follows that
  head; resolve the final audit revision with `git rev-parse HEAD`.
- PR: https://github.com/wetware/ww/pull/1282

The PR adds two regression tests and this audit document; no production code
changed.

## Status vocabulary

- **Proven**: production code and automated tests exercise the acceptance
  behavior on the current tree.
- **Partially proven**: the mechanism and part of the behavior are covered,
  but a named qualification or boundary remains outside existing evidence.
- **Missing**: required acceptance evidence or review has not been recorded.
- **Intentionally deferred**: the issue or its linked delivery cards assign
  the surface elsewhere, and #926 requires no implementation here.

## Architectural decisions

| Decision | Current implementation | Status |
| --- | --- | --- |
| Administrative ownership is bound at trusted Executor issuance. | `ExecutionFactory` stages grants in `src/launcher_issuance.rs`; `Offer::runtime`/`Offer::executor` defer construction until `ExecutionCommitment::commit_in_epoch` supplies the validated `UserId` (`crates/authority/src/execution.rs:78-108`). `Resources::runtime` sets `ExecutionGrant { owner: Some(owner) }` (`src/launcher_issuance.rs:148-168`). | Proven |
| `Runtime.load` and pre-bound Executors preserve attribution. | `RuntimeImpl::executor` copies `self.grant` into each `ExecutorImpl` (`src/launcher.rs:145-162`); `RuntimeImpl::load_bytes` returns cached or fresh Executors from that grant (`src/launcher.rs:370-414`); content loading calls the same `compile`/`load_bytes` path (`src/launcher_content.rs:28-79`). Tests: `launcher::ownership_tests::terminal_binds_each_launch_to_the_current_policy_decision`, `owner_runtime_is_per_login_and_retires_with_the_epoch`, `launcher::ownership_tests::content::concurrent_loads_share_code_but_keep_owner_and_fuel`, `launcher::content_tests::content_loaded_executor_preserves_ownership_and_instance_id`. | Proven |
| Administrative ownership is independent of Process reference ownership, parentage and delegated authority. | `OwnedChildLifecycle` separately stores `administrative_owner`, `parent_id` and delegated `membrane` (`src/launcher.rs:452-472`); `ExecutorImpl::spawn` copies `self.grant.owner` and resolves parentage from `InvocationOrigin` (`src/launcher.rs:701-737`); `Process` ownership controls lifetime through `ProcessImpl` and the lifecycle task (`src/launcher.rs:925-942`, `crates/rpc/src/lib.rs:685-831`). Tests: `delegation::rpc_handoff_preserves_owners_and_independent_lifetimes`, `delegation::guest_spawn_uses_the_parent_wire_id_until_cleanup_after_parent_exit`, `retained_process_keeps_attribution_across_policy_replacement_and_rotation`. | Proven |
| Two users may execute identical cached bytecode while retaining separate administrative attribution. | Per-grant Executor caches (`src/launcher.rs:108-113,370-414`); shared compilation across grants is tested by `independent_grants_share_compilation_and_preserve_attribution` (equal compiled image ranges and shared compiler for two owners, Shared and Isolated policies) and `launcher::ownership_tests::content::concurrent_loads_share_code_but_keep_owner_and_fuel` (two owners, equal compiled ranges, distinct owners). Host policy path: `tests/policy_cell/stock.rs::login_commits_only_policy_selected_execution` (`shared` mode). | Proven at native attribution/cache layer and Host login/ID layer |
| Delegating an Executor preserves its original ownership binding. | `ExecutorImpl::with_limits` copies `self.grant` (`src/launcher.rs:961-981`); `Deferred<ExecutorImpl>` forwards the original params (`src/launcher_issuance.rs:299-324`); `ExecutionGrant` is copied into every derived view (`src/launcher.rs:145-152`). Tests: `terminal_binds_each_launch...` (delegated two-party RPC plus `withLimits`), `delegation::delegated_images_follow_only_their_own_commitment_across_rpc`, `delegation::rpc_handoff_preserves_owners_and_independent_lifetimes`. | Proven |
| Retaining a Process reference does not transfer administrative ownership. | `ProcessImpl` holds only streams, cleanup observer, bootstrap and termination; no owner field (`crates/rpc/src/lib.rs:685-762`); owner is copied into the lifecycle at spawn and reported only to the lifecycle cleanup observer (`src/launcher.rs:584-587,737,881-882`). Tests: `rpc_handoff...` (Anchor stand-in retains Process; cleanup retains Alice), `retained_process_keeps_attribution_across_policy_replacement_and_rotation` (retained child survives credential rotation and policy replacement; cleanup retains original owner; sibling stays independent), `tests/remote_executor/lifetimes.rs::distributed_process_ownership` (#1058 fixture). | Proven locally; physical two-Host admin-owner attribution is qualified below |

## Acceptance criterion matrix

| # | Acceptance criterion | Evidence | Status |
| --- | --- | --- | --- |
| 1a | A build service spawns with Alice's delegated executor and the child is attributed to Alice; using its own grant attributes the child to the service. Parent and owner may differ. | `launcher::ownership_tests::delegation::rpc_handoff_preserves_owners_and_independent_lifetimes` builds a service with `delegated` (Alice) and `own` (service) grants, runs both local and two-party RPC, and checks owner plus cleanup owner. `delegation::guest_spawn_uses_the_parent_wire_id_until_cleanup_after_parent_exit` runs a real Wasm parent whose own owner is the service, supplies Alice's Executor, and checks child owner Alice and parent ID equal to the service child. `terminal_binds...` checks policy-issued grants across two users. | Proven locally (two-party RPC in memory) |
| 1b | Physical multi-Host delegated spawn preserves administrative attribution. | #1058 fixture (`tests/remote_executor.rs`, `tests/remote_executor/lifetimes.rs`) proves two-Host authenticated remote spawn/callback, Process retention and disconnect cleanup, but predates #926 owner binding and uses the legacy Terminal/recipient grant path. #1159 explicitly records the physical multi-Host qualification limit for parentage; the same limit applies to administrative attribution over real Host links. | Partially proven / remaining qualification |
| 2a | Copies, attenuation, RPC transit and returned capabilities preserve the binding. | Copies: cloned clients and views in `rpc_handoff...`, `terminal_binds...`, `independent_grants...`. Attenuation: `membrane_with_guarded_handoff` and `withLimits` in `delegation::attenuate`/`service_spawn`, `delegated_images...`, `independent_grants...`. RPC transit: `compat_tests::connect` untagged two-party and tagged child ingress in `delegation` tests; `terminal_binds...` repeats over RPC. Returned capabilities: `Runtime.load` and `withLimits` return Executors retaining grant owner (`launcher.rs:370-414,961-981`; tests `terminal_binds...`, `independent_grants...`, `content_loaded_executor...`). | Proven (two-party RPC; physical Host link limit as in 1b) |
| 2b | Supplying an owner in untrusted arguments or a child membrane cannot reassign it. | `launch()` in `src/launcher_ownership_tests.rs:74-101` supplies a wrong claimed `UserId` in args, env and `membrane_client` peer bytes; every ownership test checks the observed persistent owner. `terminal_binds...` tests two users with swapped claims. `policy-cell` fixture session checks omit unwanted fields. | Proven |
| 3 | Two accounts can use the same compiled image and share compilation/cache work while administrative attribution stays distinct. | Native: `independent_grants_share_compilation_and_preserve_attribution` (shared CompileRequest channel, equal compiled image range across Alice/service Executors, distinct owners, cache policy Shared/Isolated); `launcher::ownership_tests::content::concurrent_loads_share_code_but_keep_owner_and_fuel` (bytecode and CID loads, two owners, equal compiled range, epoch retirement). Host: `tests/policy_cell/stock.rs::login_commits_only_policy_selected_execution` `shared` boot logs in Alice twice and Bob once concurrently over one Host, loads identical bytecode, checks distinct instance IDs and Bob lacking `Stat`; `tests/pid0_e2e/owner.rs::rust_pid0_policy_owner_same_key` exercises authenticated owner execution. | Proven (native attribution/cache + Host login policy path) |
| 4a | An instance ID is available to the successful caller independently of the owning Process handle. | `Executor.spawn` result adds `instanceId` alongside `process` (`capnp/system.capnp:193-206`); `CellInstanceId` canonical form/validation/legacy absence (`crates/rpc/src/cell_instance_id.rs`); `launcher_compat_tests.rs` legacy absent and malformed tests; `launch()`/`read_handoff` compare wire ID to lifecycle ID; `legacy_execution...` copies ID by text then drops Process; `content_loaded_executor...` checks ID after cleanup. | Proven |
| 4b | An ID can be handed off without transferring authority; an old ID never targets a replacement after exit, reuse or Host restart. | `doc/api/wasm-guest.md:276-291` specifies copy semantics, fresh OS entropy per execution, stale-ID prohibition and legacy absence. `replacement_generations_and_restarted_launchers_get_distinct_instance_ids` runs two launcher processes with two generations each and asserts 12 distinct IDs (PID0 + children). `crates/rpc/src/outbound.rs::origin_lookup_copies_only_live_identities_across_registries` checks closed/retired origins resolve to `None` and replacement IDs differ. There is no production API that accepts a `CellInstanceId` to target a Cell; process listing/recovery and stale lookup belong to #927–#928. | Proven for uniqueness and current surface; stale lookup intentionally deferred to #927–#928 |
| 4c | Preserve existing Process ownership, final-release and independent sibling behavior. | `rpc_handoff...` transfers Alice's Process to `RemoteProcessOwner`, drops original and grants, verifies child stays alive, final release triggers termination and cleanup 137; sibling and own-grant children stay alive independently. `delegated_images...` checks sealing and stale epoch cleanup. `retained_process...` carries retained and sibling children across policy replacement and rotation, drops retained first, verifies sibling remains running, then checks cleanup owners. `tests/remote_executor/lifetimes.rs::distributed_process_ownership` covers retained/shared/stream-only/abrupt disconnect remotely (#1058 fixture). | Proven locally; #1058 remote fixture provides Process lifetime evidence |
| 5a | Replacing Alice's login credential under #925 preserves her UserId. | `crates/authority/src/terminal/tests/user.rs::rotation_preserves_user_and_retires_old_sessions`; `launcher::ownership_tests::terminal_binds...` (credential 4→6 for Alice, 3 reassigned to Bob, denied key changes); `tests/policy_cell/acceptance.rs::replacement_credential_keeps_identity`; `retained_process...` (new credential 6 spawns with original Alice `UserId`; reassigned credential 3 gets Bob). | Proven |
| 5b | An Anchor stand-in retaining the Process cannot change administrative ownership. | `delegation::rpc_handoff...` uses `RemoteProcessOwner` anchor stand-in and checks owner through cleanup; `retained_process...` keeps Alice child through a stand-in across epoch/credential/policy replacement and checks cleanup identity `(instance_id, Some(alice), None)` while the sibling retains Bob. `tests/fixtures/remote-executor/src/delegation.rs` and `tests/remote_executor.rs::package_supervisor_delegation` provide #1059 Anchor stand-in delegation evidence (legacy grant path, no owner field). | Proven locally; #1059 fixture gives stand-in delegation evidence without #926 owner |
| 5c | Use #1058 and #1059 as fixture evidence; establish the boundary before #1060 integrates long-lived ownership. | #1058: `tests/remote_executor.rs` authenticated remote spawn/callback, `tests/remote_executor/lifetimes.rs` distributed Process ownership. #1059: `package_bound_supervisor` and `package_supervisor_delegation` plus `tests/fixtures/remote-executor/README.md`. #1060 remains open and has no merged long-lived Anchor implementation. | Fixture evidence Proven; #1060 integration intentionally deferred |
| 6 | Include attribution evidence in the joint Daybreak review tracked in #924. | #924 and #926 remain open; no review record with reviewed revision, scope and disposition is present. #1181 explicitly left #926 open for the joint review. | Missing (review gate, not code) |

## Deliverable matrix

| Deliverable | Sources and evidence | Status |
| --- | --- | --- |
| Bind administrative ownership at trusted executor issuance, including `Runtime.load` and image-bound executor creation. | `src/launcher_issuance.rs:148-168,222-272`; `crates/authority/src/execution.rs:39-108`; `src/launcher.rs:145-152,370-414`; `src/launcher_content.rs:61-79`; policy Cell wiring in `src/kernel/registration.rs:48-108` and stock PID0 ceiling `std/kernel/src/policy.rs:125-130`; owner policy Runtime request `std/owner-policy/src/lib.rs:41-64`. Tests: `terminal_binds...`, `owner_runtime...`, `delegated_images...`, `independent_grants...`, `launcher::ownership_tests::content::concurrent_loads...`, `content_loaded_executor...`, `tests/policy_cell/stock.rs`, `tests/pid0_e2e/owner.rs`. | Proven |
| Record opaque instance ID, administrative owner, and authoritative parentage where available. | Instance ID generated at registration (`crates/rpc/src/outbound.rs:315-344`), retained by `CellEffects` (`crates/rpc/src/outbound.rs:410-420`), attached to lifecycle and returned (`src/launcher.rs:881-882,925-933`). Owner and parent copied into `OwnedChildLifecycle` (`src/launcher.rs:452-472,701-737`). Parentage resolves only live local `InvocationOrigin` through weak directory (`crates/rpc/src/outbound.rs:364-369`); retired/unknown/remote gives None. Tests: `guest_spawn...`, `delegated_images...`, `generation_probe` parent equality, `origin_lookup...`. Production readers are absent and explicitly marked: `expect(dead_code, reason = "no production attribution reader yet")` / parentage reader yet (`src/launcher.rs:457,463`). | Recording Proven; production read/listing API intentionally deferred to #927–#928 |
| Make the ID available to the successful caller independently of the owning Process handle. | `capnp/system.capnp:193-206`; `crates/rpc/src/cell_instance_id.rs`; `src/launcher.rs:925-942`; tests `launcher_compat_tests.rs`, `launch`/`read_handoff`, `legacy_execution...`, `content_loaded_executor...`. | Proven |
| Document uniqueness, stale lookup and Host restart behavior. | `doc/api/wasm-guest.md:276-291` (32 bytes OS entropy, probabilistic uniqueness, entropy-failure spawn failure, no failed/cancelled ID, stale ID prohibition, legacy absence, canonical text); `doc/outbound-rpc-lifecycle.md:31-43` (parentage, cleanup retention, owner vs parent vs Process transfer); `doc/capabilities.md:488-492` (grant owner, delegation, epoch and Process lifetime semantics). | Proven; stale lookup contract must be enforced when #927–#928 adds a directory |
| Actual production path status. | Stock PID0 registers `general` execution ceiling for `/boot/auth.wasm` (`std/kernel/src/policy.rs:125-130`); owner policy is the explicit development mount and requests Runtime only for verified owner (`std/owner-policy/src/lib.rs:41-64`; `doc/capabilities.md:534-565`). Installed FHS inventory and CLI admission remain unchanged (#1185 notes); `ww run` still uses legacy `command.executor` grants (`src/cli/run_cmd.rs`, `std/kernel/src/command.rs`). #925 and #1152 remain open for CLI/policy cutover. | Mechanism Proven; stock CLI admission intentionally deferred to #1152 |

## Focused regression tests added in this change

Only test evidence and changelog changed; no production behavior or command path
changed.

- `launcher::ownership_tests::retained_process_keeps_attribution_across_policy_replacement_and_rotation`
  (`src/launcher_ownership_tests.rs:313`): generation 0 issues general Runtime
  grants to Alice and Bob; Alice's child is transferred to `RemoteProcessOwner`
  and Bob keeps a direct sibling Process; epoch advances to generation 1 with a
  replacement policy that rotates Alice's credential 3→6, reassigns 3 to Bob,
  removes 4 and changes the execution ceiling to an image-bound Executor.
  Existing grants become `StaleEpoch`; the retained child and sibling stay
  `Running`; final release terminates the retained child with 137 and cleanup
  keeps `(instance_id, Some(alice), None)`; the sibling remains running until
  its own release and cleans with Bob.
- `launcher::content_tests::content_loaded_executor_preserves_ownership_and_instance_id`
  (`src/launcher_content_tests.rs:272`): `Runtime.load` through both
  `Executable::Cid` and `Executable::Unixfs` returns an Executor whose spawn
  observes the grant owner, whose returned `CellInstanceId` matches lifecycle
  identity, and whose cleanup retains owner and ID. This adds UnixFS-path and
  ID/cleanup coverage beyond the existing
  `launcher::ownership_tests::content::concurrent_loads_share_code_but_keep_owner_and_fuel`
  bytecode/CID attribution test.

## Test-suite map

- `launcher::ownership_tests` contains the new
  `retained_process_keeps_attribution_across_policy_replacement_and_rotation`
  test, the existing delegation and parent-wire-ID tests, and the
  `launcher::ownership_tests::content::*` lifecycle cases. `generation_probe`
  is an ignored subprocess fixture invoked by the instance-identity test;
  `owner_runtime_is_per_login_and_retires_with_the_epoch` is ignored unless
  `make owner-policy` has produced `target/owner-policy.wasm`.
- `launcher::content_tests` contains the new
  `content_loaded_executor_preserves_ownership_and_instance_id` test and the
  existing content identity/pipeline test. The two-loopback-peer Kubo case is
  ignored locally and runs in hosted WASI P3 component tests.
- `tests/test_owner_policy.py` runs the registration-ceiling test,
  `terminal_binds_each_launch_to_the_current_policy_decision`,
  `owner_runtime_is_per_login_and_retires_with_the_epoch`, the stock policy
  Cell execution case and the stock-PID0 owner-policy/Kubo cases.

## Validation performed

Pinned native-P3 toolchain: Rust `nightly-2026-08-30` with `rust-src`,
WASI SDK 34.0 and `wasm-tools 1.258.0`. The SDK and wasm-tools were extracted
under `~/.cache/ww-native-p3`; the repository build procedure remained
unchanged.

- `make authority-probe`: built and validated
  `target/authority-probe/wasm32-wasip3/release/authority_probe.wasm` with
  19 allowed imports.
- `cargo test --locked -p ww --lib launcher::ownership_tests -- --test-threads=1`:
  14 passed, 2 ignored. This includes the new
  `retained_process_keeps_attribution_across_policy_replacement_and_rotation`
  and the previously unvalidated
  `delegation::guest_spawn_uses_the_parent_wire_id_until_cleanup_after_parent_exit`.
- `cargo test --locked -p ww --lib launcher::content_tests -- --test-threads=1`:
  2 passed, 1 ignored (two-loopback-peer Kubo fixture). This includes the new
  `content_loaded_executor_preserves_ownership_and_instance_id`.
- `make owner-policy` then
  `cargo test --locked -p ww --lib launcher::ownership_tests::owner_runtime_is_per_login_and_retires_with_the_epoch -- --ignored --exact --nocapture`:
  passed.
- `cargo fmt --all -- --check` and `git diff --check`: passed.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: passed.
- Hosted Fast CI for audit revision `9a37c97c`, synchronized heads
  `3ceb5161`, `8b5ad428`, `3c2e54d1`, `f01da325`, `a32d1e36` and `ca56ffb2`
  completed successfully. All required checks passed, including Check
  formatting, Clippy, Fast Rust tests, WASI P3 component tests, lockfiles,
  architecture map, changelog, fuzz corpus and standalone standard library.
  The WASI P3 job includes the isolated-Kubo Runtime and stock-PID0
  owner-policy steps. The final synchronized head must also be green and
  mergeable before merge; record its final conclusion in PR #1282 and #926.

Not validated locally: the full `tests/test_owner_policy.py` stock-PID0 and
disposable-Kubo workflow, `make remote-executor-probes`, the ignored two-peer
Kubo content fixture, and the physical two-Host administrative attribution
path. Hosted Fast Rust tests cover the owner-policy and isolated-Kubo Runtime
steps on the PR head.

## Recommendation

No substantive implementation defect or architectural conflict was found.
Current `origin/master` satisfies the implementation and automated-evidence
requirements of #926 under the preserved ownership model. Recommend closing
#926 only after the joint Daybreak review in #924 records the attribution
evidence required by acceptance criterion 6. Remaining work is outside #926:
#927–#928 process directory/stale-ID lookup and coverage, #1152 CLI admission
cutover, #1060 Anchor integration, and optional physical multi-Host
administrative-attribution qualification beyond the in-memory two-party RPC
tests and the #1058/#1059 fixtures.
