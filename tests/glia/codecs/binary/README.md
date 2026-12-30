# Binary codec reference vectors

Replay the committed golden vectors with Go 1.23 or later:

```sh
go run tests/glia/codecs/binary/check.go < tests/glia/codecs/binary/vectors.tsv
```

Regenerate them with the separately pinned Rust reference crate:

```sh
cargo run --locked --offline --manifest-path tests/glia/codecs/binary/Cargo.toml \
  --target-dir .context/tmp/binary/target > tests/glia/codecs/binary/vectors.tsv
```

Each tab-separated row contains the codec, numeric type, expected result
and hexadecimal input. The final field is `-` for empty input and otherwise
hexadecimal. A successful result gives the value's raw bits in hexadecimal. Interpret signed integers
as two's complement and floats as IEEE 754. For example, `Varint i32 ffffffff 01`
encodes −1 with ZigZag. The other results name strict decoding failures.

The Rust generator uses `unsigned-varint` 0.8.0 with a check for excess bits
in the terminal group. The crate alone discards these bits. It emits explicit
boundaries, signed minima and maxima, signed zeros, subnormals, infinities,
NaN payloads, every terminal varint byte at both widths, and deterministic
SplitMix64 randomized values. The committed golden vector file makes the Go
replay independent of rebuilding the Rust generator.

Go's `encoding/binary` accepts redundant groups, decodes only 64-bit varints
and reports incomplete input for a final continuation at the width limit.
The checker verifies these differences explicitly. For valid inputs it checks
appended bytes, the decoded prefix, the remaining bytes and a bounds-checked
overwrite model. Fixed-width comparisons retain signed zeros and NaN payloads.

These checks exercise reference implementations. They do not execute Glia
or the production Buffer.
