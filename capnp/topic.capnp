# A provisioner delegates a preconfigured Topic or a subset of its methods.
# The capability reference identifies the grant. Generic arguments do not
# distinguish method IDs.

@0x9afc2c7ae7252385;

interface Publisher @0xc91c66f7f7071d03 {
  publish @0 (msg :Data) -> ();
  # Success acknowledges admission only, even with zero subscribers. Never
  # wait for consumption. Denial, revocation, oversized messages and rate
  # limits reject the call. Transport failure can leave admission unknown.
  # Do not retry automatically.
}

interface Consumer @0xe5844f47eb7c11d3 (T) {
  consume @0 (msg :T) -> ();
  # Acknowledge one delivery. Each subscription permits one outstanding
  # callback. The acknowledgement stays between the Consumer and the Topic.
}

interface Subscription @0x8ac8e17b195f7ada {
  cancel @0 () -> ();
  # Idempotently stop this subscription. Releasing the last reference also
  # ends it. An in-flight callback may finish but cannot start another.

  wait @1 () -> ();
  # Observe termination without retaining the subscription. Concurrent and
  # repeated waits are allowed. Cancellation and final release succeed.
  # Callback failure, revocation, retirement and shutdown fail the RPC.
  # Waiting does not drain callbacks or confirm delivery.
}

interface Subscriber @0x809872245ce11247 (T) {
  subscribe @0 (consumer :Consumer(T)) -> (subscription :Subscription);
  # Retain the handle to keep the subscription active. Each subscription
  # has an independent bounded FIFO. Delivery is ordered and best effort.
}

interface Topic @0xc9e06d94cc11ba5e (T) extends(Publisher, Subscriber(T)) {
  name @0 () -> (name :Text);
  # Immutable description only. Equal names can refer to independent scopes.
}

# Receive type for topics that deliver the published bytes unchanged.
struct Payload @0x911132c76a27cfcd {
  data @0 :Data;
}
