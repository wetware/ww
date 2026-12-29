# Diagnostics

Identify which step rejected the program before changing the code. A successful parse establishes only that the source has a recognized shape.

## Where did it stop?

Start with the last thing you know worked. The symptom descriptions here are paraphrases. Exact wording depends on the client and profile.

| Last known success | Next question |
| --- | --- |
| The editor saved the file. | Did the command read that path? |
| The parser accepted it. | Do the names resolve and do the types agree? |
| The checker accepted it. | Did the build finish and commit the output? |
| The component was produced. | Did the Host authorize execution of those bytes? |
| The program started. | Was it waiting for input, missing a grant or reporting a failure? |

A visible output file may predate the most recent attempt. If you’re unsure, [separate compilation from execution](/docs/how-to/failed-command/).

## Checked subset

For examples labeled **Source checked**, the [source checker](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/source-analysis.md) accepts sequential unary definitions and calls, local and top-level bindings, discards, unqualified names, grouping, unit and signed integer literals. It checks unused initializers. A command needs a single `main ()` returning unit.

This is a historical check of the original examples. It does not define the R3 language. At [revision 33d1a53](https://github.com/wetware/ww/pull/1118), arithmetic expressions, pairs, multiple parameters or arguments, `func`, qualified names, `perform` and `!pure` are outside this source-checking subset. The parser recognizes them. The teaching evaluator can demonstrate them.

## Common failures

| Observation | Check |
| --- | --- |
| Syntax error | Close the indicated group. Check the preceding definition for a missing `in`. |
| Unresolved name | Check spelling and whether the binding is already in scope. |
| Value is not callable | Check whether a local binding hides the intended function. |
| Entry rejected | Use `let main () = ...` with a unit result. |
| Unsupported form | Check the selected profile before rewriting valid source. |
| Resource limit | The checker stopped without a language verdict. |
| Missing grant | Check the supplied reference and the operations it exposes. |

## One binding, two types

**Rejected by the Rust checker.** The expression `id id` computes a value. Its first use fixes the argument type to an integer. The final call tries to supply unit instead.

```
let id x = x
let main () =
  let f = id id in
  let _ = f 1 in
  f ()
```

Replace `let f = id id in` with `let f = id in`. The alias preserves the original function’s ability to accept different types at the two calls. The browser evaluator does not enforce this rule.

## Missing permissions

A valid program may still lack the grant it needs. In [the downloader](/docs/tutorials/downloader/#24-pick-up-where-you-left-off), select **No Jo grant**. The simulated operation stops before sending the request. A timeout instead means a request was attempted and no timely answer arrived.

## The parser asks for in

If the parser reports a missing `in` at the end of the input, look back at the last local binding. A local binding must say which expression uses the new name.

```glia example=405 mode=syntax scenario=normal input=
let double n =
  let factor = 2
  n * factor
```

*Syntax error expected · Missing in*

Add `in` after 2. Then put `let result = double 7` on a new top-level line and run again. Expect **14**. Indentation helps the reader, but the parser needs the delimiter.

## A value is being called

A parameter can hide an outer function. The next example is a deliberate error.

```
let double n = n * 2
let apply double = double 3
let result = apply 7
```

Inside `apply`, the name `double` refers to its parameter. Calling `apply 7` would try to use 7 as a function. Decide which argument you intended.

- To pass a function, write `apply double`. The result is 6.
- To pass a number, define `let apply n = double n`. Now `apply 7` gives 14.

## A pipeline stage expects another type

**Library sketch.** Find the first place the previous result can’t be the next stage’s input.

```
items | List::length | List::reverse
```

`List::length` produces an integer. `List::reverse` expects a list. If all you need is the count, remove the reversal. If you need the reversed list, remove the length call. Reversing the list before counting would do unnecessary work.

## Trace an unexpected effect

```
let next () = perform IO::read_byte ()
let inspect f !pure = f ()
let result = inspect next
```

Start at the last line. `inspect` invokes the function it receives. Here that function is `next`, which reads input. This use is incompatible with `!pure`.

Move the read to the caller and pass the result to the pure calculation.

```glia example=406 mode=f scenario=normal input=00
let number value !pure = Option::fold (-1) Byte::to_i32 value
let result = number (perform IO::read_byte ())
```

*Expected value 0 · Input 00*

The read still happens. Only `number` is pure. The notebook displays the value. Confirm the effect restriction with the installed checker.

## A module cannot be found

Check the fully qualified name, exported member and the effective FHS library used by the command or shell. Compare `lib/glia/stdlib` under the effective FHS for each check. Importing an unsupported module or adding a file to the wrong root cannot add it to a library.

- **Missing dependency.** Resolve the first missing module before investigating errors from its dependents.
- **Ambiguous identity.** Find the two declarations or files claiming the same module. Don’t rely on search order.
- **Cycle.** Follow the dependency chain back to its first repeated module. Move a shared definition into a dependency both sides can use.
- **Wrong library.** An overlay at `lib/glia/stdlib` intentionally changes the library. Remove it and restart to recover the original library.

If the name resolves but an operation is denied, check [the grant](/docs/reference/diagnostics/#missing-permissions) instead.

## The old binary still runs

`ww run hello.glia` runs the source you just saved. `ww run hello.wasm` runs the component you last built successfully. The two files can describe different programs.

```sh
ww glia compile hello.glia -o hello.wasm &&
  ww run hello.wasm
```

If compilation fails, the second line won’t run. If it succeeds and launch fails, check execution authority independently.

## Nothing appears on the terminal

1. Check whether `main` writes anything. Returning `()` is silent.
2. If the program reads input, give it a finite stream. An empty open pipe may wait, while a closed empty pipe reports EOF.
3. Inspect raw output with `od -An -tx1`. A zero byte is invisible.
4. Check standard error and the program’s status. A failed operation may have emitted a prefix before stopping.

In the notebook, read **Value** and **Output** separately. If a command produced `()` and output `41`, it completed and wrote A.
