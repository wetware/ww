# Glia R3 text qualification

[Issue #1137](https://github.com/wetware/ww/issues/1137) supplies the text cases for the [R3 inventory](https://github.com/wetware/ww/issues/1101). The [merged design](../../../doc/glia/language-design.md#data-and-sessions) distinguishes bytes from valid UTF-8. The [incremental I/O contract](../../../doc/glia/README.md#text-and-open-questions) separates malformed text, incomplete clean EOF and transport failure. [Issue #1136](https://github.com/wetware/ww/issues/1136#issuecomment-7856163302) accepts a shared advancing cursor and stopping folds. The preserved local research in `.context/1136/model.rs` informed the carry and suffix cases. The new fixtures use separate validation code and test traces.

## Replay

From the repository root:

```sh
mkdir -p .context/tmp
rustc --edition 2021 --test -D warnings tests/glia/text/utf8.rs -o .context/tmp/glia-1137-tests
.context/tmp/glia-1137-tests --nocapture
```

The incremental model classifies bytes explicitly. The independent oracle uses Rust's whole-input UTF-8 validator. Observations contain Unicode scalars with half-open source byte spans, followed by one terminal result. Offsets start at byte zero. Malformed input reports the start of the invalid sequence. Truncation reports the incomplete span. Upstream failures preserve the cause and the position after the last supplied byte. The decoder returns each valid scalar before reporting a later error. A clean EOF or error is sticky. Repeated demand makes no further source calls.

The fixture compares all nonempty chunk partitions of each representative prefix, with empty chunks inserted at the boundaries. It tests clean EOF and two upstream failures at each prefix, including after incomplete sequences. It also checks all 65,536 lead/next byte pairs with fixed trailing bytes. Negative controls expose chunk-local validation, loss of a valid prefix, conversion of transport failure to EOF and loss of a prefetched record suffix.

A 1 MiB stream split into single bytes reached three pending prefix bytes and one EOF observation. The decoder uses a scalar accumulator and borrows one current chunk. The source must bound chunk size to bound retained backing storage. The record model uses fixed payload storage and one pending CR position. Returned record strings belong to the consumer. These checks cover model state and demand counts. Allocation, suspended reads, command/shell parity and generated Glia remain unqualified.

## Lookahead and retained suffix

With a two-byte payload limit, the scalar-first model has accepted `ab` and holds a pending CR at byte 2. At this point the decoder has consumed three bytes and has made one source request.

| Next read or outcome | Record observation | Decoder cursor after demand | Unread suffix in the current chunk |
| --- | --- | --- | --- |
| `LF z` | `ab` with CRLF and span `0..4` | 4 | `z` |
| `éz` | Oversize at CR, byte 2 | 5 | `z` |
| Clean EOF | Oversize at CR, byte 2 | 3 | Empty |
| `E2 ! z` | Malformed sequence at byte 3 | 5 | `z` |
| `E2` then clean EOF | Truncated span `3..4` | 4 | Empty |
| `E2` then reset | Upstream reset at byte 4 | 4 | Empty |

A decoded non-LF scalar advances the decoder before oversize latches. Malformed lookahead consumes the offending byte. The decoder owns the unread suffix through the shared view. Successful early stop leaves that suffix available through an alias. After failure, the fixture repeats the latched result without advancing or refilling. The consumed lookahead and unread suffix have no defined public recovery or raw-read handoff policy.

Logical lines expose payloads alone. Lossless records retain the original terminator and source span with each payload. The alias test reconstructs `\r\n\nx\rlast` byte for byte from the lossless records. The logical payload sequence is `["", "", "x\rlast"]`.

## Ratified whitespace policy

General-purpose whitespace splitting defaults to the `White_Space` property from the Unicode version pinned by the compatibility profile. Explicit ASCII splitting remains available. The independent ASCII `wc` control uses HT, LF, FF, CR and SPACE. It treats VT (U+000B) as payload. The [POSIX-locale `space` class](https://man.archlinux.org/man/isspace.3.en) includes VT. The fixture counts 2 ASCII and 3 POSIX tokens on the same input that Unicode splits into 5. The compatibility version and public names and signatures remain open. See the [Glia text contract](../../../doc/glia/README.md#whitespace-splitting) and [versioned Unicode property data](https://www.unicode.org/Public/17.0.0/ucd/PropList.txt).

## Decisions for approval

| Decision | Recommendation and evidence |
|---|---|
| Record boundaries and output | Treat LF and CRLF as delimiters. Keep a bare CR as payload. Emit empty records at delimiters and one final nonempty record at clean EOF. Empty input and a terminal delimiter add no extra record. Preserve original byte spans and terminators for byte-preserving output. Normalize to LF only when the caller requests it. With LF alone, `é\r\n` yields payload `é\r`. Dropping an unterminated record would omit `x\r` at EOF. Reconsider LF-only handling if a selected consumer needs CR as payload before LF. |
| Record limits and failure | Set an explicit payload byte limit that excludes the delimiter. Fail at the first scalar that would exceed the limit. Keep completed records visible and latch the failure without draining to the next delimiter. A split CRLF can follow a full payload. Bare CR counts toward the limit once classified. A source or decoding failure ends the partial record without emitting it. Preserve its typed cause, including while CR is pending. Select the numeric limit during integration. Reconsider fail-fast if a selected consumer requires recovery at the next delimiter. |
| Stop and cancellation | Keep prefetched bytes, partial payload and pending CR with the shared view across early stop and a cooperative pause at confirmed progress. The fixture pauses between scalar steps. Cancellation during a suspended read and raw reads interleaved with a record view require separate decisions. |
| Diagnostic positions | Approve the fixture's byte positions before exposing a diagnostic contract. A sequence-start offset locates the malformed scalar. An additional offending-byte offset would help if a parser needs to identify the invalid continuation. |

Record policies, numeric limits and recovery semantics remain provisional. The fixtures compare LF-only handling and dropping final records with the proposed behavior.
