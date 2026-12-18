# Diagnostics

Identify which step rejected the program before changing the code. A successful parse establishes only that the source has a recognized shape.

## Checked subset

The [source checker](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/source-analysis.md) accepts sequential unary definitions and calls, local and top-level bindings, discards, unqualified names, grouping, unit and signed integer literals. It checks unused initializers. A command needs a single `main ()` returning unit.

At [revision 33d1a53](https://github.com/wetware/ww/pull/1118), arithmetic expressions, pairs, multiple parameters or arguments, `func`, qualified names, `perform` and `!pure` are outside this source-checking subset. The parser recognizes them. The teaching evaluator can demonstrate them.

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

```glia
let id x = x
let main () =
  let f = id id in
  let _ = f 1 in
  f ()
```

Replace `let f = id id in` with `let f = id in`. The alias preserves the original function’s ability to accept different types at the two calls. The browser evaluator does not enforce this rule.

## Missing permissions

A valid program may still lack the grant it needs. In [the downloader](/docs/tutorials/downloader/#24-pick-up-where-you-left-off), select **No Jo grant**. The simulated operation stops before sending the request. A timeout instead means a request was attempted and no timely answer arrived.
