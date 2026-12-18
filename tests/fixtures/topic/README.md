# Experimental Topic bindings

This standalone fixture checks the Cap’n Proto contract on native Rust and
compiles the same client and two callback servers as an ordinary P3 Cell.
The native endpoint sends one fixed sample during subscription. It has no
message broker, registration table or transport policy.

From the repository root, run

```sh
cargo test --locked --manifest-path tests/fixtures/topic/Cargo.toml
make -f Makefile -f tests/fixtures/topic/probe.mk topic-probe
```

The second command requires the repository's [P3 toolchain](../../../scripts/build_wasip3_component.sh).
It builds and validates the component without launching it. The Cell expects
two explicitly delegated extras named `payload` and `frame`. Both topics
report the descriptive name `example`.

## Contract under test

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
