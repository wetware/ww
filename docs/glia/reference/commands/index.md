# Commands and compiler

A command starts at `main ()` and returns unit. Producing a component, starting a process and writing to a stream are separate actions.

## main

The smallest successful command has no output.

```glia example=115 mode=f scenario=normal input=
let main () = ()
```

*Expected value ()*

A successful return completes the command. An escaping typed failure produces an unsuccessful completion. A numeric exit status alone cannot tell you which source failure occurred. Returning an integer from `main` is a type error.

## Standard streams

This command copies **at most one byte**. It accepts a zero byte, handles clean EOF and leaves everything after the first byte unread.

```glia example=116 mode=f scenario=normal input=00ff
let main () =
  Option::fold () (func b -> perform IO::write_byte b)
    (perform IO::read_byte ())
```

*Expected value () · Input 00 ff · Output 00*

The browser shows the result value and output separately. On a terminal, only the output bytes go to stdout. The stream operations grant no permission to start processes or contact peers. See [IO::read_byte](/docs/reference/api/#ioread_byte).

## ww compile

**Planned installed workflow.** Save a complete command as `copy.glia`. The [CLI target](https://github.com/wetware/ww/issues/868) accepts Glia source or, with `--from-wat`, WebAssembly text.

```sh
ww compile copy.glia -o copy.wasm
ww run copy.wasm
```

With a live terminal the example waits for input or EOF. Starting the compiled component requires an execution grant. Receiving the component alone conveys no authority to run it.

```sh
ww compile --from-wat copy.wat -o copy.wasm
```

This second form takes a complete WAT input. Inline WAT inside a Glia function is a separate design proposal. Successful builds replace the destination only after final validation. Earlier failure or cancellation must preserve the previous output.

## Availability

The command pipeline targets a portable WASI component. The [packaging plan](https://github.com/wetware/ww/issues/867) binds the tools and required libraries to one authenticated generation. These examples describe the intended installed contract. The notebook never invokes an installed compiler.
