# HTTP Capability Surface Design

## Status: WAGI listener and outbound HTTP implemented

**Supersedes** the original raw-HTTP/stdin model and long-lived cell default.
The original phase plan is historical. Current contracts are documented in the
[guest API](../api/wasm-guest.md) and [CLI reference](../cli.md#ww-boot).

## Overview

HTTP interop for wetware using WAGI (WebAssembly Gateway Interface), CGI
for WASM. The host parses HTTP, injects request metadata as environment
variables (RFC 3875), pipes the request body to stdin, and reads a
CGI-formatted response from stdout. Fresh cell per request. Stateless.
This is infrastructure interop, not Wetware's primary stateful service
model.

All HTTP capabilities are epoch-scoped. Cells have no ambient node-control
authority; their fixed WASI substrate is separate from HTTP capability grants.

## The Spec

**There is only WAGI. If 5ms startup is too slow, use WebSockets.**

### Lifecycle boundary

WAGI remains a per-request adapter. Do not add FastCGI, ASGI, session
affinity, or a second stateful HTTP runtime to make WAGI behave like a
server process. If an HTTP-facing workload needs a long-lived client
session, use the stream/WebSocket path. If a Wetware-native workload
needs a long-lived service identity, publish a capability with vat RPC.

### WAGI (request/response)

Standard CGI over WASI. Host parses HTTP, injects metadata as env vars
and argv, pipes body to stdin. Fresh cell per request. Stateless.

- Environment variables = CGI headers (RFC 3875):
  - `REQUEST_METHOD`, `PATH_INFO`, `QUERY_STRING`
  - `CONTENT_TYPE`, `CONTENT_LENGTH`
  - `HTTP_HOST`, `HTTP_ACCEPT`, `HTTP_*` (one per header)
  - `SERVER_NAME`, `SERVER_PORT`, `SERVER_PROTOCOL`
  - `GATEWAY_INTERFACE=CGI/1.1`
- `stdin` = request body only
- `stdout` = CGI response (`Status: 200 OK\r\nContent-Type: text/plain\r\n\r\nHello`)

Guest code is a finite CLI program using the `wagi-guest` crate:

```rust
use wagi_guest as wagi;

struct Counter;

impl wagi::AsyncGuest for Counter {
  async fn run() -> Result<(), ()> {
    let ct = ("Content-Type", "text/plain");
    let (status, body) = match wagi::method().as_str() {
        "GET"  => (200, "0"),
        "POST" => (200, "1"),
        _      => (405, "Method Not Allowed"),
    };
    wagi::respond_bytes_async(status, &[ct], body.as_bytes())
      .await
      .map_err(|_| ())
  }
}

wagi::export_async!(Counter);
```

That's ~8 lines. Down from the 306-line FastCGI implementation.

### WebSocket (proposed persistent bidirectional stream)

The following upgrade flow remains a proposal:

- `HTTP_UPGRADE=websocket` and `HTTP_CONNECTION=Upgrade` in env vars
- Cell writes `101 Switching Protocols` + WebSocket accept headers to stdout
- After the 101 response, stdin/stdout become a bidirectional WebSocket
  frame stream
- Cell stays alive for the connection lifetime
- Host handles WebSocket framing (masking, fragmentation)

Statefulness is client-driven (hold the connection open), not a
server-side mode flag.

## Why WAGI, Not FastCGI

FastCGI was designed to solve fork-per-request cost and connection
multiplexing. Neither applies to WASM sandboxes (~5ms instantiation,
isolated stdio per cell). The counter example was 306 lines of binary
protocol parsing. Nobody in the WASM ecosystem uses FastCGI. WAGI,
WCGI, and Spin all chose simpler models.

WAGI makes the guest a boring local process. No framework, no binary
protocol, no custom exports. Every language already knows how to read
env vars and print to stdout.

## Architecture

### Host-side: WAGI functions (`crates/rpc/src/wagi.rs`)

The HTTP listener calls standalone CGI environment and response functions.

- `build_cgi_env(method, path, query, headers, server_name, server_port)`
  constructs RFC 3875 env vars
- `parse_cgi_response(stdout)` parses CGI output into status + headers + body

### Guest-side: wagi-guest crate (`crates/wagi-guest/`)

Thin wrapper (~100 lines, zero deps beyond std):

- `wagi::method()`, `wagi::path()`, `wagi::query()`, `wagi::header(name)`
- `wagi::body()`, `wagi::body_string()`
- `wagi::respond_bytes_async(status, headers, body)` for finite P3 handlers

`respond_bytes_async` builds one contiguous CGI response. Success means that P3
stdout accepted all bytes and the host writer flush completed. The boundary
does not cover network or HTTP client consumption. A failure can leave an
accepted prefix in stdout.

### Spawn Path

`Executor.spawn` supplies data streams and the explicit parent-selected
`Membrane` through the process-local P3 RPC transport. The HTTP listener passes
its registration-time `Membrane` unchanged. Stdio semantics vary by cell type:

- **Raw cells:** stdin/stdout carry wire protocol bytes.
- **HTTP/WAGI cells:** stdin/stdout carry CGI request/response.
- **Cap'n Proto cells:** stdio is application-defined; RPC uses the separate
  `wetware:transport` connection.

Stdin EOF is not a universal shutdown request. `Process` references own ordinary
child execution. Final `Process` owner loss or `Process.kill()` requests
termination; the backend performs asynchronous teardown. `Process.wait()`
observes cleanup completion without retaining execution ownership. Stdio and
bootstrap capabilities alone do not own execution. See
[Process lifecycle](../api/wasm-guest.md#process).

### Per-request Flow

```
Before requests: register prefix, Executor, and Membrane with HttpListener
    |
HTTP request arrives through the axum WagiService
    |
    +-- 1. Select the longest live matching prefix and reserve capacity.
    |       Send the admitted body stream to the route dispatch task.
    |
    +-- 2. build_cgi_env("GET", "/counter", "", headers, ...)
    |       -> ["REQUEST_METHOD=GET", "PATH_INFO=/counter", ...]
    |
    +-- 3. executor.spawn(args, env=cgi_env, membrane=registration_membrane)
    |       -> Creates duplex pipes (stdin/stdout/stderr)
    |       -> Establishes P3 capability transport with that Membrane
    |       -> Schedules the child lifecycle on the executor worker
    |       -> Returns Process client
    |
    +-- 4. Continue the admission-time 30s deadline through execution.
    |       |
    |       +-- Stream body to stdin while draining stdout, then wait for cleanup
    |       +-- Success: parse_cgi_response(stdout) -> HTTP response
    |       +-- Timeout: request best-effort Process.kill() -> 504 Gateway Timeout
    |
    +-- 5. Return the response. Release work capacity after child cleanup.
```

The request deadline starts when the HTTP handler reserves admission. It covers
route dispatch, pending spawn, body reads, Cell execution, and response
collection. The HTTP handler transfers the body stream and both reservations to
the route queue and then the RPC task without collecting the body.

The RPC task writes each body chunk to stdin in pieces of up to 64 KiB while it
drains stdout. The bounded P3 pipes apply backpressure in both directions. The
RPC task returns the byte reservation after input completes or stops. For an
unknown-length body, the task reserves the per-request maximum and omits the
`CONTENT_LENGTH` CGI variable. The guest can consume a prefix before a later
size violation or disconnect.

A disconnect, body failure, registration expiry, or deadline after spawn
triggers a kill request. The work slot stays charged until `Process.wait`
confirms cleanup. If `Process.wait` reports an error, the listener retires the
slot. A pending cleanup continues to hold the slot.

### Error-to-HTTP Status Mapping

| Condition | HTTP status |
|---|---|
| No live matching prefix | 404 Not Found |
| WAGI work slots or request-body capacity exhausted | 503 Service Unavailable |
| Invalid request body | 400 Bad Request |
| Declared or observed request body exceeds per-request limit | 413 Payload Too Large |
| Valid CGI response (any exit code) | Status from CGI output |
| No Status line in stdout | 200 OK (CGI default) |
| Empty stdout | 502 Bad Gateway |
| Malformed headers | 502 Bad Gateway |
| WASM trap (OOM, stack overflow) | 502 Bad Gateway |
| Stdin write failure | 502 Bad Gateway |
| Process.kill() triggered (timeout) | 504 Gateway Timeout |

**Stdout is authoritative:** if `parse_cgi_response()` finds a valid
response, it's returned regardless of exit code. Exit code is logged
for observability only. Intentional deviation from CGI spec.

### Cell Isolation

| Threat | Mitigation | Status |
|--------|-----------|--------|
| Guest escapes sandbox | wasmtime memory isolation | Built |
| WASM fault (trap, OOB) | `Result`, no panic | Built |
| Host-side glue panics | `tokio::spawn` per cell | Built |
| Cell floods stdout | `MAX_RESPONSE_BYTES` (16 MiB) | Built |
| Cell eats all CPU | Store-wide metered-work handoff allowance | Built |
| Cell eats all memory | wasmtime `StoreLimits` | TODO |
| Spawned cell hangs | request I/O and wait timeout (30s) | Built |
| Concurrent requests and buffered bodies | [Listener-wide work and request-body limits](../cli.md#wagi-request-limits) | Built |

## Cap'n Proto Schema

No schema change needed. HTTP listener registration receives the path prefix
explicitly; WASM custom sections do not select HTTP routing.

### Outgoing HTTP (HttpClient)

```
WASI Guest --Cap'n Proto RPC--> EpochGuardedHttpProxy (reqwest) --> Internet
```

- Each `--http-dial` grant matches a URL host and optionally its effective port.
  An exact DNS name grants access to the addresses DNS returns for that name,
  including internal services. An IP or CIDR grant applies only to URLs with
  a matching IP literal.
- Wildcards restrict the connector to public addresses. The Host checks the
  actual DNS answers before connecting and excludes its own interface addresses,
  loopback, link-local, and private addresses. The `*` grant also accepts
  public IP literals.
- Each redirect undergoes the same grant and address checks. The URL hostname
  supplies the HTTP authority and TLS server identity.
- The root `Membrane` exposes the epoch-guarded client as `network.http.dialer`
  when the operator supplies at least one grant. A parent can omit the dialer
  from a child `Membrane`.

GET and POST return status, headers, and a read-only `ResponseBody` capability
when the upstream sends headers. Call `read(maxBytes)` with a positive size.
An empty chunk marks EOF. A failed read reports a body error. A Cell can close
the body explicitly or release the capability when it needs only the status.

For POST, the Cell supplies a one-shot `RequestBody` capability. The Host
calls `read(maxBytes)` only when the HTTP transport requests bytes. The Cell
can return fewer bytes or defer the reply. An empty reply signals EOF.
The Host requests at most 64 KiB per call and accepts at most 16 MiB per
upload. It can request one byte at the limit to distinguish EOF from overflow.
A failed read or an oversized reply aborts the upload. The upstream may
already have received a prefix. The Host rejects guest `Content-Length` and
`Transfer-Encoding` headers on POST and lets the transport frame the upload.

A 301, 302, or 303 can change POST to GET and discard the upload. A 307 or
308 would require replay. The Host returns that redirect and its response
body to the Cell without following the location. A caller that elects to
repeat a POST must provide a fresh source. An upstream can respond before
request EOF. The Host then stops pulling the source. It forwards error and
redirect responses but rejects a final 2xx if the upload stopped before EOF.

The Host charges each request to the initiating Cell's outbound effect budget
before contacting the upstream. The response worker owns the upstream response
and its admission until EOF or teardown. The five-second request deadline
includes time spent waiting for either body. The Host polls the response
body on demand, retains at most one upstream frame (512 KiB limit), and returns
at most 64 KiB per read. The total limit is 16 MiB per response.

The upload ABI changes the `HttpClient` interface ID from
`0xffe2126403bda6eb` to `0x9dcdf83afec9cf6e`.
Legacy method calls fail dispatch before the Host contacts the upstream. Rebuild guests
that call the HTTP dialer against the new schema. The Oracle example reads
bounded chunks into a JSON document with a 1 MiB limit. The authority probe
reads the status and the first body byte for GET and POST. Both use the generated guest bindings. The finite WAGI
test server implements the streaming contract. The Atom HTTP stub returns an
error without a response body.

### Membrane Integration

`--http-listen <ADDR>` enables the WAGI server and root
`network.http.listener`. A guest registers a prefix with an `Executor` and an
explicit child `Membrane`. Each request uses that same `Membrane`.
The dispatch task owns the route registration. Epoch or registration-scope
expiry removes that registration; a stale registration cannot remove its
replacement.

## Implementation Status

Implemented: CGI environment/response handling, awaited finite P3 output,
explicit spawn Membranes, Process termination and cleanup observation,
request I/O/wait timeout, axum route dispatch, and scoped outbound HTTP.

The earlier phase checklist is superseded. It does not define current CLI
commands or a second spawn path. WebSocket upgrades and additional language
examples remain proposals.

## Prior Art

- **WAGI** (Deislabs): CGI for WASM, same model we adopted
- **Spin** (Fermyon): similar CGI-inspired model with custom trigger system
- **WCGI** (Wasmer): CGI variant for WebAssembly
- **Sandstorm**: C++ HTTP proxy forwards to grain sandbox
- **BEAM/Cowboy**: Process-per-request via Ranch acceptor pool
- **CGI (RFC 3875)**: The original. Env vars + stdin + stdout.
