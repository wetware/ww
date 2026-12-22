# Shell

The planned installed shell starts with `ww glia shell` (or `glia shell` through the installed shim). A session keeps bindings between phrases. In the [browser exercise](/play/), only the guided examples work. In the reference and course, each notebook Run starts fresh. See [the collections walkthrough](/docs/tutorials/files/#12-follow-the-list) for a session that keeps earlier versions of a map.

## Phrases

**Installed shell · R3 design.** Submit one expression or a group of one or more declarations. The shell checks the entire draft before evaluating anything. Defining `main` leaves it ready to call. It doesn’t run it.

Enter submits a complete single line. An unfinished line opens a multiline draft. Use Newline to keep writing after a complete line. Pasting or recalling history also opens an editable draft in clients that can detect it. In multiline mode, Enter adds a line. Use Submit to send the whole draft. No terminator is needed. Invalid input stays editable.

**Guided exercise.** The smaller teaching shell accepts one definition or one expression at a time. Enter these separately in the guided shell.

```glia
let storage size = size * 3
```

```glia
storage 64
```

The second phrase produces 192. Another call such as `storage 20` reuses the function. A successful value binding stores the result of its initializer once.

## Failed checks

The [session contract](https://github.com/wetware/ww/blob/a1af11acad91a9c7474d88d46d9d952f6a84c961/doc/glia/frontend-contract.md#interactive-submission) checks each submission against tentative bindings and type constraints. A rejected check runs no effects and leaves earlier bindings and constraints intact. Try `storag 20`, then `storage 20` in the guided exercise.

A failure after execution begins is different. Output already sent cannot be recalled. The full policy for retaining type refinements after a runtime failure is still under review.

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
