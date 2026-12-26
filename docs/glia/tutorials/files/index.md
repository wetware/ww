# Put a file back together

*In editable exercises, Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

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

**R3 preview.** The library names and signatures are provisional. The examples show intended behavior and haven’t been verified with an installed release. The notebook’s Run buttons use a smaller teaching language. The following shell session is a walkthrough.

Start with `ww glia shell`. Keep the session open. Submit each box separately. You can define several names together, then ask a question in a separate expression. If you paste a box, use [Submit](/docs/reference/shell/#phrases) when you’re ready. We’ll use string labels for the blocks so you can tell a block’s name from its contents.

Our recording has four pieces. Let’s write down the order in which they play.

```
let recording = ["A", "B", "A", "C"]
```

How many pieces are there?

```
recording | List::length
```

Expected result

```
4
```

What order would we hear the notes in if we played it backwards?

```
let backwards = recording | List::reverse
```

```
backwards
```

Expected result

```
["C", "A", "B", "A"]
```

And what happened to the original?

```
recording
```

Expected result

```
["A", "B", "A", "C"]
```

It’s still there.

Glia’s lists are *immutable*. Reversing a list gives you a new list. You’re free to keep using either one.

**Try it.** Reverse `backwards`. Is the result equal to `recording`?

```
let restored = backwards | List::reverse
```

```
restored == recording
```

The two lists have the same elements in the same order, so the answer is `true`.

Let’s give the recording a short introduction. Put one more C at the front.

```
let extended = ["C", ..recording]
```

```
extended
```

Expected result

```
["C", "A", "B", "A", "C"]
```

The two dots bring in the rest of the list. We’ll stick with the original recording for now.

### Which pieces are missing?

A, B and C are labels. Each stands for one byte in our tiny recording. A holds 8, B holds 16 and C holds 32.

We’ve already downloaded A and C. Let’s keep them in a *map* so we can look up a byte by its label.

```
let cached = {"A": 8, "C": 32}
```

```
cached | Map::get "A"
```

Expected result

```
Some 8
```

What happens if we ask for B?

```
cached | Map::get "B"
```

Expected result

```
None
```

We know B is missing from this copy. We haven’t asked a single peer.

Let’s check the entire recording. First give the question a name.

```
let missing cache id =
  match Map::get id cache {
    case None -> true
    case Some _ -> false
  }
```

The underscore means we don’t need the byte itself. We only care whether we have it.

```
recording | List::filter (missing cached)
```

Expected result

```
["B"]
```

Read the bar as “then.” Glia evaluates the input once and passes it as the last argument to the next stage. Start with the recording, then keep the pieces missing from the cache. Giving `missing` just the cache leaves a function waiting for a label. The filter supplies those labels one at a time.

**Try it.** Which labels would you get with only C in the cache?

```
recording | List::filter (missing {"C": 32})
```

You get `["A", "B", "A"]`. The two A’s are two places in the song. Downloading A once would fill both.

### Keep both versions

A peer named Jo sends us B. For now, assume we’ve checked the byte.

```
let complete = cached | Map::insert "B" 16
```

```
complete | Map::get "B"
```

Expected result

```
Some 16
```

Ask the same question about the original cache.

```
cached | Map::get "B"
```

Expected result

```
None
```

Now suppose we decide to throw away our copy of A and fetch it again. Go back to the original cache and make a different change.

```
let retry = cached | Map::remove "A"

let needed cache =
  recording | List::filter (missing cache)
```

Try these at the same prompt, one line at a time.

| Expression | Pieces still needed |
|---|---|
| `needed cached` | `["B"]` |
| `needed complete` | `[]` |
| `needed retry` | `["A", "B", "A"]` |

You can keep working from any of the three versions. [How do they share data?](/docs/explanation/versions/#why-keep-the-old-version) That’s what *persistent* means here. Versions can share unchanged parts in memory. Keeping a second version doesn’t save anything to disk.

**Try it.** Make `retry` from `complete` instead. Which label drops out of the list of missing pieces?

### Put the pieces in order

Let’s look up every label in playback order.

```
let assemble cache =
  recording | List::map (func id -> Map::get id cache)
```

```
assemble cached
```

Expected result

```
[Some 8, None, Some 8, Some 32]
```

There’s the gap. It’s exactly where the second note should be.

```
assemble complete
```

Expected result

```
[Some 8, Some 16, Some 8, Some 32]
```

A filter can drop a position. A successful map produces one answer for every position. That’s why we used a filter to plan the download and a map to assemble the song.

Playback order comes from the list. You can build the cache in a different order and get the same recording.

```
let fromLee = {"C": 32, "B": 16, "A": 8}
```

```
fromLee == complete
```

Expected result

```
true
```

### Count the repeats

A plays twice. We’d like to know how often each block plays, even in a recording with thousands of pieces.

Start with a single count. If we’ve never seen the block, give it a count of one. Otherwise, add one.

```
let increment previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }
```

Try `increment None` and `increment (Some 1)`. You should see `Some 1` and `Some 2`.

Now give that function to [Map::update](/docs/reference/api/#mapupdate).

```
let count counts id =
  counts | Map::update id increment

let once = count {} "A"
let twice = count once "A"
```

```
twice | Map::get "A"
```

Expected result

```
Some 2
```

We keep passing the new table into the next call. A *fold* does that for us. Give it the step, `count`, and the starting table, `{}`. The list comes through the pipe.

```
let frequencies items =
  items | List::fold count {}

let plays = frequencies recording
```

Here’s what the first three calls to `count` do. Read down the rows.

| Next label | Count of A | Count of B |
|---|---:|---:|
| A | 1 | — |
| B | 1 | 1 |
| A | 2 | 1 |

The table carried from one call to the next is the *accumulator*. It’s the first argument to `count`. The next label is the second.

**Try it.** How many times does C play in the longer version?

```
frequencies extended | Map::get "C"
```

You should get `Some 2`. Try the same expression with `recording`. You still have both versions.

### Stop at the first gap

Suppose the player wants to start as soon as possible. Which missing piece should it ask for first?

```
let firstMissing cache items =
  let check soFar id =
    if missing cache id then Stop (Some id)
    else Continue soFar
  in
  items | List::fold_until check None
```

```
firstMissing cached recording
```

Expected result

```
Some "B"
```

A is present, so the search continues. B is missing, so the search stops. The second A and the final C never reach `check`.

**Predict it.** What will `firstMissing complete recording` return? What about `firstMissing cached []`?

Both return `None`. Neither search found a gap.

### When a lookup fails

The map in memory can tell you that B is absent. What if the machine you’re asking goes offline?

Imagine a reader called `lookup` that’s been given permission to ask a peer for a block. It returns an optional byte. It can also report a typed failure if the request times out. This reader is part of the exercise scenario.

Suppose A is available, B times out and C is available. You can give up on the batch at the first failure.

```
attempt (List::map lookup recording)
```

The result is an error. The second A and the final C are never requested.

Or keep an outcome for each position.

```
recording | List::map (func id -> attempt (lookup id))
```

| Position | Outcome |
|---|---|
| A | Received 8 |
| B | Request timed out |
| A | Received 8 again |
| C | Received 32 |

The difference is where you put `attempt`. Around the whole traversal, it catches the failure after the traversal stops. Inside the callback, it turns each typed failure into a value the list can hold.

The request to A still happened. Handling a failure doesn’t undo earlier work.

A peer that answers “I don’t have B” gives you a successful lookup with no value, `Ok None`. A timeout leaves the question open.

**Try thinking like the downloader.** Which version lets you retry just the failed requests?

### Take it with you

*R3 preview · Installed workflow, pending verification.*

The body of `frequencies` knows nothing about music. Try it on a list of peers who sent us blocks.

```
let senders = ["jo", "mina", "jo"]
```

```
frequencies senders | Map::get "jo"
```

Expected result

```
Some 2
```

Let’s keep that computation. Save the following as **hello.glia**. The first three definitions are the ones you used at the prompt. The file includes them so it can start in a fresh process.

```
let increment previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }

let count counts id =
  counts | Map::update id increment

let frequencies items =
  items | List::fold count {}

let main () =
  let senders = ["jo", "mina", "jo"] in
  let totals = frequencies senders in
  match Map::get "jo" totals {
    case Some n -> IO::println stdout f"Blocks from Jo: {n}"
    case None -> IO::println stdout "No blocks from Jo."
  }
```

Back in your terminal, run the file.

```sh
ww run hello.glia
```

Expected result

```
Blocks from Jo: 2
```

Remove both occurrences of `"jo"`, save and run the same command again. You should see `No blocks from Jo.`

The file uses the installed Wetware toolchain. You need permission to compile it and separate permission to run the result. The command writes to the output it receives. You only need an explicit build when you want a component to keep or share.

Use the same counting function to [count words from a pipe](/docs/how-to/words/).

### Try a fold in the notebook

Back in the teaching language, you can see each of the four calls written out. Here we use the expected bytes themselves as the identifiers again. The notebook starts fresh.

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

**Try it.** Change the starting count to 10. Now change the repeated 8 to 16. Which result changes? The sum is a useful check on your arithmetic, but swapping two values won't change it. It cannot verify the recording.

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

What if two editors want to cut the same recording? [Share the recording across cells](/docs/explanation/sharing/) and change just the second appearance of A.

[Next · Ask a peer →](/docs/tutorials/peers/)
