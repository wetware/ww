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
