@0xec6bcac05a4f37d1;

using System = import "/system.capnp";

# Test-only handoff. Only PID0 receives this capability.
interface Registrar {
  install @0 (policy :System.AuthPolicy) -> ();
}

# Hold one authorization across an epoch change without timing assumptions.
interface Barrier {
  entered @0 () -> ();
}

interface Service {
  open @0 () -> (leaf :Leaf);
}

interface Leaf {
  read @0 () -> (value :UInt32);
  write @1 (value :UInt32) -> ();
}

interface Delegate {
  check @0 () -> (value :UInt32, leaf :Leaf);
}
