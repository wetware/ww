@0xcd3bc6bb2927b8fc;

# Harness only. Each next call confirms completion of the previous command.
enum Command {
  cancel @0;
  dropOne @1;
  dropLast @2;
  checkRevoked @3;
  checkStale @4;
  checkReleased @5;
  finish @6;
  exit @7;
  replace @8;
  checkFailed @9;
}

interface Control {
  next @0 () -> (command :Command);
  entered @1 (sequence :UInt64) -> ();
  connected @2 (connected :Bool) -> ();
  listeners @3 (revision :UInt64, interfaces :List(InterfaceListeners)) -> ();
}

struct InterfaceListeners {
  generation @0 :UInt64;
  suffixes @1 :List(Data);
}
