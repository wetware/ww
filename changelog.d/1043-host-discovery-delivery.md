- Deliver Host `Interfaces` and `Connectivity` discovery capabilities through
  root Membrane extras to PID0 only when `/boot/discovery.wasm` selects
  activation and shared endpoint configuration is not `off`, using
  per-generation interface observation, multicast Topics and production
  `DiscoverySink` wiring with narrow discovery grants, shared endpoint and
  opt-out semantics, CidTree-compatible PID0 component detection, and
  end-to-end production PID0/Survey Cell qualification; stock activation is
  delivered in the subsequent stock discovery activation change
  ([#1043](https://github.com/wetware/ww/issues/1043)).
