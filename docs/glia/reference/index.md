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

- [API reference](/docs/reference/api/) · Find functions by task and check their effects, imports and required capabilities.

| Name | Use |
| --- | --- |
| [Byte::of_i32](/docs/reference/api/#byteof_i32) | Check whether an integer fits in one byte. |
| [Byte::to_i32](/docs/reference/api/#byteto_i32) | Get the unsigned value of a byte. |
| [Option::fold](/docs/reference/api/#optionfold) | Supply a fallback or use the byte you received. |
| [IO::read_byte](/docs/reference/api/#ioread_byte) | Read the next byte or observe the end of input. |
| [IO::write_byte](/docs/reference/api/#iowrite_byte) | Write one byte, without a newline. |

These five names make up the [first-command API](/docs/reference/api/). The profile supplies them before it checks your code. This initial set of names is called the **prelude**.

## Collections and streams

[Lists](/docs/reference/api/#list) preserve playback order. [Maps](/docs/reference/api/#map) keep an inventory of available blocks. See [streams and text](/docs/reference/api/#streams-and-text) for the corresponding operations on incremental input. The R3 library extends the five-entry command profile. Example spellings for the wider inventory remain provisional.

[Shared collections](/docs/reference/api/#shared-collections) let cells work from the same immutable version. See how [a shared map and a shared vector](/docs/explanation/sharing/) describe one recording.

## What works where

| Environment | What a successful example establishes |
| --- | --- |
| [Homepage](/#shell) and [guided playground](/play/) | The scripted example followed its demonstration path. |
| Editable notebook | The bundled parser accepted the source and the teaching evaluator produced the displayed outcome for this input. |
| Source checked | The unchanged file passed static analysis at the revision identified under [Diagnostics](/docs/reference/diagnostics/#checked-subset). |
| Installed shell | The submission was accepted in that session, with its profile, existing bindings and grants. |
| Installed command | The selected toolchain built the program and the Host allowed this execution with these inputs. |

Each notebook Run starts fresh. A **Phrase** is an expression or definition you can explore on its own. A **Contract example** demonstrates intended behavior. Editing a source-checked example clears its check label. The notebook does no static type or effect checking.

**Reading R3 examples.** The installed workflows describe the R3 release contract. The first-command profile has a smaller grammar and a fixed five-entry prelude. Extended syntax follows the [language design](https://github.com/wetware/ww/blob/42e467f78d06cb6e6bc2bc6e24229bbd633fd81b/doc/glia/language-design.md). Library sketches show how those pieces fit together while names are under review. A browser result alone doesn’t qualify an installed example.
