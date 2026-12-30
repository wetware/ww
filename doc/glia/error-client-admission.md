# ErrorClient admission convention (`glia.source`)

The installed compiler uses this convention for `glia.source` and
`glia.wat` (#868). This is **not** a general Wetware convention. Do not apply it to
other capabilities without separate architectural review. It adds no Cap'n
Proto interface or schema field, status capability, diagnostic registry or
additional RPC round trip.

## Semantics

The Host offers constrained Executors. The active policy selects session
exports. The following cases apply to `glia.source` and its WAT counterpart.

- Unauthorized or absent grant: the session exports no `glia.source` capability.
  The client reports the exact generic denial
  `session lacks installed source grant`. A policy that omits the grant
  takes this path. Current issuers reserve `policy_not_configured`.
- For a missing signed role, the issuer offers a permanently broken
  `executor::Client` carrying a bounded disclosure-safe diagnostic. The
  implementation reuses the pinned fork's public
  `capnp_rpc::new_future_client::<executor::Client>` with a ready-failed
  future; no private RPC machinery is duplicated.
- When all roles are present, the Host defers reads until first use.
  A missing or substituted effective file fails the call. The Host does
  not infer a missing signed role from an acquisition failure.

The broken capability preserves its error across remote invocation,
pipelining, delegation and repeated calls. Two hazards matter to future
consumers:

- `when_resolved()` can resolve successfully for a broken reference; it is not
  an availability check.
- `authority::get_extra` succeeds for a broken entry; capability presence is
  not usability. Every method call fails closed.

A broken-capability exception is indistinguishable from an identical exception
returned by a live server. The client must never use error text to infer
process lifecycle, authorization or dispatch state.

## Dispatch accounting and user-facing lifecycle wording

- The client invokes `spawn` directly. There is no preflight RPC on the
  successful compilation path.
- When no spawn request was issued (absent capability, invalid input,
  pre-send cancellation), internal cleanup remains `NotDispatched` and the
  user-facing failure retains:
  `compilation failed before driver (exit unknown, cleanup NotDispatched): <reason>`.
  The client knows no spawn was requested.
- When a spawn request was issued but no `Process` reply was obtained
  (broken capability, RPC rejection, transport loss or interruption before
  reply), internal state is `stage = UNCONFIRMED_DRIVER`, `exit = None`,
  `cleanup = Unconfirmed`. The client does not claim the driver never started.
  User-facing output uses plain language and an uncertainty warning instead of
  raw internal state names:
  - Failed issuer prose: `Error: <sanitized diagnostic>` followed by
    `Warning: The compiler process may still be running; cleanup could not be confirmed.`
  - Transport loss: `Error: Lost connection while starting the compiler.`
    followed by the same warning.
  - Overloaded / unimplemented / unexpected local RPC class: fixed plain
    phrases (`The compiler is busy.`, `The installed compiler does not support
    source compilation.`, `An unexpected error occurred while starting the
    compiler.`) followed by the same warning.
- The fixed uncertainty warning is selected solely from internal dispatch
  state: it applies to any failed operation with `cleanup Unconfirmed`,
  including post-`Process` interruptions or cleanup-observation failures where
  a process was obtained but termination or cleanup could not be confirmed.
- Pre-send failures (for example absent grant, invalid input or pre-send
  cancellation) keep `NotDispatched` and emit no uncertainty warning. A
  successful compilation emits no uncertainty warning and still requires
  `cleanup Confirmed` and exit 0.
- Once a `Process` is obtained, internal stage is `driver`. Successful
  compilation still requires `cleanup Confirmed` and exit 0; confirmed failure
  retains its exit code and diagnostics.
- Internal lifecycle states (`NotDispatched`, `Unconfirmed`, `Confirmed`,
  stage and exit) remain available to diagnostics and regression tests; they
  are not inferred from exception prose. Transport/call-guard classes are
  structured exceptions; Failed prose is opaque presentation text.
- Invoking an ErrorClient creates no compiler process (verified by installed
  Host metrics for successful Cell instantiations and accepted spawn
  admissions remaining unchanged).
- Cancellation, destination preservation, artifact integrity and independent
  execution authorization are unchanged.

Representative rendered failures:

```text
Error: session lacks installed source grant: the installed generation lacks bin/glia/assembler.wasm
Warning: The compiler process may still be running; cleanup could not be confirmed.
```

```text
Error: Lost connection while starting the compiler.
Warning: The compiler process may still be running; cleanup could not be confirmed.
```

```text
Error: compilation failed before driver (exit unknown, cleanup NotDispatched): session lacks installed source grant
```

```text
Error: source compilation interrupted or transfer failed
Warning: The compiler process may still be running; cleanup could not be confirmed.
```

## Presentation filtering

The issuer authors bounded disclosure-safe prose: the generic denial, or for
an allowlisted missing compiler role `session lacks installed source grant:
the installed generation lacks
<bin/glia/driver.wasm|bin/glia/frontend.wasm|bin/glia/assembler.wasm>`;
reserved policy wording exists if an issuer later produces it.
`AdmissionCause`, `ToolRole` and `message(cause)` are issuer-side authoring
primitives.

The client does **not** semantically recognize or reconstruct an admission
cause from exception strings. For a `Failed` exception it strips only the
fixed `remote exception: ` RPC wrapper and treats the remaining prose as
opaque display text. Before display the prose is sanitized and bounded:

- Controls, newlines, carriage returns, tabs, NUL, U+2028/U+2029, bidi controls
  and BOM escape as ASCII (`\n`, `\r`, `\t`, `\0`, `\u{...}`) using the
  neutral shared `glia-geometry` escaping primitives; printable Unicode is
  preserved. No compiler diagnostic renderer dependency is introduced.
- Output is one line capped at 1 KiB (1024 bytes) including at most one
  ` [truncated]` marker, truncated on a complete UTF-8 grapheme and
  whole-escape boundary. Input inspection is independently bounded to a 4 KiB
  UTF-8 prefix without trimming or scanning the full input; a trailing cluster
  cut by that inspection window is omitted rather than emitted partially, and
  output allocation is bounded. An existing ` [truncated]` in retained prose
  is not duplicated.
- Absent, empty, whitespace-only or otherwise undisplayable prose falls back
  to the exact generic denial. Malformed or arbitrary prose is shown only as
  sanitized opaque display text; it is never authoritative admission, dispatch
  or lifecycle evidence. Invalid UTF-8 on the wire is converted by the pinned
  RPC layer to its ASCII `<malformed utf-8 in error reason>` placeholder before
  sanitization.

Structured call-guard failures (`PermissionDenied`, `TargetRevoked`,
`StaleEpoch`) map to fixed sentences without interpolation:
`Source access was denied.`, `The source grant was revoked.`,
`The source session was retired.` Structured RPC classes (`Overloaded`,
`Disconnected`, `Unimplemented`) map to their fixed safe phrases listed above.
They remain distinct from admission causes and compiler `Observation` classes.

## Limitations

- No structured cause, telemetry, generation identity or admission record is
  carried; `policy_not_configured` has no current issuer.
- Broken and live-server failures with the same exception are indistinguishable.
  Failed prose is untrusted display text: the client can sanitize and bound it,
  but cannot validate its meaning or turn it into a structured cause or
  telemetry. Disclosure discipline remains the issuer's responsibility.
- Transport loss and epoch retirement mask the issuer diagnostic (safe
  transport/session-retirement phrases); both retain `Unconfirmed` when no
  process was confirmed.
- The client cannot prove `NotDispatched` after issuing a spawn request; there
  is no fallback authority or retried start.
- ErrorClients are suitable only for narrow binary-authorized capabilities
  where a closed bounded diagnostic and conservative `Unconfirmed` lifecycle
  are acceptable. Where structured causes, exact pre-dispatch accounting,
  multiple role items, telemetry or rich remediation are required, a typed
  diagnostic/status carrier remains preferable.
- This convention is not generalized across Wetware; any other capability
  needs separate architectural review and its own accounting/authorization
  analysis.

Verification lives in `src/cli/glia_cmd/compile/admission.rs`,
`src/cli/glia_cmd/compile/tests.rs`,
`src/cli/glia_cmd/dispatch/tests.rs` and `tests/glia/installed_cli.rs`.
