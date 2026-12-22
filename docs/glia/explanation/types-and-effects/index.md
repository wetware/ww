# Types and effects

## How does Glia know the type?

```glia example=301 mode=f scenario=normal input=
let twice f x = f (f x)
let double n = n * 2
let result = twice double 3
```

*Expected value 12*

Look at the inner call first. Whatever `f` returns becomes the argument to the outer call. So the output of `f` has to fit back into its input. Glia can learn that much without knowing what `f` does.

Multiplication gives it the next clue. In this example `double` takes an integer and returns an integer, so `twice double` does too. The first call produces 6 and the second doubles that to 12.

Try replacing `double` in the last line with `(func x -> x + 1)`. The result changes to 5. The relationship between the types stays the same.

This is why a tiny definition can be surprisingly reusable. The checker keeps the relationships the body requires and leaves room for the caller to choose the rest. The notebook demonstrates the calls. The [type checker](/docs/reference/types/#inference) makes the inference.

## What can a call do?

A function’s result type tells you what kind of value it returns. Its inferred effects describe what may happen along the way. A lookup that can contact a peer has a different effect from a lookup that reads only a resident value.

That distinction survives an extra layer of code. If a helper calls a lookup supplied as an argument, the effects of that call contribute to the helper’s effects. Passing a function around does not by itself run it.

## Why does a callback change the effects?

Consider a counter that accepts a test. It runs that test on each item and counts the matches. You can hand it a comparison, or a comparison that prints every item it sees. Both tests return a Boolean. Only one writes a log.

Here’s the proposed collection signature from [the landing page](/#effects).

```
count : ('a -> bool !e) -> list<'a> -> i32 !e
```

Read the two occurrences of `!e` together. The first describes what the test can do. The second says those effects travel with the call that counts the items. You can pass the counter through another function without losing that information.

Suppose the list is empty. This particular run prints nothing. The function can still print when given a nonempty list. A trace tells you what happened on one run. The signature tells you what callers have to allow.
