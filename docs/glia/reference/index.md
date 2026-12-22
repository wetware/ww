# Language and shell reference

Look up a name, check what a call can do, or find out why a program was rejected. For a guided introduction, start with [Learn Glia](/docs/tutorials/).

## Expressions

- [Syntax and operators](/docs/reference/syntax/) · Check how an expression groups and when a space changes its meaning.
- [Bindings and functions](/docs/reference/functions/) · Follow a name through its scope or supply arguments one at a time.
- [Types and effects](/docs/reference/types/) · Find out what Glia infers and what a pure function may do.

## Sessions and commands

- [Shell](/docs/reference/shell/) · See what the shell remembers after a successful submission or a failed check.
- [Commands and compiler](/docs/reference/commands/) · Run a source file, connect streams or build a reusable component.
- [Diagnostics](/docs/reference/diagnostics/) · Tell a syntax error from a type error, an unsupported feature or a missing grant.

## Standard library

- [API reference](/docs/reference/api/) · Look up byte conversions and I/O or explore the proposed list and map operations.

| Name | Use |
| --- | --- |
| [Byte::of_i32](/docs/reference/api/#byteof_i32) | Check whether an integer fits in one byte. |
| [Byte::to_i32](/docs/reference/api/#byteto_i32) | Get the unsigned value of a byte. |
| [Option::fold](/docs/reference/api/#optionfold) | Supply a fallback or use the byte you received. |
| [IO::read_byte](/docs/reference/api/#ioread_byte) | Read the next byte or observe the end of input. |
| [IO::write_byte](/docs/reference/api/#iowrite_byte) | Write one byte, without a newline. |

These five names make up the [first-command API](/docs/reference/api/). The profile supplies them before it checks your code. This initial set of names is called the **prelude**.

## Collections preview

[Lists](/docs/reference/api/#list) preserve playback order. [Maps](/docs/reference/api/#map) keep an inventory of available blocks. These proposed APIs are outside the first-command profile.

## What works where

**Browser.** Select **Run** to evaluate one example at a time using Glia’s syntax parser and a separate teaching evaluator. Every run starts fresh. The evaluator supplies byte streams and reports errors as it encounters them. It does no static type or effect checking.

**Source checker.** The [checked subset](/docs/reference/diagnostics/#checked-subset) covers a smaller set of programs. It can infer types and effects without running the program. **Source checked** applies to the original example at that revision. Edits run only in the teaching evaluator. **Phrase** marks interactive input. **Contract example** shows behavior specified for the first command beyond the current checker’s subset.

**First command.** The examples describe the [language contract](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/README.md). Compiler and shell pages mark planned installed behavior. A working browser example alone says nothing about installed support.
