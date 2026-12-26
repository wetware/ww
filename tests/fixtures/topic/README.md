# Topic integration and experimental evidence

Run these commands from the repository root with the
[P3 toolchain](../../../scripts/build_wasip3_component.sh) configured.

```sh
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml
make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout
```

The first command runs the native binding tests. The second builds and
validates the ordinary P3 component, then runs the [native harness](host/fanout.rs)
against that artifact. Use the `topic-probe` make target to build the
component alone. The fixture generates its own test interfaces. The separate
host manifest pins the repository's Cap’n Proto and Wasmtime patches and
keeps Host dependencies out of the guest build.

The [Datagram fixture](datagram.md) uses controlled Host observations to
test source metadata, separate candidate grants and bounded admission.
The [opt-in multicast tests](multicast.md) use real IPv4 sockets on
loopback and isolated Linux veth links.

The [Interfaces fixture](interfaces.md) exercises one discovery Cell across
interface changes with direct and filtered PID0 delegation.

The [Survey fixture](survey.md) exercises the fixture-local discovery Cell
protocol with deterministic timing, two wire encodings, bounded state, and
controlled and loopback multicast Topics. The [wire-format review](survey-wire-review.md)
records the compact research comparison. The ratified [Survey v1 fixture](survey-v1.md)
qualifies the packed Cap'n Proto protocol, active/passive multi-interface Cell,
overload handling, partition recovery and timing experiments.

## Production integration

The [Host harness](host/production.rs) creates the production
[`InMemoryTopic`](../../../crates/rpc/src/topic.rs). A trusted
`GraftBuilder` exports selected references through `Membrane.extras`.
The [ordinary Rust Cells](src/production.rs) use the shared guest bindings.
The Host and Cells use the same [production schema](../../../capnp/topic.capnp).
The fixture's separate `Control` capability supplies test barriers and
observations. No published message carries a reply capability.

Fast P3 requires two native fixture tests and nine P3 cases, including
the following three production cases for [#1075](https://github.com/wetware/ww/issues/1075).

| Case in `production` | Evidence |
| --- | --- |
| `fanout_and_overload` | Two subscribers register before publication. A third receives `Overloaded`. The server rejects a five-byte message from a publish-only Cell, then admits seven four-byte messages. The healthy Cell sees 0 through 6. The stalled Cell holds 0 in flight and retains 5 and 6 within eight queued bytes. The healthy Cell receives 7 after the stalled Cell cancels twice. Releasing the last handle destroys the healthy callback. |
| `grants_and_recursive_attenuation` | Name-only access permits neither publication nor subscription. No Router or platform capabilities are present. A relay returns a combined reference under a narrower policy. Only publication succeeds through the pipeline, resolved reference and forwarded grant in a second Cell. Revoking the grant preserves sibling grants. A same-name combined grant in another scope survives epoch retirement. |
| `lifecycle_and_capacity_recovery` | One Cell retains its slot while the other slot cycles through idle revocation, blocked cancellation, blocked revocation, Cell exit, forced termination and callback failure. Replacement subscriptions succeed before further publication. Epoch retirement releases both callbacks and rejects stale calls. |

The production Cells start two waits before signalling readiness. One
uses a promise pipeline. The other uses the resolved handle. Both settle
on cancellation, final release, callback failure, revocation, epoch
retirement and owner shutdown. The Cells repeat waits on retained handles
and check the [RPC outcomes](../../../doc/capabilities.md#observing-termination).
A publish-only delegate cannot gain wait authority by casting its grant.

The lifecycle checks observe guest callback destruction while the Cell
is live, settlement of nested RPCs, reuse of registration capacity and
worker shutdown. The [native server tests](../../../crates/rpc/src/topic/tests.rs)
check application queues, rate windows, worker counts and cancellation races.
These checks do not measure transport buffers, allocator retention or Wasm memory.

### Subscription lifetime

The [historical Go server](https://github.com/wetware/pkg/blob/v0.1.0/cap/pubsub/topic.go)
kept the subscribe RPC pending during delivery. The client release function
cancelled its context. The RPC accepted a caller-supplied buffer size. A successful
RPC return could not signal readiness while delivery continued.

The production server returns a `Subscription` after registration. The
provisioner sets the limits. The Cell can wait for readiness, retain the
handle independently of the response, and await cancellation without
closing its connection. It must keep a reference while subscribed. This
comparison concerns lifetime semantics. [Checkpoint 4](pressure.md)
measured callback modes only.

### Scope of the evidence

The earlier checkpoints retain their experimental wire IDs and streaming
publisher. Checkpoints 1 and 2 cover generic dispatch and distinct `Payload`
and `Frame` deliveries over P3. The [production binding tests](../../../crates/authority/tests/topic.rs)
exercise two generated receive types locally. The production in-memory
server delivers `Payload` only. Cells interpret the bytes. A future
interface-bound datagram source needs its own receive type and transport
provenance under [#1043](https://github.com/wetware/ww/issues/1043).
Topic access grants no membership or execution rights.

## Ratified delivery and subscription semantics

A preconfigured Topic grants authority by reference. The descriptive name
confers no rights. Publish and subscribe remain independently delegable.

* Await ordinary publication for admission only. Success permits zero
  deliveries. Transport failure can leave admission unknown. Never retry
  automatically.
* Deliver best effort in FIFO order per subscriber. Each registration has
  an independent queue bounded by message count and payload bytes. Bound
  publication size, admission rate and registration count separately.
* Await one ordinary `consume(T) -> ()` per subscriber. Acknowledgment
  releases that worker to take another message. Do not retry failed
  callbacks. The publisher gets no per-subscriber acknowledgment.
* Prefer drop-oldest for periodic discovery announcements. Eviction applies
  only to queued messages. Only the experiment switches overflow policies.
  All numerical budgets in these tests remain provisional.
* Return an explicit subscription handle. Cancellation is idempotent while
  the handle remains valid. Close removes the registration, discards the
  queue and wakes its worker. An earlier callback may finish after close.
  Its result cannot restart delivery. Final release also closes the
  registration once RPC observes the loss of the last reference.

These are design decisions for [#1075](https://github.com/wetware/ww/issues/1075).
The original streaming schema remains available to reproduce the comparison.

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
  Checkpoint 4 compares an ordinary `-> ()` callback with the same inputs.
  Local streaming completion does not establish remote backpressure.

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
   targets for every publication, one cancellation per slot, both empty
   slots and all three exit codes.

This test covers controlled, non-overloaded delivery. It does not qualify
loss, slow consumers, queue budgets, automatic teardown or epoch retirement.

## Checkpoint 3 · Authority confinement

The same `topic-fanout` target runs two [native confinement tests](host/confinement.rs)
against the [P3 Cell roles](src/access.rs). Both tests use the original
`topic.capnp`. The extra [Relay schema](relay.capnp) belongs only to the
delegation test. Neither test starts a network service.

### Observed behavior

* A Cell granted only `Topic.name` read `same`. Looking up that text in
  the graft returned no grant. Publish and subscribe attempts did not
  reach the Topic server. The fixture supplies no Router.
* The subscribe-only Cell registered, received `forwarder` and `delegate`
  in order, and cancelled. It could neither publish nor read the name.
* The native Relay returned an unrestricted Topic through a guarded
  reference. Its publish-only result denied subscription through both
  the promise pipeline and the resolved reference. The first Cell passed
  the result back to the Relay. The Relay delegated that exact reference
  to a second Cell without adding another policy. Both Cells published.
  Revoking the original grant invalidated the delegated, returned and
  pipelined references.
* Two distinct `Topic(Payload)` servers returned `same`. Both combined
  grants published and subscribed. Each callback received its own bytes.
  The Cells check for extra messages until each callback is released.
  After the first revocation, the second grant still published and
  delivered. A separate publish-only grant on the first server worked
  after each revocation. A repeated graft returned the same revoked
  reference. The harness checks the exact dispatch trace and method counts.
* The callback accepted `Consumer.consume`. Casts to publish, subscribe,
  name and cancel failed. The returned handle accepted cancellation.
  A pipelined subscription attempt and resolved Topic calls on the handle
  failed, including under a combined grant.

### Interpretation and limits

**Bindings.** The generator supports the tested inheritance, result and
pipeline shapes. `Subscriber(Payload).subscribe` and `Subscriber(Frame).subscribe`
share the same interface ID and ordinal. The same holds for corresponding
`Consumer.consume` and `Topic.name` instantiations. Casting a denied reference
to either subscriber type produced the same permission denial. The tests
use separate capability references and guards for scope. Method keys
cannot enforce a type brand or validate message contents.

**Transport.** The name-only Cell tries a generated streaming publish.
Completion can indicate available send capacity. The native trace checks
that no publication reached the server. The policy observer counts exactly
two denied publish attempts, including the streaming call. For an explicit
verdict the
[shared probes](src/confinement.rs) also send the generated publish request
through its ordinary RPC hook and await the response. Permission checks
require the denial marker and method key. Revocation checks require
`TargetRevoked`. Disconnects and unimplemented methods fail these checks.

**Enforcement.** The existing `membrane_with_guarded_handoff` preserves
restrictions on results and handoffs. The outbound policy does not narrow
a caller-supplied callback. The Cell wraps its callback with a consume-only
policy. The experimental server wraps each returned handle with a cancel-only
policy because a combined parent grant permits more methods. The tests
count cancellation calls before the server checks whether the handle is
still active. A revoked call must never reach that check. The Cells
cancel registrations before revoking combined grants. Checkpoints 4 and 5 exercise
pressure and teardown separately.

## Checkpoint 4 · Bounded fan-out

The same `topic-fanout` target runs `pressure::admission_boundaries` and
`pressure::bounded_fanout`. See [the comparison](pressure.md) for reproduction
commands, measurement definitions and results.

## Checkpoint 5 · Lifecycle and teardown

The [lifecycle test](host/pressure/lifecycle.rs) uses ordinary
`consume(T) -> ()` with one outstanding callback per registration. It reuses
the checkpoint 4 queue, dispatch code and Cell assignment mechanism.
See [teardown semantics and results](lifecycle.md). The streaming comparison
remains available as evidence. The [checkpoint 4 measurements](checkpoint4.csv)
contain all 312 subscriber rows from the original six runs.
