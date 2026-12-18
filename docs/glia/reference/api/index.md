# API reference

Selected operations from the [first-command contract](https://github.com/wetware/ww/blob/glia/first-command/doc/glia/command-contract.md). These are design contracts. The browser simulation does not implement the command APIs.

## Byte::of_i32

`i32 → Option Byte` · Pure

Convert an integer to a byte. `Byte::of_i32 255` succeeds. Values outside 0 through 255 return `None`. No grant is required.

## Byte::to_i32

`Byte → i32` · Pure

`Byte::to_i32 b` returns the unsigned value of byte `b`. No grant is required.

## IO::read_byte

`unit → Option Byte` · Input, possible suspension and read failure

`perform IO::read_byte ()` consumes one byte from the command’s standard input. A zero byte is data. Clean end of input returns `None` on this and subsequent reads. A stream failure raises `ReadError`.

## IO::write_byte

`Byte → unit` · Output, possible suspension and write failure

`perform IO::write_byte b` writes one byte to the command’s standard output. The operation can fail with `WriteError`. Access to command streams carries no permission to start processes or contact peers.

## Shell example worker

The [shell exercise](/#shell) supplies a simulated worker when you choose **Start a worker**.

```
let job = spawn worker
wait job
```

The binding refers to one process. Waiting observes its exit status of 7. These names belong to the example environment. A real session needs a grant to launch the worker. Without it, the session cannot start that process.
