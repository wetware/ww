- Change the execution wire protocol and require `/ww/0.3.0/terminal` for login.
  Rebuild the Host, CLI, PID0, policies, services and Glia consumers together.
  The Host issues scoped Wasm grants, checks listener targets before registration
  and withholds container execution. Use `Executor.executableCid` for binary
  identity and `withLimits` for fuel restrictions before spawning.
