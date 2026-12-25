# Fixture harness for revised Survey v1 protocol qualification.
@0xe85582ef50da9400;


# Wire contract: full packed Cap'n Proto datagram.
struct Advertisement @0xa4d55c87d7f3b921 {
  peerId @0 :Data;
  transports @1 :List(Data);
}

struct Packet @0x9e6f2d65d2b4471c {
  request @0 :Bool;
  distance @1 :UInt8 = 32;
  origin @2 :UInt32;
  advertisement @3 :Advertisement;
}

enum Transport {
  tcp @0;
  quicV1 @1;
}

struct Address {
  union {
    ipv4 @0 :UInt32;
    ipv6 @2 :Data;
  }
  port @1 :UInt16;
}

interface SurveySink {
  submit @0 (peerId :Data, transport :Transport, destination :Address) -> ();
  # Propose a binary PeerID, transport kind and destination. The Host fixes
  # the interface generation and validates eligibility. Success admits a hint.
}

struct Interface {
  generation @0 :UInt64;
  topic @1 :Capability;
  sink @2 :SurveySink;
  listenSuffixes @3 :List(Data);
}

interface Interfaces {
  watch @0 (after :UInt64) -> (revision :UInt64, interfaces :List(Interface));
}

interface Connectivity {
  watch @0 (after :UInt64) -> (revision :UInt64, connected :Bool);
}

struct Config {
  peerId @0 :Data;
  origin @1 :UInt32;
  seed @2 :UInt64;
  startupJitterMinMs @3 :UInt64;
  startupJitterMaxMs @4 :UInt64;
  replyDelayMaxMs @5 :UInt64;
  refreshMinMs @6 :UInt64;
  refreshMaxMs @7 :UInt64;
  suppression @8 :UInt16;
  retryOffsetsMs @9 :List(UInt64);
  warningIntervalMs @10 :UInt64;
  measure @11 :Bool;
  progress @12 :Bool;
}

interface ConfigServer {
  get @0 () -> (config :Config);
}

enum WarningKind {
  publishSaturated @0;
  sinkSaturated @1;
}

struct Metrics {
  decodeNanos @0 :UInt64;
  stateNanos @1 :UInt64;
  encodeNanos @2 :UInt64;
  publishNanos @3 :UInt64;
  sinkNanos @4 :UInt64;
  callbackNanos @5 :UInt64;
  callbacks @6 :UInt64;
  inbound @7 :UInt64;
  publishes @8 :UInt64;
  nominations @9 :UInt64;
  inboxDrops @10 :UInt64;
  inboundValid @11 :UInt64;
  inboundMalformed @12 :UInt64;
  inboundIneligible @13 :UInt64;
  inboundSelf @14 :UInt64;
  requestsScheduled @15 :UInt64;
  repliesSuppressed @16 :UInt64;
  publishAttempted @17 :UInt64;
  publishAdmitted @18 :UInt64;
  publishSaturated @19 :UInt64;
  publishRevoked @20 :UInt64;
  publishInvalid @21 :UInt64;
  publishFailed @22 :UInt64;
  sinkAttempted @23 :UInt64;
  sinkAdmitted @24 :UInt64;
  sinkSaturated @25 :UInt64;
  sinkRevoked @26 :UInt64;
  sinkInvalid @27 :UInt64;
  sinkFailed @28 :UInt64;
  warningsEmitted @29 :UInt64;
  subscriptionsStarted @30 :UInt64;
  subscriptionsCancelled @31 :UInt64;
}

struct Command {
  union {
    advance @0 :UInt64;
    exit @1 :Void;
    resetMetrics @2 :Void;
    reportMetrics @3 :Void;
  }
}

interface Control {
  next @0 () -> (command :Command);
  progress @1 (tick :UInt64, nextDeadlineMs :UInt64) -> ();
  report @2 (metrics :Metrics) -> ();
  warn @3 (kind :WarningKind, nowMs :UInt64, dropped :UInt64) -> ();
}
