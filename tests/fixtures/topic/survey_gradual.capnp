# Experimental additive Survey schema for Gradual distance and combined frames.
# Old v1 readers ignore the appended fields. An absent field decodes as zero:
# distanceCode 0 = full coverage (32), 1..=33 = distance (code - 1).
# requestDistanceCode 0 = advertisement only, 1..=33 = distance (code - 1).
@0xc19ebd69f1922a8f;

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
    distanceCode @1 :UInt8 = 0;
  }

  struct Advertisement {
    peerId @0 :Data;
    tcpPort @1 :UInt16;
    requestDistanceCode @2 :UInt8 = 0;
  }
}
