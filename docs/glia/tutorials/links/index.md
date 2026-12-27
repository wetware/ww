# Five links, three destinations

Here’s everything our front page links to. Save these five lines in **paths.txt**. Keep the repeated lines.

```
/about
/docs
/contact
/about
/docs
```

## 5. Read a pipeline

Start a fresh Glia shell. Give the same paths a name.

```
let paths = ["/about", "/docs", "/contact", "/about", "/docs"]
```

```
paths | List::length
```

Expect `5`. A list remembers both order and repetition. Let’s print the addresses in our heads first.

```
let address path = f"https://field.example{path}"
```

```
paths | List::map address | List::reverse
```

The first result is `"https://field.example/docs"`. Why? The last item was `"/docs"`. We transformed every item, then reversed the resulting list.

`List::map` takes a function as its first argument. We passed `address` itself. Writing `address "/about"` would pass a string instead. Try it and read the complaint.

Here’s the same idea with numbers. Pass a different operation to `twice` by replacing `add_one` with `double`.

```glia example=502 mode=f scenario=normal input=
let twice f x = f (f x)
let add_one n = n + 1
let double n = n * 2
let answer = twice add_one 5
```

*Expected value 7*

With `double` you get 20. The function `twice` knows how to use its argument without knowing what the argument does.

## 6. Read from a pipe

Save this as **count.glia**.

```
let count paths =
  paths | Stream::count

let main () =
  stdin
  | Text::lines
  | count
  | Int::to_string
  | IO::println stdout
```

```sh
cat paths.txt | ww run count.glia
```

You should see `5`. The outer pipe carries bytes between programs. The pipes inside Glia pass values between functions. Here those values include an input stream, a stream of lines, a number and a string.

Change just the definition of `count`.

```
let count paths =
  paths | Stream::distinct | Stream::count
```

Run the same command. Expect `3`. Feed it an empty file and expect `0`. The second version needs to remember the distinct paths it has already read. Even a program that reads one line at a time can run out of memory if you give it enough different paths.

## 7. Count each destination

Back in the shell, ask a more interesting question. Which pages did we link to twice?

```
let increment_count previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }
```

A missing key has no count. The first visit supplies one. Try `increment_count None` and `increment_count (Some 1)`. Expect `Some 1` and `Some 2`.

```
let increment counts path =
  counts | Map::update path increment_count
```

```
let once = increment {} "/docs"
let twice_seen = increment once "/docs"
```

```
(Map::get "/docs" once, Map::get "/docs" twice_seen)
```

Expected `(Some 1, Some 2)`. Both tables still exist. You can start a different experiment from `once` whenever you like.

`Map::update` calls `increment_count` exactly once, even when the key is absent. Returning `None` from that callback would remove the key.

## 8. Give the loop a name

```
let frequencies items =
  items | List::fold increment {}
```

```
let totals = frequencies paths
```

A fold carries a running answer. It starts with the empty map, calls `increment` with that map and the first path, then passes the returned map to the next call. The running answer always comes first.

```
let repeated entry =
  let (_, n) = entry in
  n > 1
```

```
totals
| Map::entries
| List::filter repeated
| List::map Pair::first
| List::sort_by (func path -> path)
```

Expect `["/about", "/docs"]`. The last line asks for alphabetical order. Ordinary map traversal is deterministic, but the alphabet has nothing to do with it.

**Try it.** Add a second `"/contact"`. Keep `totals` and name the new table `revised`. How many destinations are there now? Still three. Which of them occur twice? All three.

[Next · Follow the links →](/docs/tutorials/frontier/)
