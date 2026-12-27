# Save a shell function

You want to print the letter A from its ASCII code, 65. Start with the installed shell.

```sh
ww glia shell
```

Define a function, then submit each call separately.

```
let letter n = Byte::of_i32 n
```

```
letter 65
```

Expect `Some 65`. Try `letter 321`. The conversion returns `None` because 321 won’t fit in one byte.

Save the definition in **hello.glia**. Give the command an entry point that writes a byte when the conversion succeeds.

```glia example=204 mode=f scenario=normal input=
let letter n = Byte::of_i32 n
let emit b = perform IO::write_byte b
let main () = Option::fold () emit (letter 65)
```

*Expected value () · Output 41*

Back at your regular terminal, run the file.

```sh
ww run hello.glia
```

You should see **A**. Your next prompt may appear on the same line. The command wrote one byte and no newline. The notebook shows that same byte in hexadecimal as `41`.

Change 65 to 66, save and rerun. If you still see A, check which file you saved and which path you passed to `ww run`. A copy you compiled earlier stays unchanged.
