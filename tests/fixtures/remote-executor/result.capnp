@0xd131bae870e46976;

interface ResultSink {
  submit @0 (token :Data, value :UInt64) -> ();
  unrelated @1 () -> ();
  # Denial probe. Host B excludes this method from the delegated reference.
}
