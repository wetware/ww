@0x8d333950558bf4ff;

using T = import "topic.capnp";

# Test-only handoff. The underlying server returns a full Topic. The
# membrane on Relay must narrow the returned reference before use.
interface Relay {
  get @0 () -> (topic :T.Topic(T.Payload));
  forward @1 (topic :T.Topic(T.Payload)) -> ();
}
