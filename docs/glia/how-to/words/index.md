# Count words from a pipe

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
