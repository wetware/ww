# Banjul experimental evidence

The Banjul prototype compiled provisional S-expressions. Its source fixtures, generated commands and RPC traces preserve observed behavior at Wetware revision `4ffccba995dd45ada2438b785aec7f1b8d604b67`. Use the [Glia specification](../README.md) for language requirements.

## Provenance and coverage

The prototype existed as a 72-path untracked overlay on the pinned revision. Checking out the revision alone recovers only its Wetware dependencies. The separate `banjul-4ffccba9` archive contains the overlay, reports, binaries, generated build products, diagnostics, successful runs and negative controls. On the maintainer's machine the archive is under `~/.local/share/wetware/glia-handoffs/`. The main checkout's ignored `.context/evidence/BANJUL-GLIA-864.md` also identifies it.

The archived `SHA256SUMS` has SHA-256 `0669968adadbcb6ea3c9b05277a55bb89cbe86d270599827ca4f87c8872fec6b`. All 222 entries passed verification during consolidation. The repository retains a copy of the [full manifest](banjul-manifest.sha256). The [selection index](selection.tsv) maps each complete file copied for replay to its exact archive member. The two paths on each row identify byte-identical files. Keep the complete archive for the remaining members, including the source overlay and composed RPC binaries.

A second machine-local archive retains additional intermediate logs and the Wasmtime 48.0.1 executable. Its path is `~/conductor/archived/a534c979-2983-4562-b7af-938802e98061/archive.tar.gz`. Its SHA-256 is `87ea3ee9e03f129a51d88a070d9605362bbffb4cf454551b41781e4458df1a26`. The curated handoff supplies the source overlay for replay.

| Experiment | Observation | Limit of the experiment |
|---|---|---|
| Handwritten WAT | The parent wrapped, assembled, loaded and spawned the program. Changing one operand changed stdout from `42` to `48`. Malformed WAT failed with exit 1. | The anonymous core module, optional `glia.print` import and component wrapper were harness interfaces. |
| User-defined higher-order function | `map` applied its callback to two values. Pure and printing callbacks gave stdout `42` and `6742`. Editing the pure input gave `72`. Pinning the printing caller to `!pure` failed before assembly. | Type unification followed acyclic earlier definitions. The backend specialized calls and homogeneous pairs. The wrapper printed the returned integer. |
| Post-spawn input | Each unary command was compiled and loaded once. Separate spawns received `2` and `3`. Pure stdout was `42` and `56`. Printing stdout was `6742` and `7856`. | The wrapper read an ASCII digit. The Glia body received an i32. The [recorded results](traces/runtime-output.json) distinguish child observations from compiler output. |
| Promise pipeline | The guest sent `File.size` to the promised file before the gated `Directory.openFile` reply. The binding reported a pending poll. One resumption returned `42`, `43` or the caller's rejection fallback `-7`. | One fixed filename, one answer slot, host-side binding composition. The prototype used a literal fallback and a numeric rejection tag. The language specifies a typed `Result`. See the [wire trace](traces/pipeline.txt). |
| Serialized object | A Rust mutex held across suspension queued `BoxOffice.status`. Independent `Catalogue.lookup(13)` returned 46 in the same Cell before gate release. Stalling Catalogue made the observer time out. | The mutex implemented object-specific policy. Client reply timing can vary within the required causal order. See the [successful trace](traces/objects.txt) and [timeout control](traces/objects-stalled.txt). |
| One seat | On the same direct BoxOffice reference, A held the seat before waiting. Status observed A's hold and B was refused before payment completed. One authorization and one successful resumption sold the seat to A. | Generated code checked ownership again on resume. A decline leaves the hold in this example. The live run covered approval. Adding the mutex blocked the status observation. See the [seat source](source/seat.glia), [trace](traces/seat.txt) and [timeout control](traces/seat-serialized.txt). |
| Shared map | A Rust producer sent a root CID to three receivers. Granted reads returned `Some(42)` for apple, `None` for plum, and `Unavailable(leaf CID)` for pear. | A two-leaf fixture used in-memory block services on one host. Retention, a general HAMT, and cross-host reads require separate evidence. The [five observation lines](traces/shared-map.txt) come from `.context/shared-map-demo.log`, from the producer root through the pear result. |

The [archived conformance table](source/conformance.json) records the original closed-command expectations. The directly observed [output purity](diagnostics/reject.txt), [state purity](diagnostics/hold-pure.txt) and [malformed WAT](diagnostics/malformed.txt) diagnostics came from independent stderr capture. The parent saw exit 1 and empty stderr at that revision. The old stderr behavior and the exact diagnostic wording have historical scope.

## Replay from the repository

Run the following from the repository root. Wasmtime 47.0.3 can execute the preserved generated command WAT. With the input below the printing callback emits `7` and `8`, then the wrapper emits `56`. The complete stdout is the four bytes `7856`, with exit 0 and empty stderr.

```sh
printf 3 | wasmtime run -S p3 -W component-model-async=y \
  -W component-model-async-stackful=y -W component-model-threading=y \
  doc/glia/evidence/commands/runtime-output.wat
```

The original [core test](core/core-test.mjs) runs under Node. Assemble its two inputs with wasm-tools 1.258.0. The test also checks that re-entry and duplicate completion trap. The fulfillment and rejection payloads exercise the provisional core ABI.

```sh
mkdir -p .context/banjul-core
cp doc/glia/evidence/core/core-test.mjs .context/banjul-core/
for kind in attempt uncaught; do
  wasm-tools parse "doc/glia/evidence/core/$kind.wat" \
    -o ".context/banjul-core/$kind.wasm" || exit 1
done
node .context/banjul-core/core-test.mjs
```

## Replay from the complete archive

Set `HANDOFF` to the complete archive directory. Compare its manifest with the repository copy before restoring the overlay into a new directory.

```sh
cmp doc/glia/evidence/banjul-manifest.sha256 "$HANDOFF/SHA256SUMS"
(cd "$HANDOFF" && shasum -a 256 -c SHA256SUMS)
replay=$(mktemp -d)
git archive 4ffccba995dd45ada2438b785aec7f1b8d604b67 | tar -x -C "$replay"
rsync -a --files-from="$HANDOFF/SOURCE-FILES.txt" "$HANDOFF/" "$replay/"
(cd "$replay" && cargo test --locked --manifest-path spike/glia/frontend/Cargo.toml -- --include-ignored)
```

The archived `README.md` gives the pinned tool requirements and six demo invocations. `spike/glia/REPORT.md` and `spike/shared-map/REPORT.md` identify the implementation, fixture inputs and wire observations. Earlier intermediate handoffs and failed observer teardown logs describe individual development runs.

During consolidation, the isolated overlay passed all 11 native frontend tests, including generated-core WAST checks for changed seat ownership and duplicate resumption. Both the native frontend and the archived frontend component produced eight byte-identical core WAT files. Under Wasmtime 48.0.1 the archived assembler reproduced all eight corresponding component binaries from component WAT. Standalone replays of both pure-signature failures and malformed WAT reproduced the recorded diagnostic, exit 1 and empty stdout. Nine standalone command cases reproduced the expected stdout, empty stderr and exit 0. The two assembled RPC cores matched their historical binaries and passed the original Node assertions. The original handoff audit replayed the pipeline, objects and seat commands with a native Wetware observer. Its executable was absent from both archives and the available build outputs during consolidation. Wire observations, timeout controls and the shared-map Cell run rely on archived executions. No ML frontend participated in these runs.
