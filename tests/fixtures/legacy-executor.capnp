@0xfd7ee007b55f9982;

# Frozen bytecode-only Runtime. Keep the Data pointer at parameter slot zero.
interface Runtime @0x87384748df10173c {
  load @0 (wasm :Data) -> (executor :Executor);
}

# Frozen Executor wire surface before withLimits. The test passes the Membrane
# and Process pointers as capabilities so this schema can compile independently.
interface Executor @0xbfa37c1e99b4a492 {
  spawn @0 (args :List(Text), env :List(Text), membrane :Capability,
            fuelPolicy :FuelPolicy, pipeStderr :Bool = false) -> (process :Capability);
  bytecodeCid @1 () -> (cid :Text, supportsPipedStderr :Bool);
}

struct FuelPolicy {
  union {
    scheduled @0 :Void;
    oneshot @1 :OneshotFuel;
  }
}
struct OneshotFuel {
  totalBudget @0 :UInt64;
  maxPerEpoch @1 :UInt64;
  minPerEpoch @2 :UInt64;
}

# Test-only writers for malformed withLimits inputs.
struct RawParams {
  lifetime @0 :AnyPointer;
  perEpoch @1 :AnyPointer;
}
struct RawTag {
  discriminant @0 :UInt16;
}

# Test-only writer for malformed Executor.spawn inputs. The pointer and data
# layout matches Executor.spawnParams while permitting invalid pointer kinds.
struct RawSpawnParams {
  args @0 :AnyPointer;
  env @1 :AnyPointer;
  membrane @2 :Capability;
  fuelPolicy @3 :FuelPolicy;
  pipeStderr @4 :Bool = false;
}
