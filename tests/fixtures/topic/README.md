# Experimental Topic bindings

Run these commands from the repository root with the
[P3 toolchain](../../../scripts/build_wasip3_component.sh) configured.

```sh
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml
make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout
```

The first command runs the native binding tests. The second builds and
validates the ordinary P3 component, then runs the [native harness](host/fanout.rs)
against that artifact. Use the `topic-probe` make target to build the
component alone. The fixture has its own schema generator. The separate
host manifest pins the repository's Cap’n Proto and Wasmtime patches and
keeps Host dependencies out of the guest build.

## Checkpoint 1 · Binding compatibility

The native endpoint sends one fixed sample during subscription. Without
a role argument, the component expects two explicitly delegated extras
named `payload` and `frame`. Both topics report the descriptive name
`example`.

The original streaming contract compiled with `subscribe` returning `()`.
The experimental variant here adds a `Subscription` result. The client
sends one pipelined cancellation and repeats it on the resolved handle.
The native test counts two calls and one transition to inactive.

* Generated clients use `cast_to` for inherited methods. The membrane checks
  the declaring interface and method ordinal. Both message types share the
  same method keys, so a type parameter cannot distinguish grants.
* Sending the generic requests requires `T: Unpin`. Accessing the pipelined
  handle also requires `T: Pipelined` and `T::Pipeline: FromTypelessPipeline`.
  Both generated structs satisfy these Rust bounds.
* Only `Consumer.consume` specifies the callback's streaming mode.
  A later experiment can compare an ordinary `-> ()` callback with the same
  inputs. Local streaming completion does not establish remote backpressure.

## Checkpoint 2 · In-memory delivery

The harness loads one component through `Runtime.load` and calls
`Executor.spawn` three times. Each [Cell](src/fanout.rs) receives one
extra named `topic`. The publisher receives `Publisher`. The other Cells
receive separate `Subscriber(Payload)` and `Subscriber(Frame)` references
to the same in-memory topic. The publisher supplies only bytes. Each
subscriber passes its own `Consumer` when registering. Neither receive
type contains a unicast reply capability.

The test Membrane synchronizes the Cells through repeated `graft()` calls.
Every call returns the same grant. The timeout only detects a stalled test.

1. The publisher starts first. Its initial graft waits until both
   subscribers have received their subscription handles.
2. Both Cells check `first` and the bytes `00 ff`, in that order. The
   Payload Cell awaits `cancel()` and joins the second barrier. The
   publisher waits at this barrier before sending `third` and `last`.
3. The Frame Cell checks all four messages and sequence numbers 0–3.
   It awaits cancellation before joining the final barrier. The Payload
   Cell stays alive through this barrier. The harness checks the dispatch
   targets for every publication, both empty slots and all three exit codes.

This test covers controlled, non-overloaded delivery. It does not qualify
loss, slow consumers, queue budgets, automatic teardown or epoch retirement.

## Checkpoint 3 · Required isolation checks

`Subscriber(Payload).subscribe` and `Subscriber(Frame).subscribe` have the
same interface ID and method ordinal. The same holds for the two generic
instantiations of `Consumer.consume` and `Topic.name`. Checkpoint 3 must
prove that capability references isolate independent grants, including
same-name topics. Verify that casts, handoffs, returned references and
pipelines cannot recover omitted rights or cross scopes. Revoking one
grant must leave the other operational.
