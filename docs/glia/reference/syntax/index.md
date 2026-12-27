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

These forms follow the [language design record](https://github.com/wetware/ww/blob/42e467f78d06cb6e6bc2bc6e24229bbd633fd81b/doc/glia/language-design.md). The teaching notebook accepts a smaller grammar. Library names in the [collections walkthrough](/docs/tutorials/files/#12-follow-the-list) are provisional.

Use one bar to pass a value forward. In `xs | List::filter keep | List::length`, Glia evaluates `xs` once, builds `List::filter keep`, applies it to the saved list and passes the result to `List::length`. Start each continuation line with the bar. Group a pipeline before comparing its result, as in `(xs | List::length) == 4`.

Enclose match arms in braces. Start each arm with `case` and use `->` before its result. The same arrow separates the parameters of a `func` from its body.

## Records and maps

```
record peer {
  name string
  port i32
}

let jo = Peer{name: "Jo", port: 8080}
let moved = { jo with port: 8081 }
```

`jo.port` is still 8080. Write the opening brace against the constructor. A space in `Peer {name: "Jo", port: 8080}` has the same meaning. To pass a map to a capitalized constructor, group it as in `Some ({"A": 8})`. A space alone still gives you record syntax.

## When a space matters

| Write | To mean |
|---|---|
| `f[0]` | Index `f`. |
| `f [0]` | Call `f` with a one-element list. |
| `f x[0]` | Index `x` before calling `f`. |
| `(f x)[0]` | Index the result of the call. |
| `f"x"` | Construct an interpolated string. |
| `f "x"` | Pass a string to `f`. |

A comment between the value and the opening bracket also breaks contact. Keep the bracket attached for slices and chained indexes.

## Lists and patterns

```
let prepend item items = [item, ..items]

let first items =
  match items {
    case [] -> None
    case [head, ..tail] -> Some head
  }
```

In a construction, `..` supplies the remaining elements. In a pattern it binds the remaining list. A one-element list has an empty tail. The empty list has no head.

Cases are tried in order. Cover every possible input. A wildcard `_` accepts any value without binding it. Putting a wildcard first would prevent later cases from running.

## Variants and aliases

```
type reply {
  Found i32
  Missing
  Busy
}

alias retries = i32
```

`Found 8`, `Missing` and `Busy` all have type `reply`. A variant can carry one payload. To carry several values together, use a pair or record. Matching on a variant makes its payload available in that arm.

An alias is another name for an existing type. A function accepting `retries` still accepts an ordinary `i32`. To keep two kinds of integer distinct, give each its own type.

## Signatures and visibility

```
increment : i32 -> i32
let increment n = n + 1
```

A signature starts on a top-level line. Keep the name and single colon on the same line. Follow it immediately with the matching definition. At the prompt, submit the signature and definition together. A local annotation can instead appear on a parameter, as in `let increment (n: i32) = n + 1`.

Declarations are private by default. `pub` exports a declaration. A public variant type exposes its constructors and a public record exposes its fields. A public opaque type exposes its identity while keeping construction and inspection inside the defining module.

```
pub type opaque port {
  Port i32
}
```

Only code in this module can construct a `Port` directly. A public function can validate a number and produce one. The declaration itself doesn’t check the range.

## Strings and slices

```
let message name = f"hello {name}"
```

Interpolation requires the `f` to touch the quote. A slice includes the start position and excludes the end. On a four-byte buffer, `bytes[1:3]` selects positions 1 and 2. `bytes[:2]` takes the first two bytes and `bytes[2:]` takes the rest. Positions start at zero.

Keep byte offsets separate from character counts. See [where a line ends](/docs/explanation/streams/#where-does-a-line-end).
