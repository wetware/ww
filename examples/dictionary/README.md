# Untrusted dictionary client

A runnable least-authority demonstration with ordinary Wetware Cells.

The example application owns one deterministic dictionary:
`pitch` starts with one definition. Two ordinary WASI Preview 3 Cells act on
it. The **owner** Cell receives the full `Dictionary` capability. The
**client** Cell receives the same dictionary through a runtime membrane
allowlist that permits `Dictionary.lookup` and `Entry.read` only.

## Prerequisites and run

From a clean checkout, have the repository's Rust toolchain (`1.99.1` from
`rust-toolchain.toml`) and the Cap'n Proto compiler (`capnp`). Set up the P3
toolchain from [the CLI reference](../../doc/cli.md#native-wasi-p3-toolchain):
Rust nightly `nightly-2026-08-30` with `rust-src`, WASI SDK 34.0 at
`WASI_SDK_PATH`, and `wasm-tools` 1.258.0 at `WASM_TOOLS` or on `PATH`.

Then run from the repository root:

```sh
make dictionary-demo
```

No Host daemon, Kubo daemon, network service or model is required. The command
writes this transcript to stdout:

```text
UNTRUSTED DICTIONARY DEMONSTRATION

CLIENT (restricted read-only capability)
  lookup("pitch") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> DENIED permissionDenied (Entry.update)

OWNER (retained authority)
  lookup("pitch") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> ALLOWED
  Entry.read() -> 2 definitions:
    - A ball thrown by a pitcher to a batter.
    - A presentation intended to persuade someone to buy or accept something.

PASS
```

Run the automated assertions:

```sh
make dictionary-test
```

## Application dictionary and Wetware machinery

The dictionary implementation is application code in
`proof/dictionary_demo.rs`: `DictionaryData`, `DictionaryServer` and
`EntryServer` own the entries and implement `lookup`, `read` and `update`.
The native Wetware `ww` Host and runtime crates contain no dictionary types or
behavior.

The example uses existing Wetware machinery unchanged. `Runtime.load` and
`Executor.spawn` start two ordinary P3 Cells. `GraftBuilder` and
`MembraneServer` export the application capability through
`Membrane.extras["dictionary"]`. `NamedCapabilities` and `encode_exports`
carry it across the Cell boundary. `MethodProfile` and
`membrane_with_guarded_handoff` enforce the client's method allowlist and
recursively wrap returned capabilities. Both Cells receive only the
`dictionary` extra and no platform authority.

| Holder | Capability crossing the boundary | Runtime policy |
| --- | --- | --- |
| Owner Cell | Full `Dictionary` capability | No membrane restriction |
| Client Cell | Attenuated `Dictionary` capability | Allow `Dictionary.lookup` and `Entry.read`; deny `Entry.update` |

The client Cell does not check its authority before calling `Entry.update`.
It invokes the generated RPC method through its capability. The runtime
membrane denies the call with `PermissionDenied` for `Entry.update` before the
dictionary server executes it. The demonstration asserts that the dictionary
implementation's update counter stays at zero until the owner update. The
owner Cell independently reads the unchanged value, then updates the same
entry through its retained capability.

## Relation to the single-entry illustration

The published explanation gives another counter only the `Entry` capability
for `pitch`, whose schema has no update method. This example extends that
grant in two ways. The client receives `Dictionary.lookup` so it performs the
lookup itself, and the schema includes `Entry.update`. The recursive membrane
wraps the `Entry` returned by `lookup` with the same allowlist. The client can
read the entry but cannot update it through the capability. The owner retains
the unattenuated `Dictionary` capability and updates the entry.

## Files

- `dictionary.capnp`: `Dictionary` and `Entry` application schema
- `src/lib.rs`: ordinary owner and client Cells
- `proof/dictionary_demo.rs`: application dictionary, capability distribution,
  transcript, and assertions
- `examples/untrusted_dictionary.rs`: runnable command entry point
- `tests/untrusted_dictionary.rs`: automated assertions for all four outcomes
