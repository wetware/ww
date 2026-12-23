# Untrusted dictionary client

A runnable least-authority demonstration with ordinary Wetware Cells.

The example application owns one deterministic dictionary:
`pitch` starts with one definition. Two ordinary WASI Preview 3 Cells act on
it. The **owner** Cell receives the full `Dictionary` capability. The
**client** Cell receives the same dictionary through a runtime membrane
allowlist that permits `Dictionary.lookup` and `Entry.read` only.

## Run

Set up the pinned P3 toolchain from [the CLI reference](../../doc/cli.md#native-wasi-p3-toolchain),
then run:

```sh
make dictionary-demo
```

The command writes this transcript to stdout:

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

## Capability distribution

The dictionary implementation belongs to the example application in
`proof/dictionary_demo.rs`. `ww` does not contain dictionary code. Two
ordinary P3 Cells, spawned through `Runtime.load` and `Executor.spawn`,
receive only `Membrane.extras["dictionary"]` and no platform authority.

| Holder | Capability crossing the boundary | Runtime policy |
| --- | --- | --- |
| Owner Cell | Full `Dictionary` capability | No membrane restriction |
| Client Cell | Attenuated `Dictionary` capability | Allow `Dictionary.lookup` and `Entry.read`; deny `Entry.update` |

The client Cell does not check its authority before calling `Entry.update`.
It invokes the generated RPC method through its capability. The runtime
membrane denies the call with `PermissionDenied` for `Entry.update` before the
dictionary server executes it. The owner Cell independently reads the
unchanged value, then updates the same entry through its retained capability.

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
