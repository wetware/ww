# Proposed Glia library inventory · 0.1.0-draft.2

This proposal maps **71 candidates** to language dependencies and acceptance
programs for [#1101](https://github.com/wetware/ww/issues/1101).
It includes existing declarations, types, syntax, services and research
probes. **R3 requires a usable supported subset.** The entry count does
not define the release scope. All new names, signatures, effect labels,
import spelling and profile assignments remain provisional.

Use the [language design](../language-design.md#r3-library) for semantics,
the [existing corpus](../../../tests/glia/conformance/README.md) for regressions
and [Learn Glia](https://github.com/wetware/ww/tree/cff2f17d6c2706d40fa3f0c2e550a49e486affaa/docs/glia/tutorials)
for workloads. The tutorial uses language features beyond the pinned compiler.

| File | Review question |
|---|---|
| [manifest.json](manifest.json) | Which compiler and tutorial revisions, bootstrap sets, existing programs and synthetic snapshots does this version reference? |
| [inventory.tsv](inventory.tsv) | Who supplies each name, which effects and capabilities can it use, and where is it available? |
| [gates.tsv](gates.tsv) | What must exist before a candidate can run? Priority identifies the workstream. Stage identifies the crawler milestone. Parallel rows can proceed as soon as their dependencies hold. |
| [cases.tsv](cases.tsv) | Which input, grant, failure or observation distinguishes the behavior? Each ID denotes one program or fragment. |
| [programs](programs/) and [data](data/) | Which bytes should a reviewer use? Three existing programs come directly from the paths in the manifest. |

Run `python3 doc/glia/library/validate.py` from the repository root.
The validator checks references, dependencies, candidate spellings and profile
claims for pending entries. It does not parse or run Glia. Concatenate each
listed prerequisite once in the specified order before appending the case
source. Combine the gates of all fragments. A dash means no extra requirement.
Call definitions with the specified inputs, submit phrases individually and
compile commands once per source. Rejections need a diagnostic at the correct
phase. Other outcomes are targets until a profile replay establishes them.

## Compatibility and evidence

Keep [ABI v2](../core-abi.md) and the [image prelude](../../../glia/byte_prelude.rs).
The original command selects two byte operations at revision 2 and three
ordinary declarations at revision 3. Revision 4 retains the byte operations
and adds `IO::write_string`. The optional checker set instead includes two
pair projections alongside the three ordinary names. Source selection and
operation declarations confer no authority.

- `ops2`, `ordinary3` and `ops4` identify declaration revisions. Other
  introduction labels describe evidence where no release number is assigned.
  `pending` leaves the introduction open. `?` means unverified.
- `echo`, `literal` and `scalar` identify narrow paths. `emit` means native
  core emission. `subset` covers fully applied folds with unit fallback
  and a closed inline callback. `check-only` stops before executable output.
  `not selected` describes a profile decision. `unsupported` describes a
  language or lowering gap. Teaching simulations cannot establish installed
  command, shell or browser behavior.
- Keep ordinary algorithms in readable source. Reserve compiler support for
  language semantics and representation. Providers own external operations.
  Keep module members private by default and select additional modules
  explicitly. Preserve transparent aliases and whole-type opacity. Import
  exact inferred schemes. Check public ceilings separately and recheck
  clients when a generation changes.
- In the pinned command frontend, [reverse conversion](programs/convert.glia)
  passes checking and lowers through the shared compiler; the
  [frontend tests](../../../glia/frontend/src/ir/tests.rs) cover ordinary
  identity and byte conversions.
  A [non-unit fold](programs/pure-fold.glia) and [fresh partial application](programs/fresh-reuse.glia)
  need general results or callable values at IR construction.
  [Local text reuse](programs/binding.glia) needs string lowering.
  [Branching](programs/route.glia) needs grammar support.
  Preserve these distinctions when updating the inventory.

## Crawler milestones

| Stage | Acceptance program | Decision or constraint |
|---|---|---|
| 1 | [String binding](programs/binding.glia) and [retained phrase](programs/retained.glia) | Evaluate the initializer once. Preserve original UTF-8 bytes and quoted display across a failed phrase. |
| 2 | [Route](programs/route.glia) | Compare integers and string bytes, check both arms and run only one. Reject a writer in either arm under `!pure`. Bound specialization before expanding string signatures. |
| 3 | [Address](programs/address.glia), [page](programs/page.glia), [decimal rendering](programs/format.glia) and [output](programs/println.glia) | Construct the full string before writing. Fail a later hole without publishing a prefix. Evaluate pipeline input before constructing and calling the stage. Supply stdout explicitly. |
| 4 | [Option](programs/option.glia), [twice](programs/twice.glia) and [five links](programs/addresses.glia) | Require exhaustive matches, typed callbacks, grouped calls and immutable list traversal. Keep `record` reserved. Use `increment` for the table helper and `bump` for its callback. |
| 5 | [Frequency](programs/frequency.glia), [KV](programs/kv.glia) and [update](programs/update.glia) | Count About twice, Docs twice and Contact once. Distinguish missing from stored `None`. Invoke the callback once, including absence and suspension. Preserve the old root on failure. |
| 6 | [Frontier](programs/frontier.glia) and [command](programs/frontier-command.glia) | Visit Home, Contact, Docs, About. Include every edge. Expect `(4, 8)`, then `(4, 9)` with a Contact self-link. Use pairs and inline the triple-producing helper pending separate tuple design. Require explicit recursion and bounded execution. |
| 7 | [Offline links](programs/destinations.glia) and [scoped HTTP](programs/http.glia) | Resolve relative references, retain queries and duplicates, strip fragments and filter foreign origins. Distinguish an empty page from a failed read. Require client scope, status checks, size limits, redirect policy and cancellation before network access. |
| 8 | [Retry](programs/retry.glia), [worker](programs/worker.glia) and [endpoints](programs/endpoint.glia) | Advance the attempt before retry. Accept one current reply despite stale and duplicate deliveries. Then test bounded channels, acknowledgements and scoped execution locally before a second Host. |

## Independent work

**Bootstrap.** Use [fold-now](programs/fold-now.glia) to separate eager
fallback output from the conditional callback. An input read must wait for
successful prefix completion. Compare the [ordinary checker matrix](../../../glia/frontend/tests/fixtures/ordinary.tsv)
with actual command compilation and execution. Treat stored prefixes as a
separate test of staged calls. Preserve the historical digit fixtures.

**Binary streams and text.** Keep all five original probes and the shared
[UNIX probes](https://github.com/wetware/ww/issues/1099). For the first
installed subset consider [binary copy](programs/copy.glia), a named
[filter](programs/filter.glia) shared by a command and shell, and
[configuration parsing](programs/settings.glia) into a resident map.
Keep [hex](programs/hex.glia), [word count](programs/wc.glia) and KV histories
as controls. The parser seed still needs a nontrivial runtime workload.

1. Reuse the [incremental model](../../../tests/glia/text/README.md) and
   [Host input controls](../../../tests/glia/stdin/controls.rs). Feed the
   same short-read partitions to both where the interfaces permit. Compare
   accepted bytes, upstream failure and sticky EOF. Keep raw transport
   observations separate from scalar and record policy.
2. Run the existing record model through a bounded literal filter with
   [filter.txt](data/filter.txt). Split at every byte, including inside
   `é` and CRLF. Expect `error é\nlast error\n`. Stop after the first
   match and resume through an alias. A sink failure must leave the visible
   prefix intact without fetching another record or replaying output.
   Compare malformed input, incomplete clean EOF and reset separately.
   This can start before Glia callbacks or a public cursor representation.
3. Qualify explicit contiguous output and one shared reader before
   lowering [aliases](programs/aliases.glia). Bound retained chunks, payload
   bytes, distinct keys and output growth. Count HT, LF, FF, CR and SPACE
   in the ASCII control. VT remains payload. Compare three words against
   four with the profile's versioned Unicode whitespace policy.

**Persistent and distributed state.** Compare [histories](programs/history.glia)
with identical key sets across insert, delete, reinsert and changed values.
Compare profile order through stop and escaping failure. Sort explicitly for
lexical output. Keep string keys byte-exact. [Shared lookup](programs/shared.glia)
distinguishes absence, unavailable index blocks and a returned link whose
payload may be missing. [Materialization](programs/receive.glia) needs an
explicit reader. Test pure resident lookup after removing that reader.
Retention, publication and worker execution each require separate authority.
Shared vectors and the combined distributed deployment remain research probes.

**Distribution.** The two [synthetic inventory CIDs](../../../tests/glia/stdlib_installation.rs)
identify test fixtures only. Bind the profile, generation, descriptor and
index CIDs, logical name and every signed contributing path and digest to
verified source bytes. Preserve binder and definition spans separately.
Test missing dependencies, cycles, duplicate normalized names, shuffled
discovery, overlays and replacement with the [read-only resolver](../../../tests/glia/stdlib_resolver.rs).
Keep acquisition and verification budgets separate from admitted storage.
Retain existing snapshots or report cancellation. Commands and shell must
select the same authenticated library under equivalent profiles. Verify
that a pure compiled command can run without sources and that unused
modules add no authority. Record linked size, allocation, I/O and cold
costs for minimal, parser and KV workloads before choosing the release subset.
