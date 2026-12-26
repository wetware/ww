# How-to guides

Run a program, work with a stream or plan a download. Each recipe includes a way to check your work.

## Run programs

- [Save a shell function](/docs/how-to/shell-function/) · Reuse a definition from the prompt in a command you can run again.
- [Run a command in a pipe](/docs/how-to/pipes/) · Read one byte from standard input and send it to the next command.
- [Keep a reusable binary](/docs/how-to/binary/) · Compile a script once and run the same WebAssembly component with different inputs.

## Work with bytes and text

- [Read a binary header](/docs/how-to/binary-header/) · Tell a zero byte apart from an incomplete header.
- [Delay a fallback](/docs/how-to/fallback/) · Read a second byte only when the preferred value is missing.
- [Print bytes as hex](/docs/how-to/hex/) · Inspect arbitrary input, including zero bytes and invalid UTF-8.
- [Filter a log](/docs/how-to/filter/) · Keep lines containing a search term, in the order they arrived.
- [Count words from a pipe](/docs/how-to/words/) · Build a frequency table and print the words in sorted order.

## Plan a download

- [Find the first missing block](/docs/how-to/missing-block/) · Stop searching as soon as you know which piece to request.
- [Stay within a budget](/docs/how-to/budget/) · Choose how many blocks to fetch before reaching a transfer limit.
- [Try a different peer](/docs/how-to/peer/) · Compare two plans without losing the original or contacting either peer.

## Share data across cells

- [Pass a snapshot](/docs/how-to/share-snapshot/) · Give two workers the same starting point and let each propose a different edit.
- [Read a shared map](/docs/how-to/shared-map/) · Look up one entry without mistaking an unavailable block for a missing key.
- [Edit a shared vector](/docs/how-to/shared-vector/) · Replace an element by index while preserving the original vector.
- [Work offline](/docs/how-to/materialize/) · Materialize shared data for local processing without network access.

## Control access

- [Keep a validator pure](/docs/how-to/pure/) · Have the compiler catch a network request hidden inside a helper.
- [Share a reader](/docs/how-to/reader/) · Let a helper check a block store while you keep the right to write.

## Troubleshoot

- [Diagnose a failed command](/docs/how-to/failed-command/) · Find out whether compilation, authorization or execution failed.
- [Check the library version](/docs/how-to/library/) · Trace a name that resolves in one session and fails in another.
