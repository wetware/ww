# CI coverage and shadow integration selection

Baseline: master `3af0576e` and `glia/first-command` `6d6425c6`.
The target columns describe the approved [#1252](https://github.com/wetware/ww/issues/1252)
architecture. The shadow workflow reports recommendations. Its result has
no consumers and is outside the required checks and release graph.

| Coverage | Current master | Current Glia | Target |
| --- | --- | --- | --- |
| Lockfiles, formatting, Clippy, Foundry, architecture map, offline release guards | Fast | Fast | Fast. Keep the existing named checks and negative controls. |
| Standalone stdlib, native packages, fuzz replay, process quotas | Fast. Invalidate cached `system` before stdlib tests per [#1255](https://github.com/wetware/ww/pull/1255). | Fast adds native Glia packages including `glia-shell-cell`. This tip predates the stdlib cache correction. | Fast. Preserve exact ignored quota tests in fresh processes, corpus checks and the stdlib correction when reconciling workflows. |
| Runtime type-ID comparison, native parts of Topic, scoped TCP and Composer | Mixed into `fast-p3`. Master names three observer/interface cases and runs Composer whiteout checks. | Mixed into `fast-p3`. The current list omits the three master observer markers and the scoped Composer step. | Fast for proven fixture-independent assertions. Full for real sockets, Cells and live services. Preserve each branch's named cases. |
| Native P3 fixtures and composed guest RPC cancellation | `fast-p3` on PRs. Release runs both in `build-wasm`. | Same. | `full-p3`. Preserve import allowlists, lifecycle, ordered I/O, backpressure and exact case evidence. |
| Runtime, owner admission, Composer and guest CID/cache retention | `fast-p3` with isolated Kubo and stock PID0 where required. | Runtime, owner admission and guest retention, including the Glia push job's runtime check. | `full-runtime-kubo`. Preserve cold/warm, failed-read, restart and ownership assertions. Build or consume a verified authority probe before guest retention. |
| Topic/Datagram, live sockets and real Cells | `fast-p3`, including exact ignored multicast loopback. | `fast-p3` with its branch-specific cases. | `full-network`. Preserve fanout, lifecycle, limits, loopback and exact test markers. The privileged veth driver remains manual. |
| Recursive attenuation, recipient revocation and outbound HTTP streaming | `fast-p3` with real Wasm. | `fast-p3` with real Wasm. | `full-authority-http`. Preserve fresh Hosts, fixture dependencies and named tests. |
| Glia stages, signed installation, signed stdlib installation | Dedicated Glia lane absent. | `fast-glia` runs stage and signed installation serially with isolated Kubo on non-dispatch runs. The signed stdlib installation Make target exists without an explicit CI call. Manual release dispatch skips the substantive Glia steps. | `full-glia` for affected PR and broad branch qualification. Retain the stages and signed installation. Qualify the signed stdlib case explicitly. |
| Host/FHS, packages, containers, native matrix and provenance | Manual exact-revision release graph. Includes the explicit ignored Atom retrieval test. | Manual exact-revision release graph. No explicit invocation of that Atom case. | Release. Preserve Host/FHS, source and artifact container boots, all five native targets, admission, receipts and publisher custody. |

## R3 Glia release requirements

For revisions that ship Glia, release qualification must record the Glia stages
(`real_cell_stage`), signed installation
(`glia_installation::signed_tools_follow_the_running_host_root`) and signed
stdlib installation
(`glia_installation::stdlib_installation::signed_sources_follow_the_running_generation`).
Require isolated Kubo, exact named execution evidence, and the admitted SHA
and attempt. Missing applicability or an unexplained skip blocks release
qualification. A green called `fast-glia` job on today's dispatch does not
establish this evidence. An independent release graph change must add and
qualify these gates. The shadow workflow introduces no release changes.

## Policy and workflow boundaries

The advisory workflow uses the Git tree checked out for the PR. It verifies
both parent SHAs against the event, then compares the tested tree with its
base parent. It reports both paths of a detected rename and the paths of
deleted files. Git errors or missing history select all groups. Unknown
targets also select all groups. On master, absence of the signed installation
target in the tested Makefile identifies the current four-group profile.
Glia and unknown targets use all five groups. Only a sole modification to
`CHANGELOG.md` projects an exclusion. The changelog still participates in
release custody and its existing required check. Renames, deletions, shared
inputs and everything outside that reviewed exemption select broad coverage.

The first slice adds a standalone, read-only PR reporting workflow. Its
summary includes the tested, base and PR head SHAs, changed inputs, reasons
and projected exclusions. It has no outputs used by build or test jobs.
The direct PR cancellation and serialized push/Pages boundary from
[#1257](https://github.com/wetware/ww/pull/1257) remain in place. The approved
Full groups are logical boundaries. Physical partitioning awaits compilation
reuse evidence.

Later, the PR `Test` gate requires native Fast and every selected Full group on
the tested revision. Unexpected skips or missing results block the gate.
Keep broad branch verification and the independent release graph. Before
adding merge-queue support, trigger every required workflow on
`merge_group: checks_requested` and qualify the combined SHA with broad
coverage. Keep queue concurrency separate from PR cancellation.

Compare case IDs, features, fixtures, ignored selectors and named execution
markers with broad-run evidence before using a projected exclusion to skip
work. Measure summary and runner overhead independently. The shadow workflow
does not save runner time. Any estimated future savings apply only to an
exemption validated against the broad run.
