# Read a fallback only when needed

You have a preferred byte. If it’s missing, take the next byte from the stream. If it’s present, leave the stream exactly where it is.

This first version gets the right answer and still loses data. Run it with `41 42` as input.

```glia example=202 mode=f scenario=normal input=4142
let read () = perform IO::read_byte ()
let number value = Option::fold (-1) Byte::to_i32 value
let preferred = Byte::of_i32 7
let chosen = Option::fold (number (read ())) Byte::to_i32 preferred
let result = (chosen, number (read ()))
```

*Expected value (7, 66) · Input 41 42*

Where did 65 go? Glia evaluates the arguments to [Option::fold](/docs/reference/api/#optionfold) before calling it. Evaluating the fallback consumed `41`, even though the preferred byte was present.

**Delay the read.** Have both branches return a function. Call the selected function with `()`.

```glia example=203 mode=f scenario=normal input=4142
let read () = perform IO::read_byte ()
let number value = Option::fold (-1) Byte::to_i32 value
let fallback () = number (read ())
let keep byte () = Byte::to_i32 byte
let preferred = Byte::of_i32 7
let choose = Option::fold fallback keep preferred
let result = (choose (), number (read ()))
```

*Expected value (7, 65) · Input 41 42*

Now the next byte is 65. Change `7` to `256` to make the preferred byte unavailable. You should get `(65, 66)`. The fallback runs exactly when you need it.

The fallback uses −1 for clean end of input because the numbers 0 through 255 are all valid byte values.
