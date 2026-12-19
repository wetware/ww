@0x86eff2f6c31207b6;

using T = import "topic.capnp";

interface AckConsumer(TMsg) {
  consume @0 (msg :TMsg) -> ();
}

interface AckSubscriber(TMsg) {
  subscribe @0 (consumer :AckConsumer(TMsg)) -> (subscription :T.Subscription);
}

# Out-of-band test controls. No control capability travels in a Frame.
interface Driver {
  next @0 () -> (count :UInt32, size :UInt32);
}

interface Meter {
  ready @0 () -> (); # Wait for the harness to drain both lanes.
  hold @1 () -> ();  # Stall the first callback until the harness releases it.
  observed @2 (sequence :UInt64, size :UInt32) -> stream;
}
