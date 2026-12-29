# Compilation and execution

## What happens when you run a file?

Consider the [one-byte command](/docs/how-to/pipes/).

```sh
printf 'Hi' | ww run first.glia
```

The source comes from the local file. The two bytes from `printf` are waiting for your program. They never become input to the Glia parser.

1. The installed toolchain selects one compiler generation. The standard library is the ordinary `lib/glia/stdlib` directory in the same effective FHS.
2. The frontend reads the source, checks it and lowers the program to WebAssembly text for the command interface.
3. The builder supplies the component interface. The assembler encodes the component and checks that it is valid for the target.
4. The launcher requests permission to run those exact bytes. If granted, the program receives its own arguments and streams.

The command writes H. The compiler never needed access to the stream carrying Hi to decide what the program meant.

Explicit compilation stops after the build and saves the component. That makes it possible to review the resulting artifact, distribute it or run it repeatedly with different inputs. See [commands and compiler](/docs/reference/commands/).

## Can I borrow your compiler?

The same distinction applies to the [compiler-sharing demonstration](/#closing). You can grant a teammate permission to run the build pipeline. They supply source and receive a component. Running that component on the provider’s machine takes a separate grant.

In that scenario the provider sees the submitted source. The local browser exercises on this site never send your input to a remote compiler.
