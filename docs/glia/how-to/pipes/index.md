# Run a command in a pipe

Save the following as **first.glia**. It copies at most one byte from standard input to standard output.

```glia example=205 mode=f scenario=normal input=00ff
let emit b = perform IO::write_byte b
let main () =
  Option::fold () emit (perform IO::read_byte ())
```

*Expected value () · Input 00 ff · Output 00*

Use `od` to see the output, including bytes that your terminal can’t display.

```sh
printf '\000\377' | ww run first.glia | od -An -tx1
```

Expect a single `00`. Try empty input.

```sh
printf '' | ww run first.glia | wc -c
```

Expect zero bytes. In the first test you read a byte whose value was zero. In the second, there was no byte to read.

To use a file, redirect it into the command.

```sh
ww run first.glia < input.bin > first.bin
```

The shell opens the files. The program needs only its two streams. Keep diagnostics on standard error so another command can consume the output without stripping messages.
