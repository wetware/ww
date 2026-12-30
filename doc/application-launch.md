# Provisioned application launch

Stock `ww run` resolves UnixFS executable operands. Provisioned launch is the
planned extension for Cells that need operator-provisioned authority.
The [remote Executor fixture](../tests/fixtures/remote-executor/README.md#package-bound-supervisor-provisioning)
exercises package admission and capability delegation under test PID0.

## Operand resolution in stock `ww run`

`main.wasm` is the directory entry-point convention. The CLI selects it when
the operand resolves to a UnixFS directory. An explicit `main.wasm` file
uses ordinary file resolution. Both forms use the same execution and
authorization checks as any other executable file.

When `app` is a directory, `/ipfs/CID/app` and `/ipfs/CID/app/main.wasm` both
retain `CID` as the immutable root and `app/main.wasm` as the relative
executable path. They pass identical guest arguments, including `argv[0]`.
See [`ww run`](cli.md#ww-run) for argument forwarding.

## Planned provisioned launch request and admission

For R3, the CLI verifies the Host identity derived from `~/.ww/identity` and
authenticates to its user Terminal. The active policy decides whether the
principal receives an application-level `ApplicationLauncher` capability.
PID0 is the initial trusted provisioner. It binds that capability to the
authenticated session and deployment generation. The launcher checks package
and entry point constraints on each request. See
[unified admission](https://github.com/wetware/ww/issues/1152).

```capnp
interface ApplicationLauncher {
  launch @0 (
    rootCid :Text,
    entry :Text,
    args :List(Text)
  ) -> (process :Process);
}
```

The CLI sends the immutable UnixFS package root CID, a relative executable
path within that package and the application argument vector. Equivalent
source spellings yield the same package and entry point and the same guest
arguments. The session binds the request to the policy-resolved UserId and
current epoch. The CLI supplies no recipient assertion or child `Membrane`.

The provisioner selects an operator binding for that UserId,
canonical package root CID and entry point before spawning. It verifies the UnixFS path and reads the
selected executable from that root. The root CID identifies the package tree.
The UnixFS file CID identifies the executable file object within that tree.
`Executor.executableCid()` identifies the exact Wasm bytes as a binary CIDv1/raw/BLAKE3-256
value. Two packages can share both executable identities. The package root
must still match the binding.

## Operator bindings and child authority

The operator configures bindings through trusted Host provisioning. Each
binding selects capabilities the provisioner holds or constructs for the
application. Public package content stays separate from operator policy
and credentials. Paths, manifests, flags and application declarations can
identify a request. Only the capability references the provisioner grants
confer authority.

The provisioner constructs the supervisor's `Membrane`, passes it directly to
`Executor.spawn`, and supplies the verified package location as configuration
for WASI reads. The supervisor receives the granted capabilities through
`Membrane.graft()`. The CLI never receives the supervisor's `Membrane`.
`Executor.spawn` retains its existing caller-supplied `Membrane` contract.

Prefer pre-bound sibling `Executor` capabilities when the operator knows
the component set. Each `Executor` permits spawns of one loaded component.
Grant `Runtime` explicitly when the supervisor needs to select and load
components itself. `Runtime.load` checks the final executable identity against
the grant. Locator inputs require separate acquisition permission. The supervisor can delegate a bound `Executor` without
delegating `Runtime`. Package-bound admission does not confine filesystem
access. The existing filesystem policy governs reads of available known CIDs.

## Authority returned to the CLI

The CLI retains the owning `Process` through I/O and exit observation. The
launch profile permits `Process.stdin()`, `Process.stdout()`,
`Process.stderr()`, and `Process.wait()`, plus the stream methods needed by
the command I/O path. The provisioner requests piped stderr so the CLI can
relay diagnostics. Losing the final owning reference requests termination.
`Process.kill()` requires a separate method grant.

`Process.bootstrap()` returns the capability the application exports. The
launch profile must omit `Process.bootstrap()`. Access to an exported
application service requires a separate explicit grant. The existing recursive
method profile applies to the launcher, the returned `Process` and the
returned streams. The provisioner must keep the profile on those references
and avoid exposing a raw `Process` through the launch session. If the session
also grants a service that uses `Process.bootstrap()`, apply a separate
restriction to the launch result so that the session-wide profile does not
expose the method on that result. Recursive
method filtering controls calls on capabilities the caller receives. Recipient
and package selection still require the provisioner's admission check.

## Diagnostics and compatibility

The launch path must distinguish a missing launch grant, a rejected package
binding, unavailable content and invalid executable bytes. When the
provisioner knows a required grant is missing, it reports the missing grant
by name and refuses launch. The application can diagnose missing capabilities
in its graft for requirements it checks itself. A declaration of a requirement
never creates the corresponding capability.

Stock `ww run` resolves named commands and explicit local components, CIDs,
IPFS and IPNS operands through the authenticated user Terminal, as described in
[ww run](cli.md#ww-run). `Runtime` loads immutable explicit inputs on the Host;
a unique image-bound `command.executor` grant verifies exact bytes without
general `Runtime`. Rejected admission or launch ends the invocation; never
retry through a retired legacy grant. Explicitly delegated capabilities retain
their existing scope without another login.
Administrative attribution follows trusted Executor issuance, independently of
who holds the Process. The trusted provisioner selects operator-granted
authority and constructs the child `Membrane`. Stock provisioned launch
integration and the packaged demonstration belong to
[#1069](https://github.com/wetware/ww/issues/1069) under
[#1057](https://github.com/wetware/ww/issues/1057).

## Fixture evidence

The [#1059](https://github.com/wetware/ww/issues/1059) fixture provisions
an ordinary supervisor with test PID0 and an asserted recipient. It rejects a
second package with identical entry point bytes and different siblings. It
also verifies missing `Runtime` and delegates a worker `Executor` and restricted
service through an Anchor stand-in. The stand-in and worker receive no
`Runtime`. The fixture does not exercise authentication of the asserted
recipient or the proposed stock `ApplicationLauncher` interface. The existing
authenticated remote Executor test checks recursive denial of
`Process.bootstrap()` on a returned `Process`. Stock integration must verify
the same restriction on the launch result.
