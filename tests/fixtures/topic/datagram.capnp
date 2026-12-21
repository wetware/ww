@0xb294731c44f54508;

# Fixture only. IPv4 addresses use the first octet as the high byte.
struct SocketAddress {
  ipv4 @0 :UInt32;
  port @1 :UInt16;
}

struct Datagram {
  data @0 :Data;
  source @1 :SocketAddress;
}

# Independently delegated. The sink fixes the interface generation and TCP.
interface CandidateSink {
  submit @0 (peerId :Data, destination :SocketAddress) -> ();
}
