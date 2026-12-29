# API reference

Use this page to choose an operation, see what it can do and find out what you need to supply. Each editable example runs in a fresh teaching environment. Input and output are shown as hexadecimal bytes. Integer results are decimal.

## Find an operation

| Task | Start with |
| --- | --- |
| Check whether a number fits in a byte | [Byte::of_i32](/docs/reference/api/#byteof_i32) |
| Use a byte in arithmetic | [Byte::to_i32](/docs/reference/api/#byteto_i32) |
| Choose a fallback | [Option::fold](/docs/reference/api/#optionfold) |
| Read or write one byte | [IO::read_byte](/docs/reference/api/#ioread_byte) · [IO::write_byte](/docs/reference/api/#iowrite_byte) |
| Transform an immutable list | [List::map](/docs/reference/api/#listmap) · [List::filter](/docs/reference/api/#listfilter) |
| Accumulate or stop early | [List::fold](/docs/reference/api/#listfold) · [List::fold_until](/docs/reference/api/#listfold_until) |
| Look up or change a binding | [Map::get](/docs/reference/api/#mapget) · [Map::update](/docs/reference/api/#mapupdate) |
| Produce a sorted report | [Map::entries](/docs/reference/api/#mapentries) · [List::sort_by](/docs/reference/api/#listsort_by) |
| Read an IPLD-backed collection | [Shared collections](/docs/reference/api/#shared-collections) |
| Read a web page | [HTTP, HTML and URLs](/docs/reference/api/#http-html-and-urls) |
| Process a file incrementally | [Streams and text](/docs/reference/api/#streams-and-text) |

## Prelude and imports

The prelude is the set of declarations available before your first line. The first-command profile supplies five entries. Three are functions, `Byte::of_i32`, `Byte::to_i32` and `Option::fold`. Two are operations, `IO::read_byte` and `IO::write_byte`.

You can refer to these five by their qualified names without an explicit import. In `Byte::to_i32`, the double colon selects a member of the module. Qualification and import answer different questions. One chooses a name. The other brings a dependency into the program.

For a module outside your prelude, declare the dependency explicitly. For example, the [hex encoder](/docs/how-to/hex/) uses the binary I/O, stream and hex modules. Its library dependencies are the same whether you work at the prompt or save the transformation in a file.

| Name or form | Where it comes from |
| --- | --- |
| `let`, `func`, `perform` | Language syntax |
| `Byte::of_i32` | First-command prelude |
| `List::map` | Collection library in the wider R3 profile |
| `stdin`, `stdout` | Supplied stream handles in profiles that expose them |
| `worker` | A grant supplied to a particular exercise |
| `Lab::jo` | Simulated peer in the teaching notebook |

Importing an I/O module makes its operations available by name. The caller still has to supply access to a stream. See [what a name gives you](/docs/explanation/capabilities/#what-does-a-name-give-you).

## Which source does an import use?

The compiler and shell read the standard library from the effective FHS. The effective CID of the standard-library directory identifies the selected library: `lib/glia/stdlib` by convention. Under the same effective FHS the compiler and shell resolve the same source modules. Different effective roots may supply different libraries.

A standard-library overlay is an intended feature. Mount or compose an ordinary FHS layer at the library directory to replace a module; remove the overlay to recover the original library. There is no separate Glia library signature or inventory. A compiled application carries the library code it uses and needs no source library at runtime.

To inspect a dependency, inspect the `.glia` source under the effective library directory. Importing a module confers no authority. [Compare two selections](/docs/how-to/library/).

## Reading these entries

**First-command profile.** The five entries below use the [command contract](https://github.com/wetware/ww/blob/42e467f78d06cb6e6bc2bc6e24229bbd633fd81b/doc/glia/command-contract.md). A pure conversion needs no grant. A higher-order function can invoke a supplied callback that needs one.

**R3 library sketches.** The collection and stream examples describe the intended programming model. Their public names, signature spellings and exact prelude membership are provisional. They omit import declarations until the module syntax is settled. See [what works where](/docs/reference/#what-works-where) for execution profiles.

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

**The fallback is eager.** All three arguments are evaluated before the choice. A read in the fallback position consumes input even if the optional value contains a byte. To delay work, pass functions for both outcomes and call the selected function afterward. [Run both versions of a delayed read](/docs/how-to/fallback/) or [see the extra request in chapter 20](/docs/tutorials/peers/#20-the-reply-never-came).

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

**Library sketch.** [Walk through the examples](/docs/tutorials/files/#12-follow-the-list).

The signatures here and in Map are sketches. Read an arrow as “takes this, then gives you that.” The same type variable, such as `'a`, stands for the same type wherever it appears in a signature. A repeated `!e` carries the callback’s effects into the traversal.

A list is a finite immutable sequence. In shell examples, submit each box separately. Positions matter and duplicates are allowed. Each traversal starts at the beginning. These operations need no grants of their own. A supplied function can require grants and contribute effects.

### Choosing a traversal

| Need | Operation | Visits |
| --- | --- | --- |
| One output per input | `map` | Every position |
| Only the matching inputs | `filter` | Every position |
| A summary | `fold` | Every position |
| A summary or an early answer | `fold_until` | Through the stopping position |

These are strict operations. A callback failure that escapes stops the traversal. Effects already performed remain observable. Mapping a list and then filtering the result finishes the map before it starts the filter. Interleaving those passes could change what you see.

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

**Library sketch.**

Here `map<'v>` is shorthand for a map with string keys and values of type `'v`. A resident map associates string keys with values in memory. Keys compare by their original UTF-8 bytes. For example, a single é and an e followed by a combining acute accent are distinct keys. Equal maps have the same bindings regardless of how they were constructed, provided the values support equality. No operation here requires network access. A callback can have effects of its own.

### Equality and order

Two resident maps with the same keys and equal values compare equal even if you inserted the keys in a different order. Replacing a value leaves the set of keys unchanged. Removing and reinserting a key needn’t leave any visible record of the intermediate state.

For a fixed key set in the same compatibility profile, traversal order is deterministic across supported hosts. The language does not promise alphabetical order. If a protocol needs a specific byte representation, choose an explicit ordering and encoding for the wire format.

### Change or replace?

Use `insert` if you already know the new value. Use `update` when you need the previous value. Use `remove` when the binding should disappear regardless of its contents.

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

## Shared collections

*Standard library design · operation names and signatures are provisional.*

| Operation | Successful answer | What can go wrong |
| --- | --- | --- |
| Look up a key in a resident `Map` | An optional value | An absent key gives `None`. No block read is needed. |
| Look up a key in a `SharedMap` | An optional value from the selected version | A required block may be unavailable. Resolution can suspend or fail. |
| Materialize a shared map | A resident map | A read or decoding failure can prevent completion. |
| Read a shared vector position | The entry at that position in the selected version | Resolving the collection may fail. Check the position against the version you’re editing. |

A shared read needs authority to resolve the blocks it may use. A cache hit can save a read. It doesn’t make the general operation pure. [Handling a typed failure](/docs/reference/types/#typed-failures) leaves the other effects of the call in place.

After successful materialization, lookups in the resulting map are pure. If a value is a CID, following that link remains a separate operation. Keeping a resident map in a session gives no guarantee that a linked block will still be available tomorrow.

See [Read a shared map](/docs/how-to/shared-map/), [Edit one position](/docs/how-to/shared-vector/) and [Work offline](/docs/how-to/materialize/). The examples use application-supplied readers. The browser notebook performs no shared storage requests.

## Streams and text

**Library sketches.** A list already holds its elements. A live stream may have to wait for the next one. Use the same named transformation at the prompt and inside a command when both have the same dependencies and grants.

| Operation | Produces | What it needs |
| --- | --- | --- |
| `IO::chunks input` | A stream of byte chunks | A readable input |
| `Text::lines input` | Text records | A readable UTF-8 input |
| `Text::words input` | Words | A readable UTF-8 input |
| `Stream::map f source` | One transformed item per input | Whatever `f` and the source require |
| `Stream::filter keep source` | Matching items | Whatever the test and source require |
| `Stream::fold step initial source` | A final accumulator | The source and step, through completion |
| `IO::write_all output chunks` | An output operation | Writable output and the upstream requirements |
| `IO::write_lines output lines` | A text output operation | Writable output and the upstream requirements |

### Constructing and consuming

```
let errors input =
  input
  | Text::lines
  | Stream::filter (String::contains "error")
```

Defining `errors` performs no read. Constructing the deferred transformation evaluates its arguments, including any work needed to obtain the callback. Reading records and applying the test happen as a consumer requests output.

```
let main () =
  errors stdin | IO::write_lines stdout
```

Here the consumer can wait for input or output. A failed read, a decoding error or a failed write can end the operation. Earlier output may already have reached the next process. [Try the log filter](/docs/how-to/filter/).

### Consumption and reuse

A second name for the same live reader shares its current position. It cannot rewind the source. A second traversal of an immutable list starts from the beginning.

A consumer can stop early. Bounded read-ahead may already have brought bytes into a buffer. The implementation must not apply a callback to extra logical elements after the requested prefix. Keep using the same reader according to its ownership rules if you need the remaining data.

### Binary or text?

Use bytes when every possible octet must survive. Use text when your operations depend on characters or record boundaries. A UTF-8 character may straddle two chunks. Wait for enough bytes to decide whether it is valid. See [where a line ends](/docs/explanation/streams/#where-does-a-line-end).

The [word counter](/docs/how-to/words/) uses lowercase ASCII words separated by spaces and newlines. The example makes no promise about punctuation, Unicode word boundaries, newline normalization or how a final unterminated record is handled.

### Related helpers

- `Hex::encode` maps each byte to two hexadecimal digits, preserving leading zeroes. See [print bytes as hex](/docs/how-to/hex/).
- `String::contains "error"` yields a predicate for a literal substring. It can match a word inside a longer word.
- `Pair::first` selects the first element of a pair. With map entries, that element is the key.

These helpers describe the recipes’ intended behavior. They belong to the same provisional inventory as the stream operations.

## Counting lines

*Library sketch.* The [link counter](/docs/tutorials/links/#6-read-from-a-pipe) uses the command’s input and output handles.

| Operation | Behavior |
| --- | --- |
| `Stream::count` | Consume a finite stream, returning the number of items. A failed read propagates. |
| `Stream::distinct` | Keep each distinct value on its first appearance. Memory use depends on the number of distinct values. |
| `Int::to_string` | Format a count as decimal text. |
| `IO::println stdout` | Write one line to the supplied output, including a trailing newline. |

The Wetware walkthrough uses an implicit output and opens input with `IO::stdin ()`. The examples here use explicit stream handles. Both describe the same input and output for the exercise.

## HTTP, HTML and URLs

*Standard library design.* These names describe the [crawler lesson](/docs/tutorials/web/). They are proposals for the wider library. No network operation runs in this notebook.

| Operation | Input and result | Boundary |
| --- | --- | --- |
| `Url::parse text` | Parse an absolute URL. | Invalid input can fail locally. |
| `Url::resolve base reference` | Interpret a relative or absolute reference using a base URL. | May produce a different origin. No request is sent. |
| `Url::without_fragment url` | Remove the fragment and keep the query. | A document identity choice for this crawler. |
| `Url::same_origin base url` | Compare scheme, host and effective port. | Pure comparison. Confers no authority. |
| `Url::path_and_query url` | Keep the request path and query for an already checked origin. | Use only while the origin is known. |
| `Html::parse text` | Build a document from decoded HTML. | Parsing alone never fetches a subresource. |
| `Html::select selector document` | Return matching elements in document order. | The exercise uses a fixed selector. |
| `Html::attribute name element` | Read an attribute selected as present. | Missing attributes need an explicit policy in a general reader. |
| `Http::get_html client url` | Obtain a bounded HTML response as text. | Needs an authorized reader. May suspend or fail. |

The lesson assumes an origin-limited client with redirects disabled. A refusal, timeout, unsuccessful response, wrong media type, excessive body or decoding failure must stay distinguishable from a successful page containing no links. The caller chooses whether to retry a failure. The [crawler’s acceptance rule](/docs/tutorials/recovery/#22-accept-an-answer-once) keeps a late reply from changing an accepted result.
