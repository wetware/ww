---
name: ww-concepts
description: Deep-dive into why Wetware exists and how it thinks
reads:
  - doc/ai-context.md
  - doc/architecture.md
  - doc/capabilities.md
  - doc/rpc-transport.md
  - doc/images.md
---
# Explain Concepts

Walk the user through *why* Wetware exists and the mental model
behind it.

## Start with their question

Don't follow a fixed order.  Ask:

> What are you most curious about?  Some starting points:
>
> 1. **Cells** — the unit of computation (what makes Wetware different)
> 2. **Capabilities** — why no ambient authority, and what replaces it
> 3. **Architecture** — the three layers (host, kernel, children)
> 4. **The Membrane** — how capabilities flow and get attenuated
> 5. **Concurrency** — how implementations coordinate overlapping RPC calls
> 6. **Epochs** — on-chain coordination and capability lifecycle
> 7. **Images** — how code is packaged and layered
>
> Or just ask a question and I'll find the right thread.

If they pick one, cover that topic (see below), then check in.
Don't automatically proceed to the next topic — ask what they
want.

## Topic guide

For each topic, read the referenced files and explain in plain
language.  **Lead with the problem it solves**, then show how
Wetware addresses it.  One concept at a time.

### Cells

Key files: `doc/architecture.md`, `doc/api/wasm-guest.md`, and
`capnp/system.capnp`

A Cell is a native WASI P3 component that runs in the WASM sandbox. Async
Cells use Wasmtime P3 suspension and one generated root Future. Synchronous
Cells can use the smaller `sync-command` world without `std/system` or Cap'n
Proto RPC.
Transport is selected when a capability holder registers or publishes a
service. The host does not infer transport from a WASM custom section.

Walk through the current transport choices one at a time:

1. **Byte stream** — `StreamListener.listen()` spawns one process per
   `/ww/0.1.0/stream/{protocol}` connection and wires stdin/stdout.
2. **HTTP/WAGI** — `HttpListener.listen()` spawns one process per request and
   uses CGI environment variables plus stdin/stdout.
3. **Cap'n Proto vat** — a process exports a capability with
   `system::serve()`. A publisher passes that capability to
   `VatListener.serveRaw()` or `VatListener.serveAuthenticated()`.
4. **PID0** — the Host starts the trusted kernel with the process-local
   `Membrane` bootstrap.

Emphasize: transport registration determines network exposure. Explicit
capability grants determine what the process can do.

### Capabilities (ambient authority problem)

Key files: `doc/architecture.md` (section "No ambient authority"),
`doc/capabilities.md`

Start with the problem: agentic frameworks give agents ambient
authority — any code can call any API, read any secret.  Then
show the comparison table and explain ocap: having a reference
IS authorization.

**OS analogy** (use this if the user has systems background):
draw the parallel to Unix, then show how Wetware differs.
Present one row at a time, explain each, check in.

| Unix | Wetware | Key difference |
|------|---------|---------------|
| process | Cell | Cell = WASM binary in a sandbox. No ambient env, host filesystem, or sockets. The linker provides only declared P3 interfaces. A process can do anything the OS allows; a Cell can only do what its capabilities permit. |
| fork/exec | `runtime.load(executable)` → `executor.spawn()` | Parent explicitly passes one `Membrane` to the child. No inheritance of open fds, env vars, or fs access occurs. The child's graft exposes only the selected typed fields and `extras`. |
| file descriptor | Cap'n Proto client | Both are opaque handles.  But Unix fds live in a global namespace (paths) — any process can `open("/etc/passwd")`.  A capnp client is unforgeable and can only be obtained by explicit handoff. |
| syscall table | Membrane → `graft()` | Both are the interface to kernel services. `graft()` returns statically named typed fields. PID0 and children receive different implementations of the same interface. |
| `ioctl(fd, ...)` | method call on cap | Both operate on a handle. Cap'n Proto calls are typed, async, and pipelined. A caller can pipeline `Executor.spawn()` on the result of `Runtime.load(executable)`. |
| filesystem | WASI VFS over IPFS + `$WW_ROOT` | The immutable image root is read through the P3 virtual filesystem. A private writable `/tmp` is the only writable preopen. Content is content-addressed, not ambient host filesystem access. |
| `open()` returns fd | `graft()` returns typed fields | `graft()` returns metadata, value structs, and capability references. Withheld capability fields are null. Application-defined capabilities can use `extras`. |
| signals | epoch lifecycle | Unix signals are fire-and-forget. An epoch advance makes host-issued capabilities stale. The Host terminates the old PID0 and starts a fresh PID0 for the new generation. |
| pipe | `ByteStream` (`capnp/system.capnp`) | Both connect two processes via read/write.  But ByteStream is a capability — it can be passed to third parties, attenuated, or revoked. |
| `bind()`/`listen()` | `StreamListener.listen()` / `VatListener.serveAuthenticated()` | Unix: any process can bind any port. Wetware requires an explicit listener capability. Vat publication serves an existing capability and does not spawn a process. |
| semaphore / mutex | Direction gates and state locks | Async capnp calls can overlap. Each implementation protects shared state for its contract. `ByteStream` uses separate read and write gates so opposite directions can progress concurrently. |
| ring 0 / ring 3 boundary | Membrane | The Membrane is the ring transition.  In x86 the `syscall` instruction crosses from ring 3 to ring 0.  In Wetware, `graft()` crosses from Cell to host.  The Membrane controls what's on the other side — like the IDT controls which kernel handlers userspace can invoke. |
| init (pid 1) | pid0 (kernel Cell) | Both are the first process that sets up everything else. pid0 receives the root `Membrane`, decides policy, and passes parent-selected `Membrane` references to children. The kernel IS a Cell. |

**The punchline:** the fd analogy is the closest match —
Cap'n Proto clients really are like userspace file descriptors.
But the critical difference is there's no filesystem namespace
that lets any process open any path.  You can only get a client
if someone hands it to you.  That's the whole security model.

**"Can't we just do this with file descriptors?"**  If the user
has this instinct, validate it hard — they're exactly right.
Cap'n Proto clients basically ARE userspace file descriptors
with async pipelining and a really nice typed API.

Walk through the similarities first — build on what they know:

- **Opaque, unforgeable handles** — you can't forge an fd, you
  can't forge a capnp client.  Having the reference IS the
  authorization.
- **Passable between processes** — Unix has `sendmsg` /
  `SCM_RIGHTS`.  Cap'n Proto passes capability references as
  method arguments — same idea, better ergonomics.
- **Revocable** — close an fd, it's gone.  Revoke a capnp
  client (epoch advance), it's gone.

Then show what capnp adds on top:

1. **No ambient namespace.**  The one thing Unix gets wrong:
   any process can `open("/etc/shadow")`.  The path namespace
   is a global back-channel for minting new fds.  Capnp clients
   have no equivalent — you can't conjure one from a string.
2. **Typed + composable.**  Fds are bags of bytes with `ioctl`.
   Capnp clients have typed methods. A parent can withhold a `Network` leaf or
   wrap one granted interface to allow only selected methods.
3. **Async pipelining.**  Every fd `read()`/`write()` is a
   blocking round-trip.  Capnp lets you chain calls on promises:
   pipeline `Executor.spawn()` on the result of `Runtime.load(executable)`.
4. **Network-transparent.**  A capnp client can point at a local
   object or a remote peer.  Same API, same types.  Passing an
   fd across machines requires bespoke plumbing.

**Punchline:** "capnp is basically fds in userspace, plus async
pipelines, plus a typed API, minus the filesystem escape hatch.
That's the whole upgrade."

### Architecture (three layers)

Key files: `doc/architecture.md` (section "Layers")

Host → Kernel → Children.  The host is deliberately simple (it's
the sandbox).  The kernel is the policy engine.  Children get only
what pid0 hands them.

The packaged default is the Rust kernel in `std/kernel`. Each epoch selects
PID0 from `/boot/kernel.wasm` in its final effective FHS.

### The Membrane

Key files: `doc/architecture.md` (section "The Membrane pattern")

How PID0 receives host capabilities and how hook-level policies attenuate
references passed across process or vat boundaries.

### Concurrency

Key files: `doc/rpc-transport.md`, `doc/architecture.md`

**Lead with the question:** "How do you coordinate overlapping calls
in a distributed system?"

**E-ordering** (from the E programming language, Cap'n Proto's
intellectual ancestor):

- Cap'n Proto preserves message order, but async method calls on a
  **single** object can remain in flight concurrently. The implementation
  defines synchronization for shared state.
- `ByteStream` serializes calls per direction and permits one read and one
  write to progress concurrently.
- Calls **across** objects are independent and concurrent. Pipelining usually
  eliminates the need for explicit coordination.

Draw the analogy: this is like goroutines communicating over
channels, or Erlang actors with mailboxes. Message order helps define
causality. Each object still protects mutable state according to its
own concurrency contract.

**Pipelining** is the key trick: instead of waiting for a result
before making the next call, you can chain calls on *promises*.
Pipelining `Executor.spawn()` on `Runtime.load(executable)` avoids waiting for the
load response before sending the spawn call. This expresses ordering without
an intermediate blocking wait.

If the user has blockchain background: "Unlike a smart contract, a
capability object can have overlapping async calls. There is no global
block ordering. Each implementation protects its own state, while
E-ordering constrains message causality."

### Epochs

Key files: `doc/capabilities.md`, `doc/architecture.md`
(section "Epoch lifecycle")

On-chain coordination: when the epoch advances, host-issued capabilities
become stale. The Host terminates the old PID0, prepares the effective root,
and starts one new PID0 for the accepted generation. Re-grafting a child
Membrane cannot recover omitted authority.

### Images

Key files: `doc/images.md`

FHS convention, layer stacking, per-file union.  How code gets
packaged and deployed.

## After each topic

Check in:

> Make sense?  Want to go deeper on this, try a different topic,
> or move on to something else?

Suggest other `/ww-*` skills as appropriate.
