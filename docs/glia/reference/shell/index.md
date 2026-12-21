# Shell

The planned installed shell starts with `ww glia shell` (or `glia shell` through the installed shim). A session keeps bindings between phrases. In the [browser exercise](/play/), only the guided examples work. In the reference and course, each notebook Run starts fresh. See [the collections walkthrough](/docs/tutorials/files/#12-follow-the-list) for a session that keeps earlier versions of a map.

## Phrases

A phrase is one definition or one expression. Enter these separately in the guided shell.

```glia
let storage size = size * 3
```

```glia
storage 64
```

The second phrase produces 192. Another call such as `storage 20` reuses the function. A successful value binding stores the result of its initializer once.

## Failed checks

The [session contract](https://github.com/wetware/ww/blob/33d1a53b1ecb802beb169889649909d212e764df/doc/glia/frontend-contract.md) checks each phrase against tentative bindings and type constraints. A rejected check runs no effects and leaves earlier bindings and constraints intact. Try `storag 20`, then `storage 20` in the guided exercise.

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
