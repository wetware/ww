# From the shell to a command

*Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

## 5. Do it twice

We have two ways to change a number and one way to get tired of typing.

```glia example=12 mode=f scenario=normal input=
let double n = n * 2
let increment n = n + 1

let a = double (double 3)
let b = increment (increment 3)
let results = (a, b)
```

*Expected value (12, 5)*

The parentheses in `(a, b)` put two values together. The comma makes this a **pair**. In the two lines above it, parentheses just tell us which call comes first.

Read those two lines again. The starting number is the same. The pattern of calls is the same. All that changes is the function. Give that part a name, too.

```glia example=13 mode=f scenario=normal input=
let twice f x = f (f x)
let double n = n * 2
let increment n = n + 1

let results = (twice double 3, twice increment 3)
```

*Expected value (12, 5)*

A function that takes another function is called a **higher-order function**. Here `f` is an ordinary parameter. The reason we know it must be a function is that we call it.

Sometimes you only need a function once. You can write it where you use it.

```glia example=14 mode=f scenario=normal input=
let twice f x = f (f x)
let answer = twice (func n -> n + 10) 3
```

*Expected value 23*

**Try it.** Change the anonymous function to subtract 1. Then make it return its argument unchanged. Which starting values could you use with that last version?

## 6. What can Glia figure out?

Try a function whose whole job is to hand you back whatever you gave it.

```glia example=15 mode=f scenario=normal input=
let keep x = x
let size = keep 64
let request = keep (3, 64)
let results = (size, request)
```

*Expected value (64, (3, 64))*

The two calls use different types. The first returns an integer, the second a pair. The rule is the same in both calls. Whatever the input type is, the result must have that same type. You might see that written as `a → a`. This is **polymorphism**.

Contrast that with a function that doubles its argument. Replace the body of `keep` with `x * 2`. The first call still makes sense. What would it mean to multiply a pair by two?

Here's a subtle difference you'll encounter as programs get larger.

```glia example=16 mode=f scenario=normal input=
let keep x = x
let twice f x = f (f x)
let again x = twice keep x
let result = (again 4, again (4, 5))
```

*Expected value (4, (4, 5))*

**Experiment.** Shorten the third line to `let again = twice keep`. Both versions calculate the same values here. But the shorter binding stores a partial application. Glia's value restriction gives that binding one shared type. Using it at both types should fail static checking. The notebook will still evaluate it. That's a limit of the evaluator you can observe directly.

## 7. Is zero a byte?

An audio stream may begin with a zero byte. It may also contain no bytes at all. If we use the integer zero to mean “nothing here,” we've lost information before we've played a single sample.

```glia example=17 mode=f scenario=normal input=
let silence = Byte::of_i32 0
let tooLarge = Byte::of_i32 256
let result = (silence, tooLarge)
```

*Expected value (Some 0, None)*

The two colons select a member of a module. `Byte::of_i32` tries to make a byte from an integer. Its result has type `Option Byte`. You get either a byte wrapped in `Some` or `None`.

Let's put both possibilities back on the same number line. We'll reserve −1 for the missing case.

```glia example=18 mode=f scenario=normal input=
let number maybeByte =
  Option::fold (-1) Byte::to_i32 maybeByte

let a = number (Byte::of_i32 0)
let b = number (Byte::of_i32 256)
let result = (a, b)
```

*Expected value (0, -1)*

Read the arguments to `Option::fold` in order. Give it the fallback value, a function to call if there's a byte, and the optional byte. It calls that function only for `Some`.

**Try it.** Change 256 to 255. Then change the fallback to 0 and restore 256. The pair now hides an important difference. Keep the optional value until you know what absence means to the caller.

## 8. Know what a call can do

Imagine two ways to examine a byte. One calculates its numeric value. The other writes the byte to a stream along the way.

```glia example=19 mode=f scenario=normal input=
let quiet b = Byte::to_i32 b
let inspect f = Option::fold (-1) f (Byte::of_i32 65)
let answer = inspect quiet
```

*Expected value 65*

```glia example=20 mode=f scenario=normal input=
let report b =
  let _ = perform IO::write_byte b in
  Byte::to_i32 b

let inspect f = Option::fold (-1) f (Byte::of_i32 65)
let answer = inspect report
```

*Expected value 65 · Output 41*

The result is 65 both times. Check the output stream. The second run also wrote one byte, hexadecimal 41. The underscore discards the value of the write. The write still happens.

`perform` invokes a declared operation. Glia tracks the possible effects of a call through the functions it invokes, even when the caller supplied the function as an argument. Defining `report` or passing it around doesn't write anything. Calling it does.

Suppose you're responsible for a validator that must stay pure. Put the promise on the function that must keep it.

```glia example=21 mode=error scenario=normal input=
let report b =
  let _ = perform IO::write_byte b in
  Byte::to_i32 b

let check n !pure =
  Option::fold (-1) report (Byte::of_i32 n)

let result = check 65
```

*Notebook stops here · !pure*

**Try it.** Change 65 to 256. The callback never runs, so the teaching evaluator now returns −1. Glia's static rule must still reject the definition. A different caller could supply 65. Repair the definition by replacing `report` inside `check` with `Byte::to_i32`. Test both inputs again.

A pure check can still give you the wrong answer. We'll need tests as well as an effect boundary.

## 9. Copy one byte

Here's a complete command from the [first-command contract](https://github.com/wetware/ww/blob/a7d42cbb9fe1a5f98311bb54f933ce5099635ad6/doc/glia/command-contract.md). Give it two bytes. How many will it copy?

```glia example=22 mode=f scenario=normal input=00ff
let main () =
  Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())
```

*Expected value () · Input 00 ff · Output 00*

Start at the right. The last argument requests a byte. The middle argument is a function waiting for that byte. The first argument supplies the fallback at clean end of input. The value `()` is called *unit*. Returning it finishes the command without implicitly printing anything.

Unpack the line into two named pieces.

```glia example=23 mode=f scenario=normal input=ff
let emit b = perform IO::write_byte b
let main () =
  let first = perform IO::read_byte () in
  Option::fold () emit first
```

*Expected value () · Input ff · Output ff*

**Test it.** Try an empty input, then `00`, then `ff`. Expect empty output, one zero byte and one byte with all eight bits set. The notebook closes the input after the last byte. An open stream with nothing ready might keep a real command waiting.

## 10. Run it somewhere else

A friend asks for a tiny change. Copy the first byte twice. Before you write any code, decide how many times you'll read.

```glia example=24 mode=f scenario=normal input=4142
let emit b = perform IO::write_byte b
let copyAgain b =
  let _ = emit b in
  emit b

let main () =
  let first = perform IO::read_byte () in
  Option::fold () copyAgain first
```

*Expected value () · Input 41 42 · Output 41 41*

The input contains A and B. The output contains two As. The binding `first` keeps a value. Compare that with a function that asks for another byte every time you call it.

```glia example=25 mode=f scenario=normal input=4142
let emit b = perform IO::write_byte b
let copyOne () =
  Option::fold () emit (perform IO::read_byte ())

let main () =
  let _ = copyOne () in
  copyOne ()
```

*Expected value () · Input 41 42 · Output 41 42*

**Change the input to a single byte.** The first program still writes twice. The second program reaches the end of the stream on its second call.

Save either program as `copy.glia`. The installed workflow targets a running Wetware Host and an authenticated session with access to the compiler through `ww compile`. Starting the resulting component in a Cell requires a separate execution grant. A Cell is the process running the command.

The installed acceptance test is to compile once and launch the same component twice, supplying different bytes after each launch. Inspect the output and exit status separately. The examples here exercise the source behavior in memory. They don't perform an installed build or launch.

**Checkpoint.** Write a command that skips one byte and copies the next. With input `41 42 43`, it should write only `42`. With input `41`, it should write nothing.

**One way to skip the first byte**

```glia example=26 mode=f scenario=normal input=414243
let emit b = perform IO::write_byte b
let main () =
  let _ = perform IO::read_byte () in
  Option::fold () emit (perform IO::read_byte ())
```

*Expected value () · Input 41 42 43 · Output 42*

[Next · Put a file back together →](/docs/tutorials/files/)
