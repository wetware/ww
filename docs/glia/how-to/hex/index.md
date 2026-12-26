# Print bytes as hex

**Library sketch.** Use this when the input might include zero bytes or invalid text. Each input byte becomes two hexadecimal digits. Keep the stream binary all the way through.

Save as **hex.glia**.

```
let encode input output =
  input
  | IO::chunks
  | Stream::map Hex::encode
  | IO::write_all output

let main () = encode stdin stdout
```

```sh
printf '\000\017\377' | ww run hex.glia
```

The three bytes are 0, 15 and 255. Expect six digits, `000fff` with lowercase letters or `000FFF` with uppercase. Check the length independently.

```sh
printf '\000\017\377' | ww run hex.glia | wc -c
```

Expect **6**. An empty stream produces no digits. The leading zero in `0f` matters. Dropping it would make the boundary between successive bytes ambiguous.

The encoder can handle each chunk independently. Try feeding the same file through producers with different buffer sizes. Its encoded bytes must stay the same. [Why chunk boundaries matter](/docs/explanation/streams/#where-does-a-line-end) explains why the same trick fails for text.
