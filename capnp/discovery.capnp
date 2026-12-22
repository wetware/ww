# Interface-scoped discovery. The Host delegates Topic(Datagram)
# and CandidateSink independently. Neither grant authorizes a dial.

@0xacab3f1064b59511;

struct SocketAddress @0xf1ca5a6213a1824c {
  # The grant selects the interface, even for link-local addresses.
  union {
    ipv4 @0 :UInt32;  # First octet is the high byte.
    ipv6 @2 :Data;    # Exactly 16 network-order bytes, no zone identifier.
  }
  port @1 :UInt16;
}

struct Datagram @0xdaef941cacaf24c9 {
  data @0 :Data;
  source @1 :SocketAddress;  # Observed UDP sender. Ordinary data, no authority.
}

interface CandidateSink @0x903644046d2ae01c {
  submit @0 (peerId :Data, destination :SocketAddress) -> ();
  # Propose a binary libp2p PeerID and TCP destination. The sink fixes the
  # interface generation. No prior datagram is required. Success acknowledges
  # local admission only. A hint confers no identity, membership or execution rights.
}

using Topic = import "topic.capnp".Topic;

struct Interface @0xf4320f697ef5b254 {
  # Opaque correlation key within this view. A replacement gets a fresh key.
  # Only the references confer authority. Both belong to the same generation.
  generation @0 :UInt64;
  topic @1 :Topic(Datagram);
  sink @2 :CandidateSink;
}

interface Interfaces @0xc8affed2ac097d5a {
  watch @0 (after :UInt64) -> (revision :UInt64, interfaces :List(Interface));
  # Zero requests a complete initial snapshot, possibly empty. Older revisions
  # return the latest snapshot. The current revision waits for a change.
  # Future revisions fail. Use one outstanding call per view across aliases.
  # Changes may coalesce. Retirement revokes grants independently of reads.
}
