# Application dictionary used by the untrusted-client demonstration.

@0x84305714177cbba9;

interface Dictionary {
  lookup @0 (word :Text) -> (entry :Entry);
}

interface Entry {
  read @0 () -> (definitions :List(Text));
  update @1 (definitions :List(Text)) -> ();
}
