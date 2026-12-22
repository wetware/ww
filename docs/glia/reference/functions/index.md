# Bindings and functions

A value binding evaluates its right-hand side once. A function definition delays the body until it has all its arguments.

## Local names

A local binding is visible in the expression after `in`. Its initializer can still refer to an outer name. A function retains the bindings that were in scope when you defined it.

```glia example=103 mode=f scenario=normal input=
let copies = 3
let space size = size * copies
let answer = let copies = 2 in space 4
```

*Expected value 12*

The inner `copies` does not change the function’s multiplier. To make it vary, pass it as an argument.

## Arguments and partial application

```glia example=104 mode=f scenario=normal input=
let space copies size = copies * size
let triple = space 3
let result = (triple 4, triple 8)
```

*Expected value (12, 24)*

`space 3` evaluates the argument now. The result remembers 3. Each call to `triple` supplies the remaining argument and runs the body once.

## Callbacks

Use `func` to supply a function directly. Constructing it leaves its body unevaluated. The helper below calls its argument twice.

```glia example=105 mode=f scenario=normal input=
let twice f n = f (f n)
let result = twice (func x -> x + 1) 10
```

*Expected value 12*

A callback that reads input can therefore consume two bytes. Its effects contribute to the helper’s effects whenever the helper invokes it.

## Evaluation order

For `f x y`, evaluate `f`, evaluate `x` and apply it, then evaluate `y` and apply it to the result. If the first call fails, the second argument never runs. Pair fields and arithmetic operands also run from left to right.

A discarded binding still evaluates its initializer. The first read below consumes a byte even though the program keeps only the second result.

```glia example=106 mode=f scenario=normal input=4142
let second () =
  let _ = perform IO::read_byte () in
  perform IO::read_byte ()
let result = second ()
```

*Expected value Some 66 · Input 41 42*

See [input and EOF](/docs/reference/api/#ioread_byte) and [eager fallback arguments](/docs/reference/api/#optionfold).

## A value or a function?

The difference can be one pair of parentheses.

```glia example=401 mode=f scenario=normal input=414243
let saved = perform IO::read_byte ()
let fresh () = perform IO::read_byte ()
let result = ((saved, saved), (fresh (), fresh ()))
```

*Expected value ((Some 65, Some 65), (Some 66, Some 67)) · Input 41 42 43*

Reading the name `saved` twice does no further work. Calling `fresh` twice performs two more reads. With only `41` in the input, both fresh reads return `None`.

## Forward application

`x | f a | g` passes the value of `x` to the function produced by `f a`, then passes that result to `g`. Each stage runs once if reached. A failure that escapes a stage skips later stages.

```
let triple n = n * 3
let extra n = n + 1
let result = 4 | triple | extra
```

The result is 13. Ordinary `extra (triple 4)` gives the same answer because these functions are pure.

Evaluation order matters when obtaining the function itself has effects. In `read () | choose ()`, the read happens first. In `(choose ()) (read ())`, the choice happens first. If the read fails, only the second spelling has already called `choose`.

## Passing several arguments

```glia example=402 mode=f scenario=normal input=
let cost rate units = rate * units
let result = (cost 2 7, (cost 2) 7)
```

*Expected value (14, 14)*

`cost 2 7` groups as `(cost 2) 7`. A function taking one pair would be called as `cost (2, 7)` and would have a different type. Pairing arguments makes it impossible to supply just the first field by ordinary partial application.

## Capturing a value

```glia example=403 mode=f scenario=normal input=
let scale factor = func n -> n * factor
let small = scale 2
let large = scale 8
let result = (small 3, large 3)
```

*Expected value (6, 24)*

Each function retains the argument from its own call to `scale`. Capturing a reference works the same way. It retains access to the referenced service, subject to the lifetime and permissions of that reference. It doesn’t take a snapshot of the service.

## Recursive calls

Use `let rec` when a definition refers to itself. This extended-language example consumes one list position in each recursive step.

```
let rec contains wanted items =
  match items {
    case [] -> false
    case [x, ..rest] -> x == wanted || contains wanted rest
  }
```

The right side of `||` runs only when the left side is false. A match at the first position therefore ends the search. Use [List::fold_until](/docs/reference/api/#listfold_until) for an explicit state and stop decision. Check the target profile before relying on constant stack space for long recursive traversals.
