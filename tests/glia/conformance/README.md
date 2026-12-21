# Glia source conformance corpus

[cases.json](cases.json) pairs editable ML source with observable results. The
[language specification](../../../doc/glia/README.md) governs these expectations.
Record parsing, checking and execution separately for each supported profile. Banjul executed a separate
S-expression frontend, WAT and Rust bindings. Its source, transcripts, tests and
replay results have [separate provenance](../../../doc/glia/evidence/README.md).

## Profiles and notation

- `m1/` covers the first command profile of #865/#866. It includes native
  checking and Cell-level command outcomes.
- `later/` covers behavior beyond that profile. #870 owns general closures,
  recursive values and checked failures. #871 owns shell sessions. #873 owns
  handlers and RPC. #698 tracks shared maps. Checked arithmetic cases apply as
  soon as an implementation supports the corresponding operations.
- A target profile limits required features. A valid program beyond the target
  may need an unsupported-feature diagnostic. A source rejection case describes
  a language error in a supported feature.

The outcomes express requirements. M1 sources use the ratified first-profile
grammar. Later fixtures retain historical notation. For example, the bars in
`later/seat.glia` introduce constructors or match arms. Never convert them
mechanically to pipelines. Use the [target surface](../../../doc/glia/language-design.md#ratified-surface)
when migrating a feature, preserving the observable outcomes and updating
source spans with the parser tests. Handler spelling is still provisional. The frontend contract defines grouped parameters, `!pure` after the
final parameter, staged left-to-right evaluation and atomic phrase checking.
[Frontend contract](../../../doc/glia/frontend-contract.md)

## Reading and running a case

Interpret each source in a fresh environment with only the fixture declarations
and grants that its case needs. Compile each command source once. Each entry in
`runs` spawns a new Cell from the **same bytes** under an independent test grant.
Only after spawn does the harness supply the listed input and close stdin. Check
stdout byte for byte and compare the numeric command exit status. The strings in
`stdin` and `stdout` encode UTF-8 with no implicit newline. Source operations
account for all program output. A normal unit return from `main ()` completes
the command successfully. The `unit-main` case expects empty stdout and exit 0.
No part of the corpus requires dumping compiler IR, comparing component bytes
across compilers, or inspecting heap layout.

| Field | Oracle |
|---|---|
| `judgments` | Check the named definition’s type or effect property. Compare schemes modulo variable renaming. In `A -> B !e`, `e` denotes the effects of invocation. |
| `reject` | Require a source-checking failure, a nonzero compiler status, and no executable output. The diagnostic must explain `reason` and point to the relevant source with a span. `span_near` quotes the neighborhood of the error. More precise token ranges and related declaration/call spans are valid. Wording, numbers and presentation are implementation-dependent. |
| `calls` | Bind the source definitions and call them with the specified arguments. Compare the returned source value and, where specified, the ordered fixture events. Each independent call starts fresh. |
| `scenarios` | Use `given` to provision test values, capabilities and gates. Run `steps` in order and check each item in `expect`. A gate records whether a dependent request arrives while the first reply is withheld. No timeout duration, frame layout or transport question ID forms part of the oracle. |
| `control` | Enforce the semantic constraint. The example observations illustrate ways to enforce the constraint. The positive clock handler case separately requires a legal resume to return 7. |
| `shell` | Submit each numbered source line as one interactive phrase in order, keeping the same session unless specified. Verify the observed value, handle identity, diagnostic or cumulative spawn count. Each session starts with its own bindings. A rejected phrase returns a diagnostic to the shell. |

A source rejection stops before execution. An evaluator, a future seed compiler,
and a self-hosted compiler can use the same source and observations for their
supported profiles. The first command also requires a real Cell run. A successful
metadata check does not establish language conformance.

## Fixture operations and values

`m1/echo-byte.glia` uses the ratified byte prelude. Its three spawns distinguish
byte 0, byte 255 and EOF. [First command contract](../../../doc/glia/command-contract.md)

The names below denote deterministic fixture operations or ordinary library
functions. Their spellings and representations apply to the corresponding cases.

- `IO::read_digit ()` consumes one ASCII decimal digit from stdin and returns
  its numeric i32 value. The corpus supplies only valid digits where the program
  reads. `IO::write_i32 n` writes the signed decimal representation with no
  whitespace and returns unit. `input` and `output` describe those effects.
- `(x, y)`, `Pair::first` and `Pair::second` construct and project a homogeneous
  pair in these examples. The user-defined helper invokes its callback twice.
  Explicit `let` bindings order the callback calls in the map cases.
  `m1/operand-order.glia` checks left-to-right staged application directly.
- `Arithmetic::checked_add` and `Arithmetic::divide` are ordinary library
  functions exposing the appropriate typed failures. `Ok` and `Err` observe
  the two arms of a `Result`. `Overflow` and `ZeroDivisor` denote distinct
  failure alternatives. Dividing the minimum i32 by −1 wraps to the minimum i32.
  The `divide` fixture therefore returns `Ok (-2147483648)` for that case.
- `Clock::now` is a declared operation whose outer fixture logs one call and
  returns 11. A scoped handler can supply 7 without consulting that fixture.
  `resume k v` denotes resuming the continuation with `v`.
- `State::get` and `State::put` read and write the fixture’s private mutable
  state. Each operation has the state effect and completes without suspension.
  The `state-after-failure` case reads the value written before `attempt`
  caught the failure.
- `local` is a resident map with the single entry 2 ↦ 7. `available` refers to
  the same shared contents with read authority. `unavailable` refers to shared
  contents for which the fixture cannot supply the block needed for key 2.
  `Some`, `None` and `Unavailable` distinguish presence, proven absence and
  resolution failure. `Ok local` compares resident contents and pure lookup.
- `Directory::open_file` and `File::size` are ordinary binding functions that
  send on a granted directory and its promised file. The harness sets the
  failure alternative for a rejected open. `await` can suspend and expose
  failure. The order fixture binds the gate argument of `record` to the test
  gate. Calling `Gate::wait gate` supplies a pending unit answer until the harness
  releases it. The receiver exposes `record n` on the tested reference.
  The seat service receives its private state and payment capability
  from its fixture. Two successive sends on one direct ordered reference obey
  transport delivery order. The application can complete them out of order.
- Shell bindings `spawn` and `wait` wrap declared process operations. In the
  `shell` case the only execution grant is `worker`, which exits with status 7.
  In `denied-spawn`, `worker` names a fixture handle whose authority has
  expired before the session starts. The fixture denies its spawn request. A process
  identity check compares references to the same observed process across phrases.

Run the dependency-free inventory check from the repository root:

```sh
python3 tests/glia/conformance/validate.py
```

The check verifies fixture coverage, manifest shape, diagnostic source anchors
and shell phrase references. The command has no compiler or runtime dependency.
