# Syntax and operators

The notebook examples below use the first-command grammar. A source file in this grammar contains definitions. An interactive phrase can be one definition or one expression. A command also needs [an entry point](/docs/reference/commands/#main).

## Names

Start a name with an ASCII letter. Continue with letters, digits or underscores. Use `_` alone to discard a value. In this grammar the keywords are `let`, `in`, `func`, `perform` and `operation`. The spelling `!pure` is one token.

A qualified name has two parts separated by `::`. In `Byte::to_i32`, the module is `Byte` and the member is `to_i32`. The first grammar admits one such separator per name.

Whitespace separates tokens. A newline alone does not end an expression. A new top-level `let` begins a definition. A local definition needs [`in`](/docs/reference/functions/#local-names).

## Parentheses

| Form | Meaning |
| --- | --- |
| `()` | The single value of type `unit`. |
| `(x)` | Group an expression. |
| `(x, y)` | Construct one pair. Evaluate the left field first. |
| `f x y` | Apply two arguments in stages. |
| `f (x, y)` | Pass one argument containing two fields. |

## Precedence

From tightest to loosest, ordinary application binds before unary minus, then multiplication, then addition and subtraction. Operators on the same arithmetic level group from the left.

```glia example=101 mode=p scenario=normal input=
(1 + 2 * 3, (1 + 2) * 3)
```

*Expected value (7, 9)*

`f - 1` subtracts one from `f`. To pass a negative argument write `f (-1)`. In `perform IO::write_byte (convert n)`, the parentheses make the entire conversion the operation’s argument.

## Integer limits

Decimal literals must fit in the signed 32-bit range −2,147,483,648 through 2,147,483,647. Ordinary addition, subtraction, multiplication and negation wrap modulo 2³². A literal outside the range is an error, even if a later calculation would bring it back into range.

```glia example=102 mode=p scenario=normal input=
2147483647 + 1
```

*Expected value -2147483648*

The [first grammar](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/frontend-contract.md) has no division operator. Checked arithmetic and its typed failures belong to a later profile.

## Extended syntax

**R3 design.** These forms follow the [language design record](https://github.com/wetware/ww/blob/a1af11acad91a9c7474d88d46d9d952f6a84c961/doc/glia/language-design.md). The teaching notebook accepts a smaller grammar. Library names in the [collections walkthrough](/docs/tutorials/files/#12-follow-the-list) are provisional.

Use one bar to pass a value forward. In `xs | List::filter keep | List::length`, Glia evaluates `xs` once, builds `List::filter keep`, applies it to the saved list and passes the result to `List::length`. Start each continuation line with the bar. Group a pipeline before comparing its result, as in `(xs | List::length) == 4`.

Enclose match arms in braces. Start each arm with `case` and use `->` before its result. The same arrow separates the parameters of a `func` from its body.

### Records and maps

```
record peer {
  name string
  port i32
}

let jo = Peer{name: "Jo", port: 8080}
let moved = { jo with port: 8081 }
```

`jo.port` is still 8080. Write the opening brace against the constructor. A space in `Peer {name: "Jo", port: 8080}` has the same meaning. To pass a map to a capitalized constructor, group it as in `Some ({"A": 8})`. A space alone still gives you record syntax.

### When a space matters

| Write | To mean |
|---|---|
| `f[0]` | Index `f`. |
| `f [0]` | Call `f` with a one-element list. |
| `f x[0]` | Index `x` before calling `f`. |
| `(f x)[0]` | Index the result of the call. |
| `f"x"` | Construct an interpolated string. |
| `f "x"` | Pass a string to `f`. |

A comment between the value and the opening bracket also breaks contact. Keep the bracket attached for slices and chained indexes.
