# Wasmtime 48 LTS advisory review

Wetware reviewed the upstream advisories fixed after its 48.0.1 base through
48.0.11. The latest published 48 LTS tag on 2026-12-06 was `v48.0.11`,
commit `4a166e807614dfd4fd21a7deff9b53983e1b7651`, released December 4.
The release policy gives LTS branches two years of security fixes.
[Release](https://github.com/bytecodealliance/wasmtime/releases/tag/v48.0.11) ·
[Support policy](https://docs.wasmtime.dev/stability-release.html)

## Build and host API

The root manifest keeps Wasmtime defaults and enables `call-hook`. Cranelift compiles
guest components. Wasmtime enables WebAssembly 3.0, including function references,
and enables exceptions when the `gc` Cargo feature is present. Cell enables fuel,
epoch interruption, async components, stackful async and component threading.
The host build matrix covers ARM64 and x86-64 macOS and GNU/Linux, plus x86-64
musl Linux. [Cell engine](../../crates/cell/src/engine.rs) ·
[Cell manifest](../../crates/cell/Cargo.toml) ·
[Build targets](../../.github/workflows/rust.yml)

Cell links P3 CLI, clocks, filesystem and random interfaces. The filesystem
interceptor forwards native operations including `rename_at` and `set_times`.
Each Cell has private writable scratch space. The custom WIT interfaces provide
a transport connection and routing-key derivation. The production linker omits
WASI sockets, P0, P1, P2, and WASI HTTP. Hostcall fuel bounds canonical ABI
lifting work separately from the execution fuel charged by the scheduler.
[Production linker and Store](../../crates/cell/src/proc.rs) ·
[Filesystem interceptor](../../crates/cell/src/fs_intercept.rs) ·
[Transport WIT](../../crates/cell/wit/p3/transport.wit) ·
[Routing-key WIT](../../crates/guest/routing-key/wit/key.wit)

## Fork and lockfile checks

Fork commit [07f22883c4acbdbbb406f720a0b7f479fbfb25fd](https://github.com/wetware/wasmtime/commit/07f22883c4acbdbbb406f720a0b7f479fbfb25fd)
includes all eight fix commits below in its ancestry.
Comparison with upstream tag `v48.0.11` found identical Cranelift
machine code generation, LICM settings in `crates/cranelift/src/builder.rs`,
WASI filesystem primitives, and Wasmtime component runtime sources.
The custom translator retains the upstream `CallRef` save/reload and
catch-entry reload. Its sparse profile adds a fuel check after reload.
The descriptor wrappers still call the upstream filesystem primitives,
including checked rename. The P3 adapter retains the checked timestamp
conversion. The fork modifies `out_of_gas` in the runtime libcalls file.
The upstream `table.grow` call-hook fix in that file is intact.

Both lockfiles resolve the validator used by `wasmtime-environ` to
`wasmparser 0.254.2`. In that version, the validator requires exactly three
`i32` parameters and one `i32` result for an async callback. Other
`wasmparser` versions in the lockfiles serve different callers.
[Root lockfile](../../Cargo.lock) · [Fuzz lockfile](../../fuzz/Cargo.lock) ·
[Validator source](https://docs.rs/crate/wasmparser/0.254.2/source/src/validator/component.rs)

## Upstream fixes by first patched 48 release

Each section links the release-48 source commit that implements its fixes.
The applicability column describes the production surface and any narrower
precondition. Source inclusion applies even when the host omits the affected API.
[Published advisories](https://github.com/bytecodealliance/wasmtime/security/advisories) ·
[48 LTS release notes](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/RELEASES.md)

### 48.0.3

[Release-48 fix commit 9c36fce77cbb](https://github.com/bytecodealliance/wasmtime/commit/9c36fce77cbb77f4143ce01320d3cdbbb2fdcce5)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-m63x-6p34-q65x](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-m63x-6p34-q65x) | Save and reload fuel around `call_ref` and reload at catch entry. | Cell enables fuel on Cranelift with function references and exceptions. |
| [GHSA-jqpg-j7w6-42pr](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-jqpg-j7w6-42pr) | Charge dynamic record and variant lifting allocations. | Production uses typed component bindings. The advisory requires dynamic `Val` lifting. |
| [GHSA-j2g9-4prp-pf6h](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-j2g9-4prp-pf6h) | Check timestamp arithmetic before converting a guest datetime. | P3 forwards filesystem timestamp operations. |
| [GHSA-c9gc-w9vx-w86p](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-c9gc-w9vx-w86p) | Enforce the P2 outgoing-body write budget. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.4

[Release-48 fix commit 882755f0871c](https://github.com/bytecodealliance/wasmtime/commit/882755f0871cb89133acb52327b4390d4563dfc5)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-32h6-97mm-8q3c](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-32h6-97mm-8q3c) | Update the release-48 validator to wasmparser 0.254.1 with the async callback signature fix. | Cell enables async component lifting. |
| [GHSA-hw8m-q44c-ggrf](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-hw8m-q44c-ggrf) | Preserve live GC references across exceptional call edges. | Guest core modules can use GC and exceptions. |
| [GHSA-cfhf-m2cr-62wj](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-cfhf-m2cr-62wj) | Validate exception tag import types. | Guest core modules can import exception tags. |
| [GHSA-mr2v-56j5-cmfc](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-mr2v-56j5-cmfc) | Check P3 filesystem timestamps before conversion from system time. | P3 exposes descriptor metadata. |
| [GHSA-j366-h8gg-77pm](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-j366-h8gg-77pm) | Charge before copying P0 poll subscriptions. | The Cell linker exposes P3. |
| [GHSA-96f6-r43r-8c24](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-96f6-r43r-8c24) | Serialize P1 directory entries with initialized padding. | The Cell linker exposes P3. |
| [GHSA-gqmc-89g8-p25r](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-gqmc-89g8-p25r) | Bound stream sink write allocations. | Cell installs both output streams. |
| [GHSA-w4qr-p94g-mjhv](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-w4qr-p94g-mjhv) | Clamp zero request timeout. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.6

[Release-48 fix commit 67ecb4957dc0](https://github.com/bytecodealliance/wasmtime/commit/67ecb4957dc06563734ba07e18ad690926cfb67a)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-m9f7-9w4p-gv38](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-m9f7-9w4p-gv38) | Use the checked rename implementation for trailing slashes. | Relevant on macOS with writable `/tmp`. Linux rename semantics exclude the reported path. |
| [GHSA-p79w-pv2r-29qp](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-p79w-pv2r-29qp) | Align function references after exception tag definitions. | Guest core modules can declare exception tags. |
| [GHSA-q554-3cjc-rx7p](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-q554-3cjc-rx7p) | Count live component handles across a Store. | P3 resources use component handle tables. |
| [GHSA-63h4-6cx9-pjfj](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-63h4-6cx9-pjfj) | Validate host stream and future payload types. | P3 uses both types. |
| [GHSA-vcg5-q8m5-8379](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-vcg5-q8m5-8379) | Reject synchronous component entry from an async context. | Cell executes async components. |
| [GHSA-wjc8-633q-pwxr](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-wjc8-633q-pwxr) | Drop recursive type chains iteratively. | Cell compiles guest-defined core types. |
| [GHSA-hmwq-g22x-qjw5](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-hmwq-g22x-qjw5) | Report errors while suspending after a trap. | Async component tasks may be pending. |
| [GHSA-m6w2-jwq2-cv2c](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-m6w2-jwq2-cv2c) | Reject synchronous calls to async-lifted exports. | Cell uses async component entry. |
| [GHSA-5hhx-4wrr-3j9g](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-5hhx-4wrr-3j9g) | Dispose fibers when a component start function yields. | Cell instantiates guest components. |
| [GHSA-7v24-42x9-pxf7](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-7v24-42x9-pxf7) | Clear the component reentry flag during realloc. | P3 lifts and lowers stream results. |
| [GHSA-3r89-v5mq-j5xf](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-3r89-v5mq-j5xf) | Handle drops of queued async calls. | Cell cancels pending guest work. |
| [GHSA-93g3-36p8-x2gc](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-93g3-36p8-x2gc) | Handle zero-length stream copies at the bounds. | P3 links component streams. |
| [GHSA-5qpp-g3j2-8frx](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-5qpp-g3j2-8frx) | Restrict request path forms. | The production graph omits `wasmtime-wasi-http`. |
| [GHSA-w36r-2hch-9xp9](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-w36r-2hch-9xp9) | Update HTTP URI handling. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.7

[Release-48 fix commit 222ff3a65dab](https://github.com/bytecodealliance/wasmtime/commit/222ff3a65dab9aa7011f8c246937751a0bac5abd)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-mghf-wjfp-p5xm](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-mghf-wjfp-p5xm) | Encode the AArch64 `br_table` default target through the jump table. | Both ARM64 host targets use Cranelift. |
| [GHSA-9pvw-hwfg-92h5](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-9pvw-hwfg-92h5) | Check stream and future payload types on lowering. | Wetware passes typed host streams into guests. |
| [GHSA-9prg-84vf-g5fc](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-9prg-84vf-g5fc) | Validate P3 response body length when splicing. | The production graph omits `wasmtime-wasi-http`. |
| [GHSA-jxcf-8qw5-5c33](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-jxcf-8qw5-5c33) | Apply the forbidden-header filter to P3 trailers. | The production graph omits `wasmtime-wasi-http`. |
| [GHSA-r8xh-cgf7-392j](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-r8xh-cgf7-392j) | Reject multiple content lengths. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.8

[Release-48 fix commit c5a7efff756a](https://github.com/bytecodealliance/wasmtime/commit/c5a7efff756a917aa1b7452350c5ea9f60d0654a)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-6fr9-xmw9-5352](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-6fr9-xmw9-5352) | Count component self-borrow handles against the Store limit. | Guest components can transfer borrowed resources. |
| [GHSA-3982-jqvv-277m](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-3982-jqvv-277m) | Type-check core `I31` and `NoneRef` correctly. | Cell calls typed component exports. Neither core argument type appears in its embedding. |
| [GHSA-qw58-7h65-crq2](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-qw58-7h65-crq2) | Verify that host-created struct supertypes belong to the same engine. | Cell does not construct Wasmtime GC struct supertypes. |
| [GHSA-hmmr-87qq-258j](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-hmmr-87qq-258j) | Require send and receive authority for a connected UDP destination. | The production linker omits WASI sockets. |
| [GHSA-h4wp-g4x3-7398](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-h4wp-g4x3-7398) | Validate conflicting lengths in P2 HTTP fields. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.9

[Release-48 fix commit a4ad76af2932](https://github.com/bytecodealliance/wasmtime/commit/a4ad76af29327cb73d012e12ed110f8d86aab0cc)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-2674-w29h-wqvj](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-2674-w29h-wqvj) | Reject unsupported thread features in builds without threads. | Wetware enables the default `threads` Cargo feature. |
| [GHSA-rc4p-x33f-vpr2](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-rc4p-x33f-vpr2) | Reject unsupported GC features in builds without GC. | Wetware enables the default `gc` Cargo feature. |
| [GHSA-hj27-mpw9-ff4c](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-hj27-mpw9-ff4c) | Handle `Caller::get_module_export` outside a guest call. | The Cell embedding does not call this API. |
| [GHSA-wvgq-g5hf-6gm6](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-wvgq-g5hf-6gm6) | Bound heap growth by the configured reservation. | Cell retains the default GC heap configuration. |
| [GHSA-43j2-gcp4-m22g](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-43j2-gcp4-m22g) | Mark GC heap usage on collector-independent accesses. | Guest core modules can use GC. |
| [GHSA-5m8g-xhq4-4h93](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-5m8g-xhq4-4h93) | Ignore empty writes to P2 `AsyncWriteStream`. | P3 uses Wetware’s `FlushGatedStdoutStream`. |
| [GHSA-xrvr-8678-5wp8](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-xrvr-8678-5wp8) | Check stream/future handle direction during cancellation. | Cell uses P3 stream cancellation. |
| [GHSA-f8mm-ggr3-89wh](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-f8mm-ggr3-89wh) | Discard empty HTTP/2 body writes. | The production graph omits `wasmtime-wasi-http`. |

### 48.0.10

[Release-48 fix commit 4f6ab3f132d7](https://github.com/bytecodealliance/wasmtime/commit/4f6ab3f132d73ed4a314f35cac71d19192d289c5)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-f2pq-268w-886c](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-f2pq-268w-886c) | Reject colon-bearing path components on Windows. | The host matrix contains Linux and macOS. |

### 48.0.11

[Release-48 fix commit 3b00a3c405de](https://github.com/bytecodealliance/wasmtime/commit/3b00a3c405de2f837841984a07067d57343efbce)

| Advisory | Upstream fix | Wetware applicability |
| --- | --- | --- |
| [GHSA-5gh2-8r5m-vwxm](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-5gh2-8r5m-vwxm) | Retain tasks while subtasks still reference them. | Async components can cancel subtasks. |
| [GHSA-6gh3-x826-qmwh](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-6gh3-x826-qmwh) | Fix resource identity when instantiating the same component recursively. | Cell accepts components with resources. |
| [GHSA-wpp4-fx5c-2pjv](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-wpp4-fx5c-2pjv) | Check label ranges and code offsets during code generation. | The changed backends include x86-64 and AArch64. |
| [GHSA-f3r3-8j58-f227](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-f3r3-8j58-f227) | Preserve stream state across partial writes and cancellation. | P3 stdio and transport use component streams. |
| [GHSA-grwg-pjfq-cww7](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-grwg-pjfq-cww7) | Reject unrepresentable Cranelift spill slot indices. | Both native host architectures use Cranelift. |
| [GHSA-5465-gf7f-ghgp](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-5465-gf7f-ghgp) | Preserve rooting when GC references are downcast. | Cell does not use either affected host API, `OwnedRooted` or `ManuallyRooted`. |
| [GHSA-ww46-ggg6-p7m4](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-ww46-ggg6-p7m4) | Record the correct exit frame during `resource.drop`. | Cell's synchronous `observe_call` neither captures a backtrace nor returns a hook error. |
| [GHSA-m52w-cccm-qw7c](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-m52w-cccm-qw7c) | Mark internal modules and reject independent instantiation. | Cell instantiates components directly. It does not instantiate modules extracted from backtraces. |
| [GHSA-pv4f-cfmc-gph7](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-pv4f-cfmc-gph7) | Disable Cranelift loop-invariant code motion (LICM) when fuel is enabled. | Cell enables fuel. `crates/cranelift/src/builder.rs` sets `enable_licm=false` before compilation. |
| [GHSA-68w3-gjjh-vrrc](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-68w3-gjjh-vrrc) | Enforce Store lockdown on host return. | Relevant to nested guest calls that swallow errors in host destructors. Production does not expose a destructor that does this. |
| [GHSA-fc7q-w4mv-833p](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-fc7q-w4mv-833p) | Charge at least one hostcall fuel unit per typed list element. | WASI has no affected signatures. Custom transport uses byte streams and routing-key uses `list<u8>`. |
| [GHSA-2w65-gj86-pqc2](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-2w65-gj86-pqc2) | Harden bulk memory copy/fill with Spectre guards. | Guest modules can use bulk memory. Cell retains the default native signal-based traps. |
| [GHSA-3w86-2w25-m799](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-3w86-2w25-m799) | Move hook invocation before partially mutating a table during growth. | `observe_call` always returns `Ok(())` and runs synchronously. |
| [GHSA-6f38-8qp3-g7gf](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-6f38-8qp3-g7gf) | Reset the Wasm stack limit on cross-stack reentry. | The fix covers host functions that synchronously re-enter Wasm on a different native stack. Ordinary async poll migration alone does not meet that condition. |
| [GHSA-w2v8-7333-jx5p](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-w2v8-7333-jx5p) | Enforce P2 content length before sending bytes. | The production graph omits `wasmtime-wasi-http`. |
| [GHSA-gwgc-gc57-mv5f](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-gwgc-gc57-mv5f) | Bound header names accepted by the HTTP field map. | The production graph omits `wasmtime-wasi-http`. |
| [GHSA-hp5q-cm98-8mcj](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-hp5q-cm98-8mcj) | Validate P3 guest body length at end of body. | The production graph omits `wasmtime-wasi-http`. |

### Advisories outside the 48 range

The following advisories were published in the same period. Their affected version ranges exclude 48 LTS.

- [GHSA-897f-g5gm-fmxm](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-897f-g5gm-fmxm) lists `<36.0.19, >= 37.0.0, <43.0.0`.
- [GHSA-54p9-vhhq-8f7q](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-54p9-vhhq-8f7q) lists `>= 49.0.0, <= 49.0.2`.
- [GHSA-2r66-xccj-ch65](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-2r66-xccj-ch65) lists `>= 50.0.0, < 50.0.4`.
- [GHSA-52vg-7v39-w5jm](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-52vg-7v39-w5jm) lists `51.0.0`.
- [GHSA-jhrw-5vg6-wjrr](https://github.com/bytecodealliance/wasmtime/security/advisories/GHSA-jhrw-5vg6-wjrr) lists `=51.0.0`.
