@0x8d333950558bf4ff;

using T = import "topic.capnp";

# Test-only handoff. The underlying server returns a full Topic. The
# membrane on Relay must narrow the returned reference before use.
interface Relay {
  get @0 () -> (topic :T.Topic(T.Payload));
  forward @1 (topic :T.Topic(T.Payload)) -> ();
}

# Opaque handoff for the production bindings. The Host and Cell use
# their respective shared Topic clients on the transferred hook.
interface Handoff {
  get @0 () -> (grant :Capability);
  forward @1 (grant :Capability) -> ();
}
