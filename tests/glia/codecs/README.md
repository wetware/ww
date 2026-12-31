# Codec reference models and module qualification

This directory holds independent reference models, golden vectors, and
ordinary Glia module fixtures for the ratified R3 codecs: `Hex`, `Base64`,
`BigEndian`, `LittleEndian`, and `Varint`.

The public standard-library modules are not yet packaged. The sources under
`source/` are qualification fixtures. The scalar and algorithm tests link them
as ordinary in-memory modules through the emission harness; only the ignored
installed test compiles `Hex` from the effective FHS library. The fixtures do
not freeze public names or authoritatively represent the final `Bytes`,
`String`, or `Buffer` interfaces owned by Monrovia, Minsk, and Djibouti.
`Hex.glia` and `Base64.glia` also carry complete encode/decode algorithm
fixtures over byte lists, executed by `algorithms.rs`.

## Reference models

| Directory | Independent references | Vectors |
|---|---|---|
| `text/` | Python standard library `hex`, `base64`, and `binascii`, plus a strict offset-tracking model | Hex, Base64, malformed symbols, padding, unused bits, and single-byte mutations |
| `binary/` | Rust `unsigned-varint` 0.8.0 and Go `encoding/binary` | u32/u64/i32/i64 strict varints, fixed-width integers and IEEE floats, malformed encodings, and overwrite bounds |

Run the checks from the repository root:

```sh
python3 tests/glia/codecs/text/test_text.py
go run tests/glia/codecs/binary/check.go < tests/glia/codecs/binary/vectors.tsv
cargo test --locked -p ww --test glia_stage \
  core_commands::emission::echo::codecs -- --nocapture
cargo test --locked -p ww --test glia_stage \
  core_commands::emission::echo::algorithms -- --nocapture
```

## Executed algorithm fixtures

`Hex.glia` and `Base64.glia` implement complete encode and decode algorithms
over `list<i32>` byte values. The tests compile ordinary imported modules,
read arbitrary input through `IO::read_byte`, execute both planners, and
compare lower/upper Hex and all four Base64 configurations against the
independent models. The four immutable Base64 configurations are exported
constructors (`Base64::Standard`, `RawStandard`, `Url`, `RawUrl`); no
top-level encoding values are emitted that would allocate in scalar commands.
Decode cases cover empty input, every single byte, deterministic randomized
payloads up to 4 KiB, mixed alphabets, whitespace, padding, noncanonical
trailing bits, exact offsets, and malformed input beyond 256 and 4,096 valid
bytes across a refill boundary. Write-failure propagation is checked
separately.

These fixtures return lists, so their WasmGC list construction allocates.
They are not the production `Bytes`/`Buffer` output path and are not packaged
in the FHS inventory. The tests report generated core module bytes for the
complete test command, including the module and its read/emit wrappers, and
whole-command fuel for the payload corpus plus the listed malformed cases.
The exhaustive byte and mutation checks run separately and are not included
in that fuel sum. Encoder and decoder tests also report the largest payload
or input and its whole-command fuel. These figures include wrappers and list
allocation; they are not isolated codec cost.

The Glia probe tests execute both planners, compare generated core WAT,
check that the scalar helpers allocate no heap values, verify each byte value
or representative input, and exercise input EOF and write-failure propagation.
The installed command test is ignored by default. It needs
`target/glia/source-policy.wasm` and `target/owner-policy.wasm` built from the
same revision, an isolated Kubo on `PATH`, `WW_TEST_REQUIRE_KUBO=1`, and a
Host built with `WW_GLIA_SOURCE_POLICY_SHA256` matching the source policy
digest. Leave `WW_GLIA_PROGRAM_CID` unset. See
`tests/glia/development-package.md` for the build-pin recipe.

```sh
WW_TEST_REQUIRE_KUBO=1 cargo test --locked -p ww --test cli_image_update \
  installed_hex_byte_without_source_modules -- --ignored --nocapture
```

## Intentional strictness differences

The `Hex` and `Base64` models reject whitespace, implicit prefixes, mixed
alphabets, noncanonical unused bits, and extra or missing padding. Python's
ordinary decoder accepts some of these, so the probe compares against a
canonical re-encoding and an explicit offset-tracking model instead.

Go's `encoding/binary` accepts redundant varint groups, decodes only 64-bit
varints, and reports a continuation at the width limit as incomplete input.
The generator emits the strict result and the Go checker verifies those
differences explicitly. The Rust `unsigned-varint` crate discards excess
terminal payload bits, so the generator checks the consumed terminal group
before emitting an `Overflow` result.
