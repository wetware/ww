# Bytes, text and streams

## Where does a line end?

Imagine the word *café* arriving over a pipe. Its UTF-8 bytes might arrive in two chunks.

```
63 61 66 c3
a9 0a
```

The first chunk ends halfway through the last letter. The second begins with the rest of it and ends with a newline. Neither chunk is a complete line. Taken together they’re perfectly good text.

A byte reader can hand each chunk straight to a hex encoder. An incremental text decoder keeps the unfinished character until it has enough bytes to decide what it means. A line reader has a different job. It waits for the record boundary.

These distinctions matter even on one machine. Changing a producer’s buffer size mustn’t turn one match into two, lose a letter or make valid input appear malformed. A stream that ends halfway through a character really is malformed. A chunk that ends there is routine.

A slow consumer also changes the pace. When the writer can’t accept more bytes, bounded buffering lets the reader slow down. A program that collects every line in a list gives up that advantage. Even a streaming program that needs an entire record at once has to account for the largest record.

Compare [hex encoding](/docs/how-to/hex/) with [filtering a log](/docs/how-to/filter/).
