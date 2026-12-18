# API reference

The [first-command profile](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/command-contract.md) supplies three ordinary functions and two stream operations. Each example runs in a fresh teaching environment. Input and output use hexadecimal bytes. Values display in decimal.

## Byte::of_i32

`i32 → Option Byte` · Pure · No grant

Returns `Some b` for 0 through 255 inclusive. Out-of-range values return `None` without truncation or a typed failure.

```glia example=110 mode=p scenario=normal input=
(Byte::of_i32 255, Byte::of_i32 256)
```

*Expected value (Some 255, None)*

## Byte::to_i32

`Byte → i32` · Pure · No grant

Returns the unsigned integer value of an octet. The conversion always succeeds for a byte. A read returns an optional byte, so this example uses a fallback of −1 for EOF.

```glia example=111 mode=p scenario=normal input=ff
Option::fold (-1) Byte::to_i32 (perform IO::read_byte ())
```

*Expected value 255 · Input ff*

Only the read needs input authority. Clear the input field to see the fallback.

## Option::fold

`R → (Byte → R) → Option Byte → R` · Ordinary function · No grant of its own

This signature describes the byte case. Choose the same result type R for the fallback and the callback result. With `None`, the result is the fallback. With `Some b`, the function calls the callback once with `b`. Its effects and failures propagate.

```glia example=112 mode=f scenario=normal input=
let number value = Option::fold (-1) Byte::to_i32 value
let result = number (Byte::of_i32 0)
```

*Expected value 0*

Change 0 to 256. The fallback now gives −1. A valid zero and a missing value remain distinguishable.

**The fallback is eager.** All three arguments are evaluated before the choice. A read in the fallback position consumes input even if the optional value contains a byte. To delay work, pass functions for both outcomes and call the selected function afterward. [See the extra request in chapter 20](/docs/tutorials/peers/#20-the-reply-never-came).

## IO::read_byte

`unit → Option Byte` · Declared operation · Requires the command’s standard input

Effects include input, possible suspension and `fail(ReadError)`. Each successful byte read advances the command’s shared input position once. A stream that is open but empty can suspend the call.

```glia example=113 mode=f scenario=normal input=00
let next () = perform IO::read_byte ()
let result = (next (), next ())
```

*Expected value (Some 0, None) · Input 00*

- **Data.** Both `00` and `ff` are ordinary bytes. Try `00 ff` above.
- **Clean EOF.** This read and all later reads return `None` after buffered bytes are consumed.
- **Failed input.** Deliver already buffered bytes first. The next read and later reads raise `ReadError`.

The notebook closes its finite input cleanly. It cannot reproduce a live wait or host failure.

## IO::write_byte

`Byte → unit` · Declared operation · Requires the command’s standard output

Effects include output, possible suspension and `fail(WriteError)`. Each call writes one byte in program order. It adds no encoding, delimiter or newline. Success requires transfer and successful host completion.

```glia example=114 mode=f scenario=normal input=
let emit b = perform IO::write_byte b
let main () = Option::fold () emit (Byte::of_i32 65)
```

*Expected value () · Output 41*

The output byte is hexadecimal `41`, the ASCII encoding of A. Change 65 to 10 to emit a newline instead. When a write fails, an escaping `WriteError` makes the command unsuccessful. The notebook models successful writes only.

## Shell example worker

The [guided shell](/play/) supplies a worker and two helper names for its exercise. These are separate from the five entries above. See [process identity and missing grants](/docs/reference/shell/#worker-example).

Names beginning with `Lab::` belong to [Learn Glia](/docs/tutorials/downloader/#notes-on-this-edition). They have no installed API contract.
