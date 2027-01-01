# R3 multi-user authorization closeout

## Target and scope

This record reconciles [#924](https://github.com/wetware/ww/issues/924),
[#925](https://github.com/wetware/ww/issues/925),
[#926](https://github.com/wetware/ww/issues/926) and
[#1113](https://github.com/wetware/ww/issues/1113) against
`origin/glia/first-command` at
`ec0aabd8a164a94ea44896c1b7381f3907f77112` plus the restricted-lending test
and documentation in this change. Pending
[#1455](https://github.com/wetware/ww/pull/1455) was checked at
`7a415457f74d02de75308d64ecf81ad6143a5012` with the same change cherry-picked
as `d737c9c9`.

Prior qualification evidence from
[#1197](https://github.com/wetware/ww/pull/1197),
[#1398](https://github.com/wetware/ww/pull/1398),
[#1427](https://github.com/wetware/ww/pull/1427),
[#1451](https://github.com/wetware/ww/pull/1451) and the
[#926 ownership audit](926-executor-ownership-qualification.md) remains
applicable where the authorization, Terminal, recovery and ownership paths
did not change. Fresh runs used disposable homes, effective FHS roots, test
PID0, the policy Cell and an isolated Kubo. Workspace-local logs are under
`.context/closeout-*.log` and `.context/closeout-recovery/`.

The separate joint Daybreak review tracked in #924 was not started. #927,
#928 and #929 remain open delivery cards. No issue was edited or closed.

## #925 acceptance matrix

| Criterion | Evidence | Result |
| --- | --- | --- |
| Default `~/.ww/identity` serves `ww boot` and CLI login. A personal Host admits its owner with that key. A system daemon uses its own account identity and another local user receives only policy grants. | Fresh `rust_pid0_policy_owner_same_key`, `rust_pid0_policy_requires_bound_proof`, `rust_pid0_policy_absent_disables_terminal`, whiteout restore and online profile resolution in `tests/test_owner_policy.py`; #1151 evidence. | Validated for disposable homes modelling daemon and caller principals. Separate real Unix accounts were not provisioned. |
| Separate ephemeral CLI transport identity, authenticated Host pin before signer presentation, Host-and-service-bound proof (#1163), private keys outside Cell mounts, optional alternate credentials and Host profiles. | Fresh owner tests and `stock_auth::rust_pid0_policy_live_replacement_cli_two_users` with alternate credential, explicit profile, direct multiaddr, wrong pin and writable profile controls; policy Cell login checks. | Validated. |
| Enrollment and migration documentation; ordinary `ww run` admission uses the user Terminal and active policy; denial does not try another grant or login path; explicit delegation is preserved. | `doc/capabilities.md#sharing-a-host-and-rotating-credentials`; fresh Bob execution denial without fallback; policy Cell delegated and returned-leaf checks; #1152 scope note. | Validated for the tested admission path. Broader packaging remains with #1152. |
| Two distinct users, two credentials for one user, rotation and removal through native CLI and running Host; unknown keys, invalid policy and unavailable policy fail closed. | Fresh 14-case `tests/test_owner_policy.py`, 12-case `policy_cell` suite and focused ownership tests. | Validated. |
| Different capability sets and narrower access to a shared service, including direct and delegated calls. | Fresh `acceptance::users_share_service_and_delegate_only_their_rights`, `stock::login_commits_only_policy_selected_execution` and `rust_pid0_policy_live_replacement_cli_two_users`. | Validated. |
| Replace the active policy during login; stale results cannot commit; old epoch references including delegated ones fail; fresh auth reflects added and removed rights; removed credentials cannot log in again. | Fresh five 48-client recovery schedules, `acceptance::epoch_change_during_policy_rpc_rejects_the_result`, `losing_attempts_cannot_activate_after_policy_returns`, and live signed replacement with pending login. | Validated. |
| Qualify concurrent recovery in #1113 and record the joint review in #924. | #1113 measurements are recorded below and in prior evidence; the joint review has not started. | Open at the #924 review gate. |

## #926 acceptance matrix

| Criterion | Evidence | Result |
| --- | --- | --- |
| Trusted executor issuance binds administrative ownership, including `Runtime.load`, image-bound Executors, delegated spawn, RPC transit, attenuation and returned capabilities; untrusted arguments or child Membranes cannot reassign it. | Fresh `launcher::ownership_tests::terminal_binds_each_launch_to_the_current_policy_decision`, `independent_grants_share_compilation_and_preserve_attribution`, `retained_process_keeps_attribution_across_policy_replacement_and_rotation`, `delegation` cases, `launcher::content_tests::content_loaded_executor_preserves_ownership_and_instance_id`; #1282 audit. | Validated locally. |
| Two accounts use the same compiled image and share compilation/cache work while attribution stays distinct. | Fresh ownership content tests and `stock::login_commits_only_policy_selected_execution` shared mode; #1282 evidence. | Validated. |
| Credential rotation preserves `UserId`; an Anchor stand-in retaining a Process cannot change administrative ownership; Process release and independent siblings keep their semantics. | Fresh `retained_process_keeps_attribution...`, `terminal_binds...` and `generation_probe`; #1058/#1059 fixture evidence from #1282/#1427. | Validated locally. Physical cross-machine attribution was not observed here. |
| Instance ID handoff does not transfer authority and an old ID never targets a replacement after exit, reuse or Host restart. | Fresh `replacement_generations_and_restarted_launchers_get_distinct_instance_ids` and `content_loaded_executor_preserves_ownership_and_instance_id`; directory lookup remains deferred. | Validated for uniqueness and handoff. Stale-ID lookup and process directory remain #927–#928. |
| Preserve a path for restricted remote Native Cell lending through a replacement policy. | New `native::lending_tests::restricted_policy_lends_one_direct_container_and_withholds_other_authority` and `restricted_policy_separates_container_and_wasm_runtimes`, passing on `ec0aabd8` and `7a415457`; documentation in `doc/native-cells.md`. | Validated for exact direct and runtime issuance, per-user withholding, host route/image/limit checks, pending inactivity and epoch retirement. These tests use an unreachable supervisor double and launch no container. |
| Include attribution evidence in the joint Daybreak review tracked in #924. | Review not started. | Open at the #924 review gate. |

## #1113 acceptance matrix

The recovery harness and its policy Cell fixture were unchanged between the
#1427 convergent tree and this target. Fresh runs on this target used the
same debug policy Cell probes and 48 clients per schedule. Each run started
with one session for the removed credential, 24 sessions for one surviving
credential and 23 for the other, plus a pending old-epoch login.

| Schedule | Peak attempts in 1 s / 100 ms | Grants | Denied | Overloaded / disconnected / timeouts | Ready (ms) | Retired checks (ms) | p50 / p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Staged | 48 / 48 | 47 | 1 | 0 / 0 / 0 | 1165 | 19.4 | 111.4 / 125.9 |
| Synchronized | 48 / 48 | 47 | 1 | 0 / 0 / 0 | 1461 | 21.5 | 108.8 / 124.0 |
| On demand | 11 / 2 | 47 | 1 | 0 / 0 / 0 | 1190 | 20.1 | 2305.5 / 4407.0 |
| Bounded | 48 / 38 | 47 | 1 | 0 / 0 / 0 | 1225 | 20.6 | 66.5 / 124.3 |
| Jittered | 38 / 6 | 47 | 1 | 0 / 0 / 0 | 1219 | 16.1 | 780.5 / 1397.7 |

Each schedule accepted and delivered 49 streams before recovery and 97
afterward. Pending and reserved pending counters returned to zero; the
largest queue high-water mark was 30 in the synchronized schedule. No queue
overflow, eviction, expiration or stale delivery occurred. The removed key
was denied before and after fresh grants. Direct and delegated stale
references failed, key 5 lost write authority, key 6 gained `Stat` and write
authority, and the pending login did not commit across retirement. The
in-process late-reply race test also passed.

These are one sample per schedule from a debug build on macOS 27.3.1 ARM64
with Rust 1.99.1 and a shared local compilation cache. Readiness timing
differs from the recorded #1427 run; these numbers establish observed
behavior on this tree only. The reproducible procedure, admission limits and
the risk of correlated retries across Hosts following the same Stem remain
in `tests/fixtures/policy-cell/recovery.md`,
`tests/fixtures/policy-cell/admission.md` and `doc/capabilities.md`. No
automatic retry policy or operation replay is defined.

## #924 status

| Item | Status |
| --- | --- |
| #925 functional criteria | Validated above; held for the joint review. |
| #926 functional criteria | Validated above; held for the joint review. |
| #927 scoped process directory and `ww ps` | Open; not implemented here. |
| #928 late inspection, termination and lost-handle recovery | Open; not implemented here. |
| #929 authenticated Glia shell integration | Open; Glia policy services are separate work. |
| Joint Daybreak blue-team review | Outstanding; not started here. |

#924 therefore remains open.

## Validation performed

- `python3 -B tests/test_owner_policy.py`: 14 cases passed (3 library, 2
  policy Cell stock, 8 offline `pid0_e2e` and 1 online Kubo case).
- `cargo test --locked --offline -p ww --test policy_cell -- --include-ignored --test-threads=1`:
  12 passed.
- Native library filters for simulated driver, vectors, issuance,
  registration and the focused ownership tests: 31 passed, 1 ignored.
- `launcher::ownership_tests` and `launcher::content_tests`: 16 active cases
  passed after building `make authority-probe`; the opt-in
  `owner_runtime_is_per_login_and_retires_with_the_epoch` passed with
  `--ignored`; `kubo_peer_cold_warm_and_unavailable` remained ignored because
  its offline Kubo repository was not provisioned.
- `cargo test --locked --offline -p ww --features native-cells --lib -- native::lending_tests`:
  2 passed on `ec0aabd8` plus this change and on `7a415457` plus the
  cherry-picked change.
- `cargo test --locked --offline -p wetware-authority --lib -- losing_attempts_cannot_activate_after_policy_returns`:
  1 passed.
- `cargo test --locked --offline -p ww --features native-cells --lib -- native::`
  on the #1455 cherry-pick: 12 passed, 4 ignored, including the profile
  rejection test and both restricted-lending tests.
- `cargo fmt --all -- --check` and native-cell library/test Clippy with
  `-D warnings` passed.
- Five 48-client recovery schedules passed as tabulated above.

## Remaining limits

- The joint Daybreak review under #924 is outstanding and blocks reliance on
  #925/#926 for administrative recovery.
- #927–#929 are open. Operator process directory, termination observation and
  Glia shell recovery are not implemented here.
- Disposable homes model daemon and caller principals; separate real Unix
  accounts and system daemon activation were not provisioned.
- Physical cross-machine administrative attribution was not observed. Local
  two-process loopback and two-party RPC evidence is recorded above and in
  #1282/#1427.
- Live restricted Native Cell execution is recorded below for the single
  Alpine observer fixture on macOS ARM64 loopback with two principals. Other
  images, Linux-hosted campaigns, physical multi-Host operation and production
  isolation or activation remain unqualified; the owner-policy ARM64 launch
  baseline from #1451 remains the broader backend evidence.
- #1455 was pending at this qualification target. The compatibility check
  used a local cherry-pick; final merge order may move the documentation
  context.
- Production release, deployment and Glia policy services remain outside
  this scope.

## Live restricted Native Cell qualification · 2027-01-01

Follow-up target: `origin/glia/first-command` at
`98b6fc54c21aec516601cb5beadbba55ec0cadec` (includes #1455, #1457 and #1465). No production code changed in
this follow-up. The Rust replacement-policy fixture gained the `native` and
`native-swapped` modes, and the stock Host test
`stock_auth::rust_pid0_native_restricted_two_principals` now demonstrates
actual execution through two independently authenticated principals.

Pins used by the disposable live profiles:

| Input | Pin |
| --- | --- |
| Supervisor | `9d0ea70e8a72b8eb2ced94b7caca49220ef1fe570cf38264a9b9cffbe6003995` |
| Adapter | `7fea0acdcc51102ba285a24675bfcd13239f537af6bdb8361730de3f813a9c54` |
| Observer Alpine inventory | `a83b550f61659acf32656a5c45df7fa2bcbc2fd949e904778f59a960aa956efd` |
| Observer initramfs | `08afccc3a3f9a21fa609b4d59bdddd90c3d1dda7762aa34d1934ded4665093f7` / `86f202a2263b57c4f46616a15cb96868b52ab4c14b182ab986fedd28faa48813` |
| Alpine store archive | `c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c` |

Both routes booted one stock Host with the replacement policy at
`/boot/auth.wasm`, signed IPNS layer replacement from mode `native` to
`native-swapped`, isolated offline Kubo, disposable identities and observer
Alpine assets. The Host binary was built from this target worktree with
`native-cells`; per-run hashes and raw receipts are workspace-local under
`.context/tmp/restricted-native-live/{direct,runtime}`.

| Route | Observed behavior |
| --- | --- |
| `direct` | Generation 0 admitted Alice with `command.executor` and denied Bob with `session lacks execution authority`; denied key 6 at login and produced no receipt for denials. Alice executed through `ww run --container` with exact stdout and stderr and exit 23; the receipt owner matched canonical `user(1)` (`8a88e3…`). Signed replacement retired the held grant and sessions, denied removed key 3, left key 4 authenticated without execution, and admitted Bob. Bob executed with owner `user(2)` (`813977…`), exit 23, distinct instance ID and complete cleanup. |
| `runtime` | Generation 0 gave Alice a container-only Runtime (Wasm load remained outside the grant), denied Bob execution and key 6 login. Alice executed through `ww run --container` with exact streams, exit 23 and owner `user(1)`. Signed replacement retired the held grant and sessions, removed key 3, left key 4 session-only, and admitted Bob with a container-only Runtime. Bob executed with owner `user(2)`, exact streams, exit 23, distinct instance ID and complete cleanup. |

For both routes every successful receipt contained the ordered events
`reserved`, `dispatch`, `admitted`, `private-wait`, `output-complete`,
`reaped`, `released`; `private-wait` was 23 and `output-complete` was true.
Observer consoles recorded `cleanup_verified:true`, observed activity, and a
final `ww-observe processes=0 cgroups=0 mounts=0 state=0` census. No
`.guest-*` lease or `vzlauncher`/VM helper remained before or after either run.
Validation on this follow-up also included the 12-case `policy_cell` suite
(with `--include-ignored`), formatting, and native-cell Clippy checks. The
separate #924 joint review and #927–#929 remain open; no activation, release
or production installation ran.

## Runtime.pull acquisition qualification · 2027-01-02

Target: landed Runtime.pull implementation at
`b2d827632650250bbdcc74c40a10ddd68463f6af` (merge of #1470; tree identical to
candidate `4e5ad5a821e0f56a86e9ee1bdd36225a68709740`, which is
`b751ad17a628683b0affc2025b5cfdbd96dcf4c5` plus Kubo 0.43.2 fixture
alignment). The live matrix passed with verified Kubo 0.43.2 on `4e5ad5a8`
and on the equivalent merged baseline
`4c0724793864b11b2ef9896950b1f15d7c6fe505` (`b751ad17` + `713de4dc`; the only
Rust source difference is unrelated installation tests), and earlier on
`b751ad17`; focused non-VM checks were repeated on `4e5ad5a8`. This supersedes the stopped
`ContainerStore` acquisition candidate and incorporates the Maintainer's
portable OCI root decision (root index CID as portable identity, Host-selected
manifest preserved separately). The prior `1942d38e` matrix remains preserved
locally at branch `qualification/runtime-pull-1942d38e` and workspace
directory `.context/tmp/runtime-pull-live-1942d38e/`. The revised architecture removes the
independent store capability: `Runtime.pull` acquires and verifies Wasm or OCI
content without preparing or executing it, while `Runtime.load` and
`Executor.spawn` retain their separate authority boundaries. The earlier
four-profile result remains workspace-local historical evidence only and was
not opened as a PR. This qualification follow-up changes only the Rust policy
fixture, live tests and documentation; no production code changed here.

The replacement-policy fixture gained `pull`, `pull-swapped`, `native-pull`
and `native-swapped-pull` modes. The ignored tests in
`tests/pid0_e2e/auth/runtime_pull.rs` used the same observer Alpine pins
recorded above, isolated offline Kubo, disposable identities and signed IPNS
policy replacement. The OCI fixture is a multi-platform flat index listing an
unselected `linux/amd64` manifest and a selected `linux/arm64` manifest; only
the selected branch's blobs exist in Kubo, so successful acquisition also
proves only that branch was retrieved.

On `b751ad17`, exact prepared container loads also asserted
`LoadOutcome.loaded.resolvedContainer` with selected manifest and platform,
while `LoadOutcome.loaded.executableCid`, `Executor.executableCid` and a
`withLimits(single_use)` derived Executor remained manifest-bound. A raw
`Runtime.load` using `Executable.containerRoot` was rejected by the prepared
Runtime. The stock Wasm load asserted it omitted `resolvedContainer` while
retaining its executable identity and source file. Reservation receipts
asserted `manifest`, `manifest_cid`, `executable_cid` and `platform` alongside
the canonical owner for both live and epoch-terminated Processes.
Portable-root loads and direct root grants remain disabled.

| Profile | Observed behavior |
| --- | --- |
| `stock` | The stock owner session exposed `Runtime` without an Executor. Local `ww pull` of `/ipfs/<root>/bin/status.wasm` printed the selected source file and raw content identity; remote `ww pull --host office` returned identical metadata. Local `ww pull --container /ipfs/<layout>` wrote and verified the complete private layout with the expected `Layout:` path; remote `ww pull --host office --container` returned the pinned reference, distinct portable `Root CID` (`bafkreiedt5j...`), selected `Manifest CID` (`bafkreidvqog...`), `Manifest: sha256:75838d0f...`, `linux/arm64`, `Downloaded: 2122 bytes` and no Host path. The Host layout contained the selected manifest with no `.ww-oci-partial` object, the Host tracing path recorded verified file and container acquisitions, and local owner Wasm execution still succeeded. |
| `pull` | A restricted policy with no prepared native profile issued only a `Runtime` with `acquireWasm`/`acquireContainers` to Alice's keys. Alice pulled both a Wasm file (matching local metadata) and an OCI layout through the Host; Bob and unknown key 6 were denied, with Bob unable to pull because his session had no Runtime. Alice's pull Runtime failed `ww run --container`, confirming acquisition granted no execution. Epoch retirement invalidated the held Runtime and session and removed key 3. After replacement, key 4 had fresh authentication without Runtime and remained denied for both pulls and execution; Bob obtained the pull Runtime, acquired the same container with identical distinct root and manifest CIDs and cache reuse (`Downloaded: 521 bytes`, `Reused: 1601 bytes`) and pulled the file with identical metadata. |
| `runtime+pull` | Gen0 Alice received an exact prepared container `Runtime` without acquisition flags; Bob received a pull `Runtime` with `containers.any`/`acquireContainers`. Alice was denied remote container acquisition (`container acquisition denied`); Bob acquired the OCI layout with the expected manifest/platform and tracing. Epoch retirement invalidated the old executor, sessions and Bob's pull Runtime. A waiting Process held through Alice's old UserTerminal connection terminated under normal lifetime semantics with receipt order `reserved`, `dispatch`, `admitted`, `termination-request`, `private-wait: 137`, `output-complete: true`, `reaped`, `released`, original `user(1)` owner/manifest and verified cleanup. Gen1 rotated Alice obtained the pull Runtime and reused the cached container (`521`/`1601` bytes) with both root and selected manifest CIDs preserved; Bob received the exact prepared grant, was denied remote acquisition, and executed the container through `Runtime` with exact streams, exit 23, owner `user(2)`, distinct instance ID and complete cleanup. Exactly two receipts remained. |
| `direct+pull` | Same independent role and swap coverage over the prepared direct route: Gen0 Alice received `command.executor` without Runtime and was denied pull because the session lacked Runtime; Bob received the pull Runtime, acquired the layout, and was denied execution. Gen1 rotated Alice received the pull Runtime and reused the cache (`521`/`1601` bytes) with both root and selected manifest CIDs preserved while remaining denied execution; Bob received `command.executor`, was denied pull because the session lacked Runtime, and executed the container with exact streams, exit 23, owner `user(2)`, distinct instance ID and complete cleanup. |

On the runtime-hosted prepared route, `Rights::restrict` currently keeps the
configured prepared allocation when a Runtime requests `containers.any` with
`acquireContainers`. Thus a runtime-route `Runtime.pull` grant can also retain
that prepared execution allocation; a direct-route pull Runtime has no prepared
Runtime allocation. This matches the ratified statement that an independently
delegable pull-only authority is not required, and the live tests do not claim
execution denial for the runtime-route pull role. If a future policy needs
pull-only on a runtime-hosted prepared route, that boundary must be decided
separately rather than inferred from `ContainerStore`.

San Francisco confirmed the same retained-Process contract as before:
old-generation `UserTerminal` retirement closes admitted connections, so a
Process exported only on that connection terminates by normal ownership loss.
The in-process
`launcher::ownership_tests::retained_process_keeps_attribution_across_policy_replacement_and_rotation`
test passed and covers Host-side anchored retained-capability ownership across
epoch, credential and policy changes. The new
`launcher::issuance::tests::runtime_pull_attributes_acquisition_to_committed_owner`
test captured the canonical committed-owner tracing field on `Runtime.pull`.

Workspace-local raw evidence is preserved under
`.context/tmp/runtime-pull-live-4e5ad5a8/` (exact landed tree with Kubo
0.43.2), `.context/tmp/runtime-pull-live-merged/` (Kubo 0.43.2 merged baseline
`4c072479`), `.context/tmp/runtime-pull-live-b751ad17/` (`b751ad17`) and
`.context/tmp/runtime-pull-live-1942d38e/`. Each directory contains the four
profile logs, `results.json`, `processes.txt` and per-profile state. The
disposable runner reported no pre-existing or residual `vzlauncher`/VM helper
before or after teardown.

Validation on the qualification revision:

- `cargo fmt --all -- --check` passed.
- `cargo clippy --locked --offline -p ww --all-targets --features native-cells,native-pull -- -D warnings` passed.
- `cargo test --locked --offline -p ww --test policy_cell -- --include-ignored --test-threads=1` passed all 12 cases.
- Native-cell library tests passed: `native::lending_tests` (2),
  `runtime_pull` filter (3, including sealed/committed `Runtime.pull` owner
  attribution), `container_pull` filter (2), the portable-root regression
  `portable_root_cannot_replace_the_prepared_direct_binding` (1), the portable
  identity/descendant receipt regression
  `portable_identity_stays_with_each_grant_and_its_descendants` (1), and the
  in-process retained Process attribution test (1).
- `cargo test --locked --offline -p ww --test pid0_e2e --no-run` passed for
  both `native-cells,native-pull` and default feature sets.
- PID0 and both policy components were rebuilt from the revised Cap'n Proto
  schema before the four-profile live runner passed all profiles. On exact
  `4e5ad5a8` and the merged baseline, the verified Kubo was
  `/opt/homebrew/bin/ipfs` 0.43.2.
- Live reproduction follows `tests/fixtures/policy-cell/README.md`: rebuild
  components, provide isolated Kubo/observer profiles, then run the four
  ignored `stock_auth::runtime_pull` tests with
  `--features native-cells,native-pull`.

Prospective cache-management and lazy-preparation requirements are tracked
separately in [the Runtime acquisition design](../designs/runtime-pull.md#subsequent-work).
