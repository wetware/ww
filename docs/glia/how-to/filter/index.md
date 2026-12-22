# Filter a log

**Library sketch.** Print lines containing the lowercase substring `error`. Preserve the order and keep repeated lines.

Save as **errors.glia**.

```
let errors input =
  input
  | Text::lines
  | Stream::filter (String::contains "error")

let main () =
  errors stdin | IO::write_lines stdout
```

```sh
printf 'ready\nerror 7\nError 9\nerror 7\n' | ww run errors.glia
```

Expected output

```
error 7
error 7
```

This is a substring search. It also matches `errors` and `no error`. If your log has a severity field, parse the field before comparing it.

Use a text reader for UTF-8 logs. A decoding failure can arrive after earlier lines have reached the next command. Use the [hex encoder](/docs/how-to/hex/) to inspect an unfamiliar binary file first.
