@0xd7f1ceeda30b1eee;

interface Publisher {
  publish @0 (msg :Data) -> stream;
}

interface Consumer(T) {
  consume @0 (msg :T) -> stream;
}

interface Subscription {
  cancel @0 () -> ();
}

interface Subscriber(T) {
  subscribe @0 (consumer :Consumer(T)) -> (subscription :Subscription);
}

interface Topic(T) extends(Publisher, Subscriber(T)) {
  name @0 () -> (name :Text);
}

struct Payload {
  data @0 :Data;
}

struct Frame {
  sequence @0 :UInt64;
  data @1 :Data;
}
