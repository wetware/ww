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
