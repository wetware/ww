# Find out why a command failed

Keep the source and input constant. Change one step at a time.

1. Compile [first.glia](/docs/how-to/pipes/) to a fresh destination. If compilation fails, read the first diagnostic on standard error. Check the source location, selected library and access to the compiler.
2. After a successful build, run the exact file you just produced.
3. Supply known input and inspect the output bytes. A read from an open terminal can wait indefinitely.

```sh
ww glia compile first.glia -o check.wasm &&
  printf 'OK' | ww run check.wasm
```

Expect **O**. The `&&` prevents an old component from running after a failed build. If the build succeeds but launch is denied, check execution authority on the selected Host. Changing the program’s return type won’t grant it permission to run.

For a diagnostic that points into a helper, [trace the first unexpected effect](/docs/reference/diagnostics/#trace-an-unexpected-effect).
