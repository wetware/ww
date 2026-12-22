@0x8d0948dd4331651a;

using Discovery = import "/discovery.capnp";
using Topic = import "/topic.capnp".Topic;

# Fixture only. Generation is a correlation key within this view.
struct Interface {
  generation @0 :UInt64;
  topic @1 :Topic(Discovery.Datagram);
  sink @2 :Discovery.CandidateSink;
}

interface Interfaces {
  # Zero reads the current snapshot. Future revisions are invalid.
  watch @0 (after :UInt64) -> (revision :UInt64, interfaces :List(Interface));
}
