# Put a file back together

*Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

## 11. The missing middle

We'll make a recording small enough to hold in your head. The four pieces are A, B, A and C, in that order. The first sound repeats. There are four positions but only three different blocks.

For now a block is a single byte. A is 8, B is 16 and C is 32. In hex those are `08`, `10` and `20`. We'll use the expected byte as its own identifier. This works for our one-byte blocks. A real manifest would hold content identifiers for much larger pieces.

Let's start with the answer so we can test the rest of the project.

```glia example=27 mode=f scenario=normal input=
let emit b = perform IO::write_byte b
let play n = Option::fold () emit (Byte::of_i32 n)

let main () =
  let _ = play 8 in
  let _ = play 16 in
  let _ = play 8 in
  play 32
```

*Expected value () · Output 08 10 08 20*

The notebook can play these bytes as four short notes. Each value selects a pitch. We're using a tiny synthesizer to hear the order of the pieces. These bytes aren't a recording format.

**Break it.** Replace 16 with 300. Why did the output get shorter? `Byte::of_i32` returned `None`. Our fallback quietly skipped it. That's a bad policy for a downloader. We just claimed success with a piece missing.

Before we fix that, let's give the order a single home.

## 12. Follow the list

If we write the order once, we can walk it to play the recording, count pieces or plan a download. Here's a fixed four-position manifest expressed as a function. It accepts a step to perform and a starting value.

```glia example=28 mode=f scenario=normal input=
let walk step seed =
  let a = step seed 8 in
  let b = step a 16 in
  let c = step b 8 in
  step c 32

let count total id = total + 1
let sum total id = total + id
let results = (walk count 0, walk sum 0)
```

*Expected value (4, 64)*

Follow the count by hand. The first step receives 0 and 8. It returns 1. The next step receives 1 and 16. Nothing in `walk` knows whether we're counting positions or adding numbers. The value carried from step to step is an **accumulator**.

This pattern is a **fold**. You met its relative `Option::fold` when you needed to handle zero or one value. Here there are exactly four. With a recursive list we'd stop at the empty list and otherwise process the first element before walking the rest. The first-command grammar doesn't give us general pattern matching yet, so we'll keep the four steps explicit.

**Try it.** Change the starting count to 10. Now change the repeated 8 to 16. Which result changes? The sum is a useful check on your arithmetic, but swapping two values won't change it. It cannot verify the recording.

Here's another useful trick. Read the value on the right of each local binding before reading its name. The names record our progress through the manifest, not the contents of the blocks.

## 13. Can we trust this piece?

Suppose a provider sends 17 when you requested 16. Both fit in a byte. Both take exactly the right amount of space.

The book supplies a pure comparison called `Lab::check`. It accepts an expected integer and a byte. It returns the byte inside `Some` if they match and `None` if they differ. Every name starting with `Lab::` belongs to the exercises. The spelling is ordinary Glia module qualification.

```glia example=29 mode=f scenario=normal input=
let missing = Byte::of_i32 (-1)

let verify expected reply !pure =
  Option::fold missing (Lab::check expected) reply

let inspectB = verify 16
let correct = inspectB (Byte::of_i32 16)
let damaged = inspectB (Byte::of_i32 17)
let results = (correct, damaged)
```

*Expected value (Some 16, None)*

Read `Lab::check expected` as “make me a checker for this particular block.” It remembers the expected value. A function that carries information from its surroundings is a **closure**.

Why put `!pure` on `verify`? The caller should be able to check whatever bytes it has while completely offline. Finding replacement data is somebody else's job.

**Try it.** Pass `missing` to `inspectB`. The result is also `None`. We've learned whether we can use the bytes. We've lost the reason we can't. Let's keep that information next time.

## 14. A file may be incomplete

Give the two kinds of failure different outcomes. We'll use small integers as temporary labels. In a richer data type each case could carry the identifier and a reason.

```glia example=30 mode=f scenario=normal input=
let absent = -1
let damaged = 0
let verified = 1

let classify id reply !pure =
  let examine b =
    Option::fold damaged (func _ -> verified) (Lab::check id b)
  in
  Option::fold absent examine reply

let inspect = classify 16
let a = inspect (Byte::of_i32 (-1))
let b = inspect (Byte::of_i32 17)
let c = inspect (Byte::of_i32 16)
let report = (a, (b, c))
```

*Expected value (-1, (0, 1))*

There are two decisions in this program. The outer fold asks whether anything arrived. Only then can `examine` ask whether it was the right byte. The anonymous function ignores its argument because we only need the verdict.

**Your turn.** Change the expected ID to 17. Predict which two verdicts trade places. Then pass a valid zero for ID 0. You should get 1, even though the byte itself is zero.

A provider reporting “I don't have it” differs from a local disk reporting a read error. A real program would preserve the error separately. Treating every error as absence can send a downloader back to the network for data it already owns.

## 15. Make a local copy

Let's fix the short recording. We'll read three unique blocks from the input in the order C, A, B. The playback order is still A, B, A, C. No output should appear unless all three checks succeed.

```glia example=31 mode=f scenario=normal input=200810
let take expected =
  let reply = perform IO::read_byte () in
  let missing = Byte::of_i32 (-1) in
  Option::fold missing (Lab::check expected) reply

let emit b = perform IO::write_byte b
let play a b c =
  let _ = emit a in
  let _ = emit b in
  let _ = emit a in
  emit c

let whenReady value next = Option::fold () next value

let main () =
  let c = take 32 in
  let a = take 8 in
  let b = take 16 in
  whenReady a (func x ->
    whenReady b (func y ->
      whenReady c (func z -> play x y z)))
```

*Expected value () · Input 20 08 10 · Output 08 10 08 20*

Start at `play`. It needs three actual bytes. Now follow the three anonymous functions at the end. Each opens one optional value and gives the byte a name. The innermost function can see all three names. If a piece is missing we never get that far.

**Test the boundary.** Try `20 08`, then `20 08 11`, then `20 08 10`. Only the last should play. Notice that an empty output still comes with unit as the return value. We've protected the output but can't yet tell a caller why it stayed empty. Keep that distinction in mind when designing a command's failure interface.

**Checkpoint.** Change playback to C, A, B, A without touching the read order. The expected bytes are `20 08 10 08`. Now make A repeat three times in a row. Do you need to read it three times?

For a full-size recording, keep verified chunks on disk and publish a completed file only after final validation. This four-byte program can afford to keep everything in memory.

[Next · Ask a peer →](/docs/tutorials/peers/)
