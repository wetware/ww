@0xc91f5a50be8877d2;

# Test-only structured session fixture for async AuthPolicy feasibility.
interface Leaf {
  read  @0 () -> (value :Text);
  write @1 (value :Text);
}

interface StructuredSession {
  capabilities @0 () -> (
    first :Leaf,
    second :Leaf
  );
}


# Pre-transport CandidateSink.submit argument layout for compatibility tests.
struct LegacySocketAddress @0x8f1d2c3b4a596877 {
  union {
    ipv4 @0 :UInt32;
    ipv6 @2 :Data;
  }
  port @1 :UInt16;
}

struct LegacySubmitParams @0x9a2b3c4d5e6f7081 {
  peerId @0 :Data;
  destination @1 :LegacySocketAddress;
}


# Retired pre-transport CandidateSink identity for dispatch rejection tests.
interface LegacyCandidateSink @0x903644046d2ae01c {
  submit @0 (peerId :Data, destination :LegacySocketAddress) -> ();
}

# Retired single-transport CandidateSink identity for list-contract rejection tests.
interface SingleTransportCandidateSink @0xb95ccb7e0f6ca6f5 {
  submit @0 (peerId :Data, destination :LegacySocketAddress, transport :UInt16) -> ();
}
