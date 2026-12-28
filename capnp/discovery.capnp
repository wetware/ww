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

enum Transport {
  tcp @0;
  quicV1 @1;
}

# Packed Cap'n Proto Survey v1 datagram. The multicast group and port select
# the namespace; no namespace field is carried on the wire. The standard
# decoder limits traversal to 128 words and nesting to 4, rejects frames over
# 512 bytes, truncation and trailing data. Request, distance and origin share
# the root's first data word; the optional advertisement is behind a separate
# pointer.
struct Advertisement @0xa4d55c87d7f3b921 {
  peerId @0 :Data;
  # Stable binary libp2p PeerID, 2..=64 bytes.
  transports @1 :List(Data);
  # Nonempty bounded list (at most 8, each at most 16 bytes) of binary
  # multiaddr transport suffixes. Each entry is exactly /tcp/<nonzero port> or
  # /udp/<nonzero port>/quic-v1. A suffix cannot carry a host, zone or /p2p
  # identity. The receiver combines the observed UDP source IP with each port.
}

struct Packet @0x9e6f2d65d2b4471c {
  request @0 :Bool;
  distance @1 :UInt8 = 32;
  origin @2 :UInt32;
  advertisement @3 :Advertisement;
  # Request-only has no advertisement. Advertisement-only and combined carry
  # one. distance 32 is full coverage; responders accept 0..=32 and compare
  # ((local_origin XOR requester_origin) >> distance) == 0. Origins are
  # independent random 32-bit values, stable throughout a sweep.
}

struct Candidate @0xf1a4f4ed2b45afb4 {
  transport @0 :Transport;
  destination @1 :SocketAddress;
}

# CandidateSink uses a fresh interface ID after changing submit from one
# transport candidate to a bounded single-peer candidate list. Alpha has no
# deployed consumers, so cross-version dispatch is rejected without
# compatibility methods, negotiation or legacy adapters.
interface CandidateSink @0xfefa1b3e2056ea3b {
  submit @0 (peerId :Data, candidates :List(Candidate)) -> ();
  # Propose one binary libp2p PeerID and a bounded nonempty list of eligible
  # TCP or QUIC v1 destinations for that peer. The sink fixes the interface
  # generation. The Host may pass the whole list to one libp2p dial so stock
  # transport selection/fallback applies. No prior datagram is required.
  # Success acknowledges local admission only. A hint confers no identity,
  # membership or execution rights. An omitted Candidate.transport reads as
  # tcp; unknown transport values are rejected.
}

using Topic = import "topic.capnp".Topic;

struct Interface @0xf4320f697ef5b254 {
  # Opaque correlation key within this view. A replacement gets a fresh key.
  # Only the references confer authority. Both belong to the same generation.
  generation @0 :UInt64;
  topic @1 :Topic(Datagram);
  sink @2 :CandidateSink;
  # Eligible binary multiaddr transport suffixes for this interface. Each
  # entry is exactly /tcp/<nonzero port> or /udp/<nonzero port>/quic-v1.
  # These are data only. An empty list permits request-only discovery.
  # Listener-only updates advance the revision without replacing grants.
  listenSuffixes @3 :List(Data);
}

interface Interfaces @0xc8affed2ac097d5a {
  watch @0 (after :UInt64) -> (revision :UInt64, interfaces :List(Interface));
  # Zero requests a complete initial snapshot, possibly empty. Older revisions
  # return the latest snapshot. The current revision waits for a change.
  # Future revisions fail. Use one outstanding call per view across aliases.
  # Changes may coalesce. Retirement revokes grants independently of reads.
}

interface Connectivity @0xd7c2b5a9e4f1736c {
  watch @0 (after :UInt64) -> (revision :UInt64, connected :Bool);
  # Zero returns the current snapshot. Older revisions return the latest.
  # The current revision waits for a change without polling. Future revisions
  # fail. Use one outstanding call per capability across aliases. Changes may
  # coalesce. connected is true while at least one authenticated,
  # protocol-compatible Wetware connection is established. Nominations and
  # pending dials do not qualify. Dropping the call cancels the wait.
}
