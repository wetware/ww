# Cookbook

Pick a task. Each recipe includes a way to check your work.

| I want to… | Start here |
| --- | --- |
| Turn an idea into a command | [Save a shell function](/docs/how-to/#save-a-shell-function) · [Run it in a pipe](/docs/how-to/#run-a-command-in-a-pipe) · [Keep a binary](/docs/how-to/#keep-a-reusable-binary) |
| Work with bytes | [Read a header](/docs/how-to/#read-a-binary-header) · [Delay a fallback](/docs/how-to/#read-a-fallback-only-when-needed) · [Encode a stream](/docs/how-to/#print-bytes-as-hex) |
| Work with text | [Filter a log](/docs/how-to/#filter-a-log) · [Count words](/docs/how-to/#count-words-from-a-pipe) |
| Plan a download | [Find a missing block](/docs/how-to/#find-the-first-missing-block) · [Set a budget](/docs/how-to/#keep-a-download-within-budget) · [Reuse a plan](/docs/how-to/#try-a-different-peer) |
| Control access | [Keep validation local](/docs/how-to/#keep-a-validator-pure) · [Share a reader](/docs/how-to/#share-a-reader) |
| Fix a problem | [Separate build and launch failures](/docs/how-to/#find-out-why-a-command-failed) · [Check the library](/docs/how-to/#check-which-library-you-used) |

The terminal examples assume a running Wetware Host and an installed Glia toolchain. The editable examples use the teaching evaluator. Recipes marked **Library sketch** use proposed names for the R3 library. See [what works where](/docs/reference/#what-works-where).

## Save a shell function

You want to print the letter A from its ASCII code, 65. Start with the installed shell.

```sh
ww glia shell
```

Define a function, then submit each call separately.

```
let letter n = Byte::of_i32 n
```

```
letter 65
```

Expect `Some 65`. Try `letter 321`. The conversion returns `None` because 321 won’t fit in one byte.

Save the definition in **hello.glia**. Give the command an entry point that writes a byte when the conversion succeeds.

```glia example=204 mode=f scenario=normal input=
let letter n = Byte::of_i32 n
let emit b = perform IO::write_byte b
let main () = Option::fold () emit (letter 65)
```

*Expected value () · Output 41*

Back at your regular terminal, run the file.

```sh
ww run hello.glia
```

You should see **A**. Your next prompt may appear on the same line. The command wrote one byte and no newline. The notebook shows that same byte in hexadecimal as `41`.

Change 65 to 66, save and rerun. If you still see A, check which file you saved and which path you passed to `ww run`. A copy you compiled earlier stays unchanged.

## Run a command in a pipe

Save the following as **first.glia**. It copies at most one byte from standard input to standard output.

```glia example=205 mode=f scenario=normal input=00ff
let emit b = perform IO::write_byte b
let main () =
  Option::fold () emit (perform IO::read_byte ())
```

*Expected value () · Input 00 ff · Output 00*

Use `od` to see the output, including bytes that your terminal can’t display.

```sh
printf '\000\377' | ww run first.glia | od -An -tx1
```

Expect a single `00`. Try empty input.

```sh
printf '' | ww run first.glia | wc -c
```

Expect zero bytes. In the first test you read a byte whose value was zero. In the second, there was no byte to read.

To use a file, redirect it into the command.

```sh
ww run first.glia < input.bin > first.bin
```

The shell opens the files. The program needs only its two streams. Keep diagnostics on standard error so another command can consume the output without stripping messages.

## Keep a reusable binary

Once you’re happy with [first.glia](/docs/how-to/#run-a-command-in-a-pipe), save a component you can run again.

```sh
ww glia compile first.glia -o first.wasm
printf 'Glia' | ww run first.wasm
```

Expect **G**. Compare the source and component paths with the same input.

```sh
printf 'Glia' | ww run first.glia > from-source.bin
printf 'Glia' | ww run first.wasm > from-binary.bin
cmp from-source.bin from-binary.bin
```

Check that each run succeeded. Then a silent `cmp` with status zero means the bytes agree. Two failed commands can also leave two empty files.

If you change the source, run it directly while editing. Recompile when you want to replace the saved component. Whoever runs that component needs their own [execution grant](/docs/explanation/#can-i-borrow-your-compiler).

## Read a binary header

A packet starts with two bytes. The first is a version number and the second is a flag. Zero is valid in either position. You need to detect a short header without accidentally treating zero as missing.

Read both bytes, in order. Keep the optional values until you know which reads succeeded.

```glia example=201 mode=f scenario=normal input=0100ff
let next () = perform IO::read_byte ()
let header = (next (), next ())
```

*Expected value (Some 1, Some 0) · Input 01 00 ff*

Change **Input · hex** and run it again.

| Input | Result | What to do |
| --- | --- | --- |
| `01 00 ff` | `(Some 1, Some 0)` | Accept the header. The next read gets `ff`. |
| `01` | `(Some 1, None)` | Report a truncated header. |
| Empty | `(None, None)` | The stream ended before a new packet began. |

To check that the payload is still there, add this line at the end of the example.

```
let result = (header, next ())
```

With the original input, the last element is `Some 255`. The two reads that built `header` happened once.

The notebook closes the input after the final byte. A live stream may wait for more data. A failed read raises a [typed failure](/docs/reference/types/#typed-failures) instead of returning `None`.

## Read a fallback only when needed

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

## Print bytes as hex

**Library sketch.** Use this when the input might include zero bytes or invalid text. Each input byte becomes two hexadecimal digits. Keep the stream binary all the way through.

Save as **hex.glia**.

```
let encode input output =
  input
  | IO::chunks
  | Stream::map Hex::encode
  | IO::write_all output

let main () = encode stdin stdout
```

```sh
printf '\000\017\377' | ww run hex.glia
```

The three bytes are 0, 15 and 255. Expect six digits, `000fff` with lowercase letters or `000FFF` with uppercase. Check the length independently.

```sh
printf '\000\017\377' | ww run hex.glia | wc -c
```

Expect **6**. An empty stream produces no digits. The leading zero in `0f` matters. Dropping it would make the boundary between successive bytes ambiguous.

The encoder can handle each chunk independently. Try feeding the same file through producers with different buffer sizes. Its encoded bytes must stay the same. [Why chunk boundaries matter](/docs/explanation/#where-does-a-line-end) explains why the same trick fails for text.

## Filter a log

**Library sketch.** Print lines containing the lowercase substring `error`. Preserve the order and keep repeated lines.

Save as **errors.glia**.

```
let errors input =
  input
  | Text::lines
  | Stream::filter (String::contains "error")

let main () =
  errors stdin | IO::write_lines stdout
```

```sh
printf 'ready\nerror 7\nError 9\nerror 7\n' | ww run errors.glia
```

Expected output

```
error 7
error 7
```

This is a substring search. It also matches `errors` and `no error`. If your log has a severity field, parse the field before comparing it.

Use a text reader for UTF-8 logs. A decoding failure can arrive after earlier lines have reached the next command. Use the [hex encoder](/docs/how-to/#print-bytes-as-hex) to inspect an unfamiliar binary file first.

## Find the first missing block

**Library sketch.** You want to resume playback as soon as possible. Ask for the first missing piece in playback order. Stop searching as soon as you find one.

```
let first_missing cache blocks =
  let check _ id =
    match Map::get id cache {
      case Some _ -> Continue None
      case None -> Stop (Some id)
    }
  in
  blocks | List::fold_until check None
```

Try an inventory with a zero-length block. Presence is what matters.

```
let blocks = ["A", "B", "A", "C"]
let cache = {"A": 0, "C": 32}
```

```
first_missing cache blocks
```

Expect `Some "B"`. The search visits A and B. It skips the second A and C.

After the download, add B to a new inventory and check both versions.

```
let updated = cache | Map::insert "B" 16
```

```
(first_missing updated blocks, first_missing cache blocks)
```

Expect `(None, Some "B")`. An empty playback list also gives `None`.

This search never contacts a peer. If you need a count of **all** missing positions, use [List::filter](/docs/reference/api/#listfilter) followed by [List::length](/docs/reference/api/#listlength). For the first missing block, [List::fold_until](/docs/reference/api/#listfold_until) lets you stop early.

## Keep a download within budget

**Library sketch.** A peer offers blocks in order. You have a 24 MiB transfer budget. Take the longest prefix that fits, without skipping ahead to smaller blocks.

```
let plan budget sizes =
  let take state size =
    let (left, n) = state in
    if size > left then Stop state
    else Continue (left - size, n + 1)
  in
  sizes | List::fold_until take (budget, 0)
```

```
plan 24 [8, 16, 32, 4]
```

Expect `(0, 2)`. You can take the first two blocks. The third would exceed the budget.

Try `plan 23 [8, 16, 4]`. Expect `(15, 1)`. The final block would fit on its own, but the second block ends the prefix.

Use nonnegative sizes and a budget expressed in the same units. Keep the budget, each size and the number of blocks within the signed 32-bit range. This plans a transfer from advertised sizes. Enforce the limit again as bytes arrive.

## Try a different peer

**Library sketch.** You want to compare two download plans without contacting either peer. Keep the block IDs fixed and change only the preferred source for B.

```
let original = {"A": "Mina", "B": "Jo"}
let nearby = original | Map::insert "B" "Lee"
let offline = original | Map::remove "B"
```

Check each plan against the same key.

```
let source plan = Map::get "B" plan
```

```
(source original, (source nearby, source offline))
```

Expect `(Some "Jo", (Some "Lee", None))`. The last plan has no preferred source for B. You can still fall back to the original.

These strings name peers for the plan. To request bytes you’ll also need a reference to the selected store. See [who makes the next call](/docs/explanation/#who-makes-the-next-call).

## Keep a validator pure

Suppose a block validator must check transactions against a local snapshot. You want the compiler to catch a future change that adds a network request or writes a log.

### Declare the boundary

Place `!pure` between the final parameter and the equals sign. In this illustrative excerpt, your application supplies `check`.

```
let validate snapshot block !pure =
  check snapshot block
```

The check includes effects that reach the validator through functions it calls. Giving a remote lookup a warm cache does not remove its potential network effect.

### Move the operation

1. Obtain the missing blocks before calling `validate`. Handle unavailable data separately from an invalid transaction.
2. Pass the validator a snapshot it can read entirely from memory.
3. Return a decision. Let the caller handle logging, publishing and storage.

### Verify the change

Open the [validation exercise](/#local). Choose **Fetch a block** and then **Write a log**. Both violate the promise. Choose **Local state** to see a check that stays within the boundary.

A pure calculation can still be wrong or fail to finish. Test the protocol’s decisions against expected outcomes as well.

## Count words from a pipe

**Library sketch.**

You want a count for each distinct word in a small text file, with one line per word in sorted order. Preserve the spelling. For this recipe, use lowercase ASCII words separated by spaces or newlines.

Save this as **frequencies.glia**.

```
let increment previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }

let count counts id =
  counts | Map::update id increment

let format entry =
  let (word, n) = entry in
  f"{word} {n}"

let main () =
  let totals =
    stdin
    | Text::words
    | Stream::fold count {}
  in
  totals
  | Map::entries
  | List::sort_by Pair::first
  | List::map format
  | IO::write_lines stdout
```

Try a short input first.

```sh
printf 'pear apple pear\n' | ww run frequencies.glia
```

Expected result

```
apple 1
pear 2
```

Now use a file.

```sh
cat input.txt | ww run frequencies.glia
```

The program receives standard input. It never needs a path to the file. The same `count` function works with a list or a stream.

The sort is deliberate. A map tells you how many pears you have. If you want apples before pears, ask for that order.

**Limits.** The count table grows with the number of distinct words. This version also materializes the entries and formatted lines. Use it when the table fits in memory and each count fits in a signed 32-bit integer. Ordinary i32 addition wraps. An empty input produces no lines. A read or decoding failure stops this fold before printing begins. An output failure can leave a partial report.

## Share a reader

Your downloader has access to a block store. Give a helper enough access to check for a piece without letting it replace one.

1. Choose a reference that exposes only the read operation on the intended store. If the reference exposes writes too, obtain a narrower one from the provider before sharing it.
2. Pass the reader to the helper. Keep administration and write references with their owner.
3. Check what happens when the block is present, absent and inaccessible. Record these outcomes separately.

Try the [block-store simulation](/#grants). Select each grant before pressing **Fetch block**.

| Grant | What to check |
| --- | --- |
| No grant | The downloader sends no request. |
| Read A | The downloader receives a block from A. |
| Read B | The downloader asks B. B has no copy. |

Now try **Try to write**. Neither reader exposes that operation. A missing block and a missing permission lead to different fixes. [Diagnose a missing grant](/docs/reference/diagnostics/#missing-permissions).

## Find out why a command failed

Keep the source and input constant. Change one step at a time.

1. Compile [first.glia](/docs/how-to/#run-a-command-in-a-pipe) to a fresh destination. If compilation fails, read the first diagnostic on standard error. Check the source location, selected library and access to the compiler.
2. After a successful build, run the exact file you just produced.
3. Supply known input and inspect the output bytes. A read from an open terminal can wait indefinitely.

```sh
ww glia compile first.glia -o check.wasm &&
  printf 'OK' | ww run check.wasm
```

Expect **O**. The `&&` prevents an old component from running after a failed build. If the build succeeds but launch is denied, check execution authority on the selected Host. Changing the program’s return type won’t grant it permission to run.

For a diagnostic that points into a helper, [trace the first unexpected effect](/docs/reference/diagnostics/#trace-an-unexpected-effect).

## Check which library you used

If a name works in one session and fails in another, compare the inputs to the two checks.

1. Record the command path or shell session, selected profile and toolchain generation for each check.
2. Compare the library inventory identities. The same compiler executable can accompany different source inventories.
3. In the installed generation’s read-only source view, locate the module listed by the inventory and inspect the matching `.glia` declaration. Check whether the member is public and whether your profile supplies it in the prelude.
4. Repeat the check in a fresh session with the same profile and generation as the command. Keep the original session open until you have compared the results.

A file with the same name in your project does not replace an authenticated standard module. If the inventory is incomplete, repair the installation as a unit. See [module resolution](/docs/reference/api/#which-source-does-an-import-use).

The exact source-view command and inventory display depend on the packaging interface. This procedure names the information to compare.
