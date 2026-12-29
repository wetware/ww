- Retire obsolete interactive PID0 input consumption: `ww boot` no longer
  detects a terminal stdin (`is_interactive`, `WW_TTY`), no longer bridges the
  host terminal into the kernel Cell, and no longer sets `WW_TTY` in the guest
  environment. The kernel Cell receives an immediately closed stdin, and the
  packaged PID0 awaits forever instead of ending on stdin EOF. Foreground and
  daemon invocations now share equivalent generation-replacement semantics: a
  successful replacement keeps the invocation alive and logs
  `generation_replaced`. Event code 5 (`interactive_replaced`) is retired and
  must not be reused
  ([#1368](https://github.com/wetware/ww/pull/1368)). Terminal-aware stderr logging is unchanged.