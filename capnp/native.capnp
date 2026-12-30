@0xd3f8a1c2b4e60719;

# Private Host-to-supervisor wire protocol derived from the Apache-2.0
# round 2 Linux supervisor. Never export this bootstrap to a session.
using System = import "system.capnp";

struct NativeLimits {
  # All ceilings are mandatory. Zero is rejected.
  memoryBytes @0 :UInt64 = 0;
  pidsMax @1 :UInt64 = 0;
  cpuQuotaMicros @2 :UInt64 = 0;
  cpuPeriodMicros @3 :UInt64 = 0;
  # Both cpu fields are needed to set cpu.max.
  nofile @4 :UInt64 = 0;
  wallMillis @5 :UInt64;
}

struct BindMount {
  source @0 :Text;
  target @1 :Text;
  readonly @2 :Bool = true;
}

interface NativeCell {
  # Capability exported by a native Cell through its bootstrap connection.
  status @0 () -> (info :Text);
  echo @1 (data :Text) -> (data :Text);
}

struct CleanRefusal {
  # No Process was published. The supervisor verified the slot is idle.
  reason @0 :Text;
}

interface NativeExecutor {
  # An image-bound executor. The supervisor prepares and verifies the
  # digest-pinned image before it serves this capability.
  spawn @0 (
    args :List(Text),
    env :List(Text),
    cwd :Text = "/",
    membrane :System.Membrane,
    limits :NativeLimits,
    binds :List(BindMount),
    pipeStderr :Bool = false,
    acceptCleanRefusal :Bool = false
  ) -> (process :System.Process, instanceId :System.CellInstanceId,
        cleanRefusal :CleanRefusal);
  # Ordinary adapters receive stdio only. Direct bootstrap requires a
  # separately authorized supervisor session. The trial rejects all binds.

  image @1 () -> (digest :Text, rootfs :Text, cellSha256 :Text,
                  platform :Text, manifestDigest :Text, configDigest :Text,
                  supportsWallLimit :Bool);
  # digest is the requested pinned OCI index digest. rootfs identifies the
  # prepared materialized rootfs. cellSha256 identifies the injected static
  # bootstrap shim.
}
