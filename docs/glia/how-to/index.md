# Cookbook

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

**R3 preview.** The library names and signatures are provisional. The examples show intended behavior and haven’t been verified with an installed release.

You want a count for each distinct word in a small text file, with one line per word in sorted order. Keep the spelling as written. For this recipe, use lowercase ASCII words separated by spaces or newlines.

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
    | Stream::fold {} count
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

The program receives standard input. It never needs a path to the file. The same `count` function that folded a list in the tutorial now folds a stream.

The sort is deliberate. A map tells you how many pears you have. If you want apples before pears, ask for that order.

**Limits.** The count table grows with the number of distinct words. This version also materializes the entries and formatted lines. Use it when the table fits in memory and each count fits in a signed 32-bit integer. Ordinary i32 addition wraps. An empty input produces no lines. A read or decoding failure stops the fold before printing begins. An output failure can leave a partial report.
