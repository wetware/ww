# Language and shell reference

This preview covers the forms used in the introductory examples.

## Expressions

| Form | Meaning |
| --- | --- |
| `let n = 4` | Bind the result of evaluating the expression once. |
| `let double n = n * 2` | Define a function with one parameter. |
| `double 6` | Apply the function to 6. |
| `let n = 4 in double n` | Bind a local name for the following expression. |
| `func n -> n + 1` | Construct an anonymous function. |
| `let double n !pure = n * 2` | Require an empty residual effect set. |

## Sessions and commands

The planned `ww shell` keeps bindings between phrases. A rejected check leaves earlier bindings intact. The website’s simulation accepts only its guided examples.

A command has an entry point called `main`. This minimal source returns unit and produces no output.

```
let main () = ()
```

The planned installed workflow for a file called `hello.glia` is shown below. These are development targets. The current public installer may lack this toolchain.

```
ww compile hello.glia -o hello.wasm
ww run hello.wasm
```

Running the resulting component requires separate permission. See the [API preview](/docs/reference/api/) and the [frontend contract](https://github.com/wetware/ww/blob/glia/first-command/doc/glia/frontend-contract.md).
