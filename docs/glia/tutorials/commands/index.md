# From the shell to a command

By the end of this part you'll be able to read a complete Glia command and predict its output for three different inputs. These are worked examples of the language design. The browser simulation doesn't compile arbitrary programs yet.

## 5. Do it twice

Suppose you have two ways to change a number.

```
let double n = n * 2
let increment n = n + 1
```

Read `double (double 3)` from the inside out. First you get 6, then 12. Do the same with `increment (increment 3)`. This time you get 4, then 5.

Only the function changed. Give the repeated part a name.

```
let twice f x = f (f x)
```

Now `twice double 3` gives 12 and `twice increment 3` gives 5. A function that takes another function as an argument is called a **higher-order function**.

**Try it.** What does `twice (func n -> n + 10) 3` give? The expression in parentheses is a function without a name. Add ten twice and you get 23.

## 6. What can Glia figure out?

```
let keep x = x
let size = keep 64
let request = keep (3, 64)
```

The first call returns a number. The second returns a pair. The body of `keep` only promises to return what it receives. Glia can infer that the input and output types must agree while leaving the particular type open. We call that **polymorphism**.

**Predict the change.** Replace `keep` with `double` in the last two lines. Which call stops making sense? Multiplying a pair by two would require a rule we never gave Glia.

## 7. Is zero a byte?

A recording can start with a zero byte. It can also be empty. We need to tell those cases apart.

`Byte::of_i32` names a conversion in the Byte API. The inputs 0 and 255 both produce a byte. The input 256 is out of range. The result type, `Option Byte`, leaves room for either a byte or no value.

```
let number maybeByte = Option::fold (-1) Byte::to_i32 maybeByte
```

If there's a byte, convert it to an integer. Otherwise use the fallback, −1. That value is outside the byte range, so no successful conversion can produce it.

**Check yourself.** What would go wrong if the fallback were zero? Compare `number (Byte::of_i32 0)` with `number (Byte::of_i32 256)`.

## 8. Know what a call can do

Imagine a lookup that reads from a local snapshot. Now imagine someone adds a request to another peer when the snapshot has no answer. The caller still gets the same kind of result. But the second lookup might have to wait for a reply.

Open the [effect exercise](/#effects). Choose **In memory**, then **Ask a peer**. Watch what happens to the inferred effects. Require `!pure` and compare the two again.

Glia follows calls through helpers, including functions passed as arguments. Passing a function to another function doesn't run it. Calling it does. An effect describes what might happen when that call runs.

**Try it.** Would moving a write into a helper satisfy a pure caller? Check your prediction in the [validator exercise](/#local). Then [move the operation outside the decision](/docs/how-to/).

## 9. Copy one byte

Here is a complete program from Glia's [first command contract](https://github.com/wetware/ww/blob/1534dd012b85b35324986ce22e114c03dcbc0313/doc/glia/command-contract.md).

```
let main () =
  Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())
```

Start at the right. The last argument requests a byte from standard input. The middle argument is a function waiting for a byte. If one arrives, the function writes it. At clean end of input, the first argument supplies the value `()`, called *unit*. Returning unit from `main` finishes the command successfully without printing anything.

| Input in hex | Expected output in hex |
| --- | --- |
| Empty, closed stream | Empty |
| 00 | 00 |
| ff | ff |
| 00 ff | 00 |

**Trace the last case.** Find the instruction that would read the second byte. There isn't one. A stream that is still open with no data available may keep the first read waiting.

## 10. Run it somewhere else

A shell can show you the value of an expression. A command has to write its output explicitly. That difference makes a simple test possible.

In the planned installed workflow, save the program, connect to a running Wetware Host and use the granted compiler through `ww compile`. Running the result requires a separate execution grant. A Cell is the process that runs the command.

**Plan the test.** Compile once. Launch the same component twice, supplying 00 after the first launch and ff after the second. Record output and exit status separately. Expect matching bytes and status 0 each time. If you can compile but lack execution authority, neither run should start.

The installed walkthrough will follow once the toolchain and grants have been verified together. For now you can look up the [byte and stream operations](/docs/reference/api/).

[Next · Put a file back together →](/docs/tutorials/files/)
