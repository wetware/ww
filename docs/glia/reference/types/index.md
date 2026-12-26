# Types and effects

A result type describes the value a call returns. Its effects describe what the call may do on the way. A capability determines which resource a particular invocation can use.

## Reading a signature

| Notation | Meaning |
| --- | --- |
| `i32` | Signed 32-bit integer. |
| `Byte` | One octet, 0 through 255. |
| `Option Byte` | A byte, written `Some b`, or no byte, written `None`. |
| `unit` | One possible result, `()`. A call returning it can still have effects. |
| `A → B` | A function taking an A and returning a B. |
| `A → B → C` | A function returning another function. |

Arrows and capital placeholders describe signatures in this reference. The first-command checker infers function types. You do not paste these signatures into a definition. The notebook uses `Some` and `None` to display results. Use [Option::fold](/docs/reference/api/#optionfold) to consume one.

## Reading an effect variable

**Library sketch.** The following signature describes a helper that applies a test while counting matching items.

```
count : ('a -> bool !e) -> list<'a> -> i32 !e
```

| Part | Meaning |
| --- | --- |
| `'a` | The element type. Both occurrences stand for the same type. |
| `'a -> bool !e` | A test that accepts one element, returns a Boolean and can perform the effects in `!e`. |
| `list<'a> -> i32 !e` | A function that takes the list, returns a count and carries the test’s effects. |

Applying `count` to a test produces a function waiting for a list. Supplying the list runs the traversal. An effect on the last arrow belongs to that invocation. Evaluating the arguments can have effects of its own.

A repeated variable expresses a relationship. It doesn’t name a specific effect. See [why callbacks matter](/docs/explanation/types-and-effects/#why-does-a-callback-change-the-effects).

## Inference

This complete command is checked by the [Rust frontend](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/source-analysis.md). The two calls use the same definition with different argument types. The first returns an integer, the second returns unit. Neither call performs I/O.

```glia example=107 mode=f scenario=normal input=
let id x = x
let main () =
  let _ = id 42 in
  id ()
```

*Expected value ()*

## Generalization

The checker can give each use of a function its own choice of eligible types. A direct alias such as `let f = id` keeps that freedom. A computed binding such as `let f = id id` shares a single choice. After `f 1`, calling that same `f` with `()` fails checking. See [the rejected program](/docs/reference/diagnostics/#one-binding-two-types).

The first-command contract applies the same restriction to a bound partial application. An explicit function can generalize, but moving work into its body also changes when that work happens.

## perform

Use `perform` to invoke a declared operation. Call ordinary functions directly, even when they perform operations internally. Here the inner read contributes input, possible suspension and possible read failure to the outer call.

```glia example=108 mode=f scenario=normal input=00
let next () = perform IO::read_byte ()
let result = next ()
```

*Expected value Some 0 · Input 00*

## !pure

Place `!pure` after the last parameter to require that no effects escape the body. The requirement follows calls through helpers and callbacks. Passing a function around does not run it.

```glia example=109 mode=f scenario=normal input=
let apply f x !pure = f x
let result = apply (func n -> n * 3) 4
```

*Expected value 12*

Under the contract, passing `next` above and `()` to `apply` violates the requirement. The notebook can stop an operation that actually runs. Only static checking can reject a prohibited effect before execution. Purity makes no promise that a call terminates.

## What purity covers

A `!pure` annotation after the final parameter constrains the function body. The compiler checks the effects that can escape that body.

| Expression | Scope of the check |
| --- | --- |
| `let keep x !pure = x` | Returning the argument needs no external operation. |
| `keep (next ())` | The caller evaluates `next ()` before entering `keep`. Any input effect belongs to the caller. |
| `let read () !pure = next ()` | If `next` reads standard input, the body violates the requirement. |

Here `next` is the input function defined under [perform](/docs/reference/types/#perform). An annotation on a function that **returns** another function also leaves the later invocation independent.

## Authority and locality

A remote lookup can return the same byte as a local lookup. Its signature still needs to account for a possible remote call, even on a cache hit. Permission to read one store says nothing about another store. See [How Glia works](/docs/explanation/).

In the wider [language design](https://github.com/wetware/ww/blob/42e467f78d06cb6e6bc2bc6e24229bbd633fd81b/doc/glia/language-design.md#persistent-collections), a resident map supports pure lookup. A shared lookup can fail because a block is unavailable. A missing block cannot establish that a key is absent. Neither map API is in the first-command prelude.

## Typed failures

A typed failure propagates to the caller unless handled. In `attempt (lookup key)`, a successful lookup becomes `Ok value` and a typed failure becomes an error value carrying the original failure. A successful lookup can still yield `Ok None`.

The boundary is the evaluation of the expression in parentheses. It includes resuming a suspended call. If the expression returns a function, calling it later is outside that boundary. A completed write stays written. Traps, resource limits and host cancellation remain separate runtime outcomes.

[Compare stopping a batch with keeping one outcome per request.](/docs/tutorials/files/#when-a-lookup-fails)


## Choosing the recovery boundary

Assume `lookup` returns an optional value and can raise a typed failure. The exact collection API remains provisional.

| Expression | If the second lookup fails |
| --- | --- |
| `attempt (List::map lookup ids)` | The traversal stops. The caller receives a failure result for the batch. |
| `List::map (func id -> attempt (lookup id)) ids` | The failed position holds a failure result. The traversal proceeds to the next item. |

In either expression, a successful lookup that finds nothing is an ordinary absence. The second expression preserves the distinction between that answer and a failed request at each position. It does not retry the request.

See [missing blocks and failures](/docs/explanation/absence/#is-a-missing-block-a-failure).

## Absence, failure and a value

Consider a reader whose successful answer is an optional byte. It can also fail while contacting a store. After `attempt (lookup key)`, the outer result describes completion. The inner option describes presence.

```
let classify result =
  match result {
    case Ok (Some b) -> Byte::to_i32 b
    case Ok None -> -1
    case Error _ -> -2
  }
```

This display function assigns separate numbers to absence and failure. Byte zero stays zero. Inside a program, keep the structured result if you’ll need to distinguish failure causes later.

## Returning a function

In `a -> b -> c !e` the effect belongs to the second call. In `a -> (b -> c !later) !now`, creating the function has effects of its own.

Suppose `open_reader name` opens a connection and returns a function for reading a block. In this application example, `attempt (open_reader name)` covers opening the connection. If that succeeds and you later call the returned reader, its failures belong to the later call. Put a second recovery boundary there if you need to handle them separately.

## Effects and order

Two expressions can both read standard input and still return different values. Effects describe what can happen. Evaluation order determines which call gets which byte.

```glia example=404 mode=f scenario=normal input=4142
let read () = perform IO::read_byte ()
let reverse a b = (b, a)
let result = reverse (read ()) (read ())
```

*Expected value (Some 66, Some 65) · Input 41 42*

The first argument gets 65. The function reverses the pair after both reads. It cannot change which read happened first. Compare [forward application](/docs/reference/functions/#forward-application).

## What a handler changes

A handler supplies an interpretation for an operation. If a test answers a clock request using a fixed value, it can discharge that request locally. If the handler also prints every sample, the output effect remains visible to the caller.

The same principle applies to failure recovery. Catching a read failure does not erase the input effect, retract previously written bytes or grant authority to open a different stream.
