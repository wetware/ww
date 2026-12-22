# Read a binary header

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
