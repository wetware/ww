# Fixture-only configuration and virtual-time controls for the Survey Cell.
@0xe7a13002c2dfc334;

enum Codec {
  capnpPacked @0;
  compact @1;
}

struct SurveyConfig {
  peerId @0 :Data;
  tcpPort @1 :UInt16;
  origin @2 :UInt32;
  seed @3 :UInt64;
  namespace @4 :Data;
  codec @5 :Codec;
  startupJitterMaxMs @6 :UInt64;
  replyDelayMaxMs @7 :UInt64;
  refreshMinMs @8 :UInt64;
  refreshMaxMs @9 :UInt64;
  suppression @10 :UInt16;
  requestOffsetsMs @11 :List(UInt64);
  measure @12 :Bool;
  progress @13 :Bool;
}

interface Config {
  get @0 () -> (config :SurveyConfig);
}

struct Command {
  union {
    advance @0 :UInt64;
    contact @1 :Void;
    exit @2 :Void;
    resetMetrics @3 :Void;
    reportMetrics @4 :Void;
  }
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
}

interface Control {
  next @0 () -> (command :Command);
  # Called after each processed input or command. nextDeadlineMs is 0xffffffffffffffff
  # when no timer remains.
  progress @1 (tick :UInt64, nextDeadlineMs :UInt64) -> ();
  report @2 (metrics :Metrics) -> ();
}
