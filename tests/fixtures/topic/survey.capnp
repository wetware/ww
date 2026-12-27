# Fixture-local Survey wire experiment. Full coverage ignores origin today.
# Version 1 messages carry an explicit version and bounded byte strings.
@0xbc1b899d8d6d0c62;

const version :UInt8 = 1;

struct Packet {
  version @0 :UInt8;
  namespace @1 :Data;
  origin @2 :UInt32;
  union {
    request @3 :Request;
    advertisement @4 :Advertisement;
  }

  struct Request {
    peerId @0 :Data;
  }

  struct Advertisement {
    peerId @0 :Data;
    tcpPort @1 :UInt16;
  }
}
