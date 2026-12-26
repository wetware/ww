# Shell

The installed shell keeps your definitions between submissions. The [guided browser shell](/play/) understands only its built-in exercises. In the course and reference, each notebook Run starts fresh.

## Start a session

From a terminal connected to your Wetware Host, run the following command. The installed shim also accepts `glia shell`.

```sh
ww glia shell
```

Enter these three submissions in order. The first two define names. The last produces **42**.

```
let x = 21
```

```
let double n = n * 2
```

```
double x
```

Now enter `double ()`. The argument is unit where an integer is required. After dismissing or correcting the rejected draft, `double x` still gives 42. Both earlier definitions are available.

Use `ww glia shell` in your regular terminal. Type `double x` at the Glia prompt. To [run a saved file](/docs/reference/commands/#run-a-local-source-file), return to your regular terminal.

## Phrases

**Installed shell.** Submit one expression or a group of one or more declarations. The shell checks the entire draft before evaluating anything. Defining `main` leaves it ready to call. It doesn’t run it.

Enter submits a complete single line. An unfinished line opens a multiline draft. Use Newline to keep writing after a complete line. Pasting or recalling history also opens an editable draft in clients that can detect it. In multiline mode, Enter adds a line. Use Submit to send the whole draft. No terminator is needed. Invalid input stays editable.

**Guided exercise.** The smaller teaching shell accepts one definition or one expression at a time. Enter these separately in the guided shell.

```glia
let storage size = size * 3
```

```glia
storage 64
```

The second phrase produces 192. Another call such as `storage 20` reuses the function. A successful value binding stores the result of its initializer once.

## A draft is one submission

| Action | Consequence |
| --- | --- |
| Enter on a complete single line | Submit the line. |
| Enter on an incomplete expression | Keep editing on another line. |
| Newline on a complete line | Continue editing instead of submitting. |
| Enter in a multiline draft | Insert a line break. |
| Submit | Check the complete draft as a unit. |
| Cancel while editing | Discard the draft. Earlier bindings remain. |

On terminals where a paste cannot be reliably distinguished from typing, use explicit submission from the outset. The names above describe editing actions. Key bindings depend on the terminal client.

A signature needs its definition in the same submission. A definition pasted with a second, invalid definition is part of the same draft. The shell checks both before running either.

## Failed checks

The [session contract](https://github.com/wetware/ww/blob/42e467f78d06cb6e6bc2bc6e24229bbd633fd81b/doc/glia/frontend-contract.md#interactive-submission) checks each submission against tentative bindings and type constraints. A rejected check runs no effects and leaves earlier bindings and constraints intact. Try `storag 20`, then `storage 20` in the guided exercise.

A failure after execution begins is different. Output already sent cannot be recalled. The full policy for retaining type refinements after a runtime failure is still under review.

## Bind once or repeat

A binding saves the result of its initializer. A function saves work for a later call. In a session with a supplied input stream, compare these two definitions.

```
let first = perform IO::read_byte ()
let next () = perform IO::read_byte ()
```

The first line reads one byte at submission time. The second defines a function without reading. If you have no input stream to experiment with, [run the notebook version](/docs/reference/functions/#a-value-or-a-function) with three bytes.

## Branch from an older value

**Library sketch.** Make a baseline and two alternatives in the same session.

```
let base = {"copies": 2}
let laptop = base | Map::insert "copies" 1
let server = base | Map::insert "copies" 3
```

```
let copies settings = Map::get "copies" settings
```

```
(copies base, (copies laptop, copies server))
```

Expected `(Some 2, (Some 1, Some 3))`. Either alternative can become the starting point for another experiment. [Persistent collections](/docs/explanation/versions/#why-keep-the-old-version) explain what these values share.

## Worker example

Choose **Start a worker** in the guided exercise. Enter the two phrases in order.

```glia
let job = spawn worker
```

```glia
wait job
```

| Example name | Role |
| --- | --- |
| `worker` | A supplied grant to launch the example worker. |
| `spawn` | Starts one process using that grant and returns a handle. |
| `wait` | Observes the process through the handle. The fixture exits with status 7. |

A second `wait job` refers to the same process. Calling `spawn worker` again starts another. Without an execution grant, launch must fail and no new process may start. If the name itself is missing, name resolution fails earlier. The guided exercise supplies the grant and does not model revocation.

## Lifetime

Separate sessions own separate bindings and handles. Closing a session releases its owned handles through Wetware’s ordinary capability lifecycle. Releasing a handle alone gives no general guarantee about when a process exits. See the [shell delivery contract](https://github.com/wetware/ww/issues/871).

## Move a definition into a file

A file starts from its own declarations, imports and prelude. If you copy `double x` into a file, neither name comes along automatically. Copy the definitions you depend on and supply a `main ()` returning unit.

Values such as a running worker’s handle belong to the session. A saved program must obtain the appropriate grant when it starts. Writing the name of the handle into a source file does not transfer it.

See [Save a shell function](/docs/how-to/shell-function/) for a complete command with visible output.
