# API reference

The [first-command profile](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/command-contract.md) supplies three ordinary functions and two stream operations. Each editable example runs in a fresh teaching environment. The [collections preview](/docs/reference/api/#list) is a static walkthrough. Input and output use hexadecimal bytes. Values display in decimal.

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

## List

**R3 preview.** The library names and signatures are provisional. The examples show intended behavior and haven’t been verified with an installed release. These entries are separate from the five first-command entries. [Walk through the examples](/docs/tutorials/files/#12-follow-the-list).

The signatures here and in Map are sketches. Read an arrow as “takes this, then gives you that.” The same type variable, such as `'a`, stands for the same type wherever it appears in a signature. A repeated `!e` carries the callback’s effects into the traversal.

A list is a finite immutable sequence. In shell examples, submit each box separately. Positions matter and duplicates are allowed. Each traversal starts at the beginning. These operations need no grants of their own. A supplied function can require grants and contribute effects.

## List::length

*Proposed signature*

```
length : list<'a> -> i32
```

`List::length items` returns the number of positions, including repeated values.

```
List::length ["A", "B", "A"]
```

Expected **3**. An empty list has length zero.

## List::reverse

*Proposed signature*

```
reverse : list<'a> -> list<'a>
```

`List::reverse items` returns the elements in reverse order. The original remains available.

```
List::reverse ["A", "B"]
```

Expected `["B", "A"]`.

## List::map

*Proposed signature*

```
map : ('a -> 'b !e) -> list<'a> -> list<'b> !e
```

`List::map transform items` applies the function once per position, from left to right, until completion or an escaping failure. Successful results retain their positions.

```
["A", "B", "A"] | List::map (func id -> f"block-{id}")
```

Expected `["block-A", "block-B", "block-A"]`. For an empty input the function is never called. See [When a lookup fails](/docs/tutorials/files/#when-a-lookup-fails).

## List::filter

*Proposed signature*

```
filter : ('a -> bool !e) -> list<'a> -> list<'a> !e
```

`List::filter keep items` tests each position from left to right. Keeps every position for which the callback returns true, preserving order and duplicates. An escaping failure stops the traversal.

```
["A", "B", "A"] | List::filter (func id -> id == "A")
```

Expected `["A", "A"]`.

## List::fold

*Proposed signature*

```
fold : ('s -> 'a -> 's !e) -> 's -> list<'a> -> 's !e
```

`List::fold step initial items` calls `step accumulator item` from left to right. The returned value becomes the next accumulator. An empty list returns `initial`. A typed failure escapes immediately.

```
let subtract remaining size = remaining - size
```

```
[8, 16] | List::fold subtract 64
```

Expected **40**. The first call computes `64 - 8`. The next computes `56 - 16`.

## List::fold_until

*Proposed signature*

```
fold_until : ('s -> 'a -> step<'s> !e) -> 's -> list<'a> -> 's !e
```

`List::fold_until step initial items` calls `step accumulator item`. Here `step` names the two possible decisions. A `Continue` supplies the next accumulator. A `Stop` returns its payload immediately. Exhaustion returns the final accumulator. A typed failure propagates separately. Returning a result value such as `Error e` as the accumulator does not by itself stop a fold.

```
let beforeB n id =
  if id == "B" then Stop n else Continue (n + 1)
```

```
["A", "B", "C"] | List::fold_until beforeB 0
```

Expected **1**. The callback never sees C.

## List::sort_by

*Proposed signature*

```
sort_by : ('a -> string !pure) -> list<'a> -> list<'a>
```

`List::sort_by key items` returns a list in ascending order of the selected key. This example shows just the case of a pure string key function and distinct ASCII keys. Tie handling is outside this example.

```
[("pear", 2), ("apple", 1)] | List::sort_by Pair::first
```

Expected `[("apple", 1), ("pear", 2)]`.

## Map

**R3 preview.** The names and signatures below are provisional.

Here `map<'v>` is shorthand for a map with string keys and values of type `'v`. A resident map associates string keys with values in memory. Keys compare by their original UTF-8 bytes. For example, a single é and an e followed by a combining acute accent are distinct keys. Equal maps have the same bindings regardless of how they were constructed, provided the values support equality. No operation here requires network access. A callback can have effects of its own.

## Map::get

*Proposed signature*

```
get : string -> map<'v> -> option<'v>
```

`Map::get key table` returns `Some value` when the key is present and `None` otherwise. Lookup is pure. Obtaining the data from a remote store is a separate, fallible operation that requires authority.

```
let sizes = {"empty": 0}
```

```
(Map::get "empty" sizes, Map::get "unknown" sizes)
```

Expected `(Some 0, None)`. Zero is a value.

## Map::insert

*Proposed signature*

```
insert : string -> 'v -> map<'v> -> map<'v>
```

`Map::insert key value table` returns a map with the binding added or replaced. The input map is unchanged.

```
let old = {"copies": 2}
let revised = old | Map::insert "copies" 3
```

```
(Map::get "copies" old, Map::get "copies" revised)
```

Expected `(Some 2, Some 3)`.

## Map::remove

*Proposed signature*

```
remove : string -> map<'v> -> map<'v>
```

`Map::remove key table` returns a map without that key. Removing an absent key leaves the same bindings.

```
{"A": 8, "C": 32} | Map::remove "A" | Map::get "A"
```

Expected `None`.

## Map::update

*Proposed signature*

```
update : string -> (option<'v> -> option<'v> !e)
  -> map<'v> -> map<'v> !e
```

`Map::update key change table` calls `change` **exactly once**, even when the key is absent. The callback receives the previous value as an option and returns an option.

| Previous entry | Callback returns | New entry |
|---|---|---|
| Absent | `Some v` | Insert v |
| Present | `Some v` | Replace with v |
| Present | `None` | Remove the key |
| Absent | `None` | Keep it absent |

```
let toggle previous =
  match previous {
    case None -> Some 1
    case Some _ -> None
  }

let enabled = {} | Map::update "debug" toggle
let disabled = enabled | Map::update "debug" toggle
```

```
(Map::get "debug" enabled, Map::get "debug" disabled)
```

Expected `(Some 1, None)`.

For optional values, returning `Some None` stores an empty option under the key. Returning `None` removes the key.

Resuming a suspended update never repeats the callback. If `change` raises a typed failure, it propagates. No updated map is returned. The old map remains available. Effects already performed by the callback are not undone.

## Map::entries

*Proposed signature*

```
entries : map<'v> -> list<(string, 'v)>
```

`Map::entries table` produces key-value pairs. Within a compatibility profile and key domain, the same set of keys gives the same order across supported hosts. Values, edit history and storage layout do not affect it. That order needn’t be alphabetical. Request sorting explicitly whenever output order matters.

```
{"z": 1, "a": 2} | Map::entries | List::sort_by Pair::first
```

Expected `[("a", 2), ("z", 1)]` after sorting.
