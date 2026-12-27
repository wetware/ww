# Landed #1101 acceptance reconciliation

This record reconciles the #1101 collection and pipeline acceptance inventory
with the checker and executable compiler capabilities landed in
`glia/first-command` at `7b268e45d65cc4caa8305b3cc633229f828d32cb` (including landed PR #1319 observation, #1325 bounded snapshot evidence, #1320 CI workflow and #1328 unified WAT driver work).
It changes qualification records only; fixture bytes, schemes, prelude,
ordinary bootstrap, compiler ABI, authority and existing installations are
untouched. The disposable installed replay below uses the retained signed
development package built from revision
`0b793afa8c0a9ca20c31e2f0f979481052065247` (parent `b015480f`, landed lowering
tree); it is not a rebuild of the later checker-only additions in the current
integration base.

## Landed capability matrix

| Corpus / layer | Landed state | What is proven | Remaining boundary |
|---|---|---|---|
| Reference expectations (`pipeline/reference.tsv`, 30 rows) | Landed, structural | `python3 doc/glia/library/collections/validate.py` and `python3 doc/glia/library/validate.py` pass | Derived without running compiler/runtime |
| Collection checker (33 cases, Full + Guarded) | **Checked**, landed | Landed `bandung_collection_probes_match_checker_verdicts` passes 33/33 cases (18 `checked`, 11 `Mismatch`, 3 `Conflict`, 1 `NotCallable` per planner; 36 checked verdict runs, 30 rejection runs). Historical 32/33 at `66f86cf0` and composition `1aa03423` remain separately recorded | Checker verdicts only; no lowering/execution claim for List/Map/Fold cases |
| Collection executable positives (18 cases) | **Blocked** for List/Map/Fold lowering | Checker and observation rows stay explicit; pipe prerequisites are landed | `list-map-lowering`, `list-fold-lowering`, `map-get-update-lowering`, `failure-preservation` remain unimplemented |
| Pipeline probes (4 probes + 2 controls) | **Checked and emitted/executed** through landed lowering | Forward application landed via PR #1288 merge `268f27b1`; `tests/glia/emission/pipe.rs` covers the four probes, reversed scalar control and full `FailTransfer`/`FailCompletion` matrices. Original qualification commit `339a4264` is an ancestor of the landed merge | Formal authenticated installed profile remains blocked |
| Short-circuit lowering/probes | **Checked, emitted and executed** | PR #1292 checker merge `28d3b9c2` and PR #1296 lowering merge `b015480f` are landed; `tests/glia/emission/short_circuit.rs` covers six probes; exact `pipe-short-circuit.glia` compiles/executes in disposable installed replay | Formal authenticated installed profile remains blocked |
| Collection `pipe-chain`, `pipe-order`, `pipe-short-circuit` executable rows | **Blocked as exact inventory observations**; underlying pipe/|| constructs are landed | Prerequisites `forward-application`, `pipe-lowering`, `short-circuit-disjunction` and `short-circuit-lowering` are merged in [blockers.tsv](blockers.tsv); exact `pipe-short-circuit.glia` is emitted/executed in disposable installed replay | No direct harness asserts the exact collection observation strings/outputs; other collection cases still depend on unimplemented lowering |
| Formal installed `collections-v1` rows (18 collection + 6 pipeline) | **Blocked** | Formal status stays blocked by authenticated source-profile selection and release qualification (`installed-library`); no tracked installed claim is changed | Requires approved authenticated source-delivery/profile/installation work |
| Disposable local installed replay on landed package | **Locally qualified** (disposable only) | Signed development package from landed PR #1288/#1296 product tree; 13/13 fixtures (six pipeline probes/controls, exact `pipe-short-circuit.glia`, six short-circuit probes) pass installed file/binary-stdout compile, wasm-tools validation, unchanged adjacent artifact and expected `ww run` stdout; private HOME/Kubo/Host state removed | Not the authenticated `collections-v1` production installed profile; `.context/hello-glia`, user credentials/installations untouched |

## Layer distinctions

- **Checked:** type/effect/declaration verification only. Landed collection
  checker replay: command
  `cargo test -p glia-frontend --test pinned bandung_collection_probes_match_checker_verdicts -- --nocapture`
  passed with `collection probes total=33 checked=36 rejected=30`; both
  planners are exercised by that test.
- **Emitted:** generated production component bytes through landed compiler
  lowering. Pipeline forward-application and Boolean short-circuit emission
  capabilities are landed through PR #1288 (`268f27b1`) and PR #1296
  (`b015480f`); List/Map/Fold/map-literal executable lowering is not landed.
- **Executed:** component/runtime or installed `ww run` behavior. The six
  short-circuit probes, four pipeline probes and controls were executed in the
  original emission harness and rerun through the disposable installed package
  (`13/13` fixtures, expected stdout hex, exit 0, unchanged adjacent artifact).
- **Installed:** formal installation/profile selection. All tracked
  `collections-v1` installed rows remain blocked; disposable landed replay is
  evidence of capability only and does not satisfy the authenticated
  source-profile requirement.

## Evidence

- Landed checker replay command:
  `cargo test -p glia-frontend --test pinned bandung_collection_probes_match_checker_verdicts -- --nocapture`
  passed with `test result: ok. 1 passed; 0 failed` and output
  `collection probes total=33 checked=36 rejected=30` (both planners).
- Disposable installed landed-package replay used the signed development
  package at revision `0b793afa8c0a9ca20c31e2f0f979481052065247` (parent
  `b015480f`, landed #1288/#1296 product tree) in a private disposable
  HOME/Kubo/Host on loopback port 2025; all 13 fixtures printed
  `installed ... stdout=... stderr=[] exit=0` and the run finished with
  `Disposable installed state removed`. Existing user installations,
  credentials and `.context/hello-glia` were untouched.
- Structural validation after reconciliation:
  `python3 doc/glia/library/collections/validate.py` and
  `python3 doc/glia/library/validate.py` both pass.
- Detailed command/run logs are retained in workspace-local qualification
  context and are not required by the structural validators.

## Merged prerequisites recorded in blockers.tsv

- `forward-application`: PR #1284 merge `f6638316`.
- `short-circuit-disjunction`: PR #1292 merge `28d3b9c2` (checker composition
  `1aa03423` remains historical).
- `short-circuit-lowering`: PR #1296 merge `b015480f`.
- `pipe-lowering`: PR #1288 merge `268f27b1`.
- `map-type-literals`: PR #1293 merge `037dccce` with PR #1295 checker stack.
- `immutable-lists`, `option-patterns`, `pinned-declarations`: landed with PR
  #1295 merge `20731af3` checker stack; no executable lowering claim added.
- Active blockers retained: `list-map-lowering`, `list-fold-lowering`,
  `map-get-update-lowering`, `failure-preservation`, and formal
  `installed-library`.
