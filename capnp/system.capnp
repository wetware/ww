# Wetware transport and process interfaces.

@0xbf5147b78c0e6a2f;

using AuthSchema = import "auth.capnp";
using RoutingSchema = import "routing.capnp";
using HttpSchema = import "http.capnp";

struct Export @0xbb8d5590cb2f3d2e {
  name @0 :Text;
  cap  @1 :Capability;
  # An application-defined capability bound to a local name. Fixed Wetware
  # platform authority uses typed fields.
}

struct NodeStat @0xa00344c466fb1f93 {
  listenAddrs         @0 :List(Data);
  connectedPeerCount @1 :UInt32;
}

interface Stat @0xa7b9b759cc17f8ca {
  snapshot @0 () -> (stat :NodeStat);
  # Return one current observation without exposing peer identities or
  # connected-peer endpoint addresses.
}

struct Network @0xebd3804c63534aaf {
  stream :group {
    listener @0 :StreamListener;
    dialer   @1 :StreamDialer;
  }

  vat :group {
    listener @2 :VatListener;
    dialer   @3 :VatClient;
  }

  http :group {
    listener @4 :HttpListener;
    dialer   @5 :HttpSchema.HttpClient;
  }
}

struct Routing @0xbd9034a6f00b9064 {
  finder    @0 :RoutingSchema.Finder;
  announcer @1 :RoutingSchema.Announcer;
}

interface Membrane @0xdb52c25106bc2c5e {
  graft @0 () -> (
    peerId :Data,

    stat    :Stat,
    network :Network,
    routing :Routing,

    runtime   :Runtime,
    authority :AuthSchema.Authority,
    identity  :AuthSchema.Identity,

    extras :List(Export),
    commandPath :List(CommandDirectory)
    # Ordered immutable UnixFS directory CIDs disclosed by this Membrane.
    # At most 128 entries, each CIDv0 or CIDv1 DAG-PB with SHA2-256.
    # Empty by default. Disclosure grants no execution or retrieval authority.
  );
  # Having a Membrane reference is authorization. Every successful graft has
  # a non-empty peerId. A withheld capability is a null capability pointer.
  # Repeated graft calls expose only the authority held by this Membrane.
}

struct UserId @0xbb3b119b4827a34e {
  bytes @0 :Data;
  # Canonical 49-byte ww:user:v1 identity. The ID carries no authority.
}

# These scopes select executable identities, independently of distribution.
# An omitted selection denies. Reject empty, duplicate or malformed only lists.
# R3 admits at most 128 entries per backend before allocation.
struct WasmSelection {
  union {
    none @0 :Void;
    any  @1 :Void;  # Within the parent grant and operator ceiling only.
    only @2 :List(CID);
  }
}

struct ContainerSelection {
  union {
    none @0 :Void;
    any  @1 :Void;  # Within the parent grant and operator ceiling only.
    only @2 :List(ContainerImage);
  }
}

struct ExecutionScope {
  # AuthPolicy requests Runtime rights from the private ExecutionIssuer.
  # Runtime.withLimits can only reduce those rights. The descriptor itself
  # grants nothing. Source access never expands the execution ceiling.
  wasm       @0 :WasmSelection;
  containers @1 :ContainerSelection;
  # Each flag can retain only the source rights of this particular grant.
  # Authorize provider access, cache hits, directories and missing edges
  # independently of final execution. Unknown file identity needs authorized
  # traversal or a verified mapping. Recheck final identity before compilation,
  # cache publication and handoff. No general retrieval authority.
  acquireWasm       @2 :Bool = false;
  acquireContainers @3 :Bool = false;
}

interface ExecutionIssuer @0xba8c70e5a81a0c7e {
  # One verified login attempt. Calls stage inert capabilities and perform
  # bounded local checks only. All pending methods refuse immediately.
  # Seal ends issuance. Commit binds UserId. Abort invalidates every grant.
  runtime @0 (scope :ExecutionScope, limits :ResourceLimits) -> (runtime :Runtime);
  # Require explicit nonempty scope. Omitted backend fields deny.

  executor @1 (executable :Executable, limits :ResourceLimits,
               singleUse :Bool = false, acquire :Bool = false) -> (executor :Executor);
  # Bind only an independently known identity. No resolution, preparation
  # or compilation during login. Acquisition is scoped to this exact input.
  # Reject acquire on inline bytes. A known raw Wasm identity alone does
  # not authorize retrieval. Reject unresolved locators during staging.
}

interface AuthPolicy @0xdbcaf24c23d226b9 {
  authorize @0 (verifyingKey :Data, execution :ExecutionIssuer,
                availableRuntime :ExecutionScope,
                applications :List(Export)) -> (decision :Decision);
  # The policy selects named application capabilities for its session.
  # An absent list offers nothing. Grants stay inert until login commits.
  # availableRuntime is a bounded request template. Supply any per eligible
  # backend and the permitted acquisition flags. Never serialize only lists.
  # Keep the effective allowlists in the issuer. Omit the template when
  # Runtime issuance is withheld, including direct-only registration.
  # Terminal sends the 32-byte Ed25519 key from a verified challenge.
  # Only the trusted policy selected for this generation can bind a user.
  # A null execution pointer withholds issuance. Keep the issuer private.

  struct Decision {
    union {
      denied @0 :Void;
      granted :group {
        userId @1 :UserId;
        session @2 :Membrane;
      }
    }
  }
}

# A single canonical binary CID. Preserve implicit version and codec for
# CIDv0 locators. Reject nonminimal encodings and trailing bytes.
using CID = Data;

# Preserve the existing inline-composite commandPath list and record ID.
struct CommandDirectory @0xba38874160b445d7 {
  bytes @0 :CID;
}

struct UnixFSPath @0xad1f0bec8464d428 {
  root @0 :CID;
  path @1 :Text;
  # Nonempty relative UTF-8 path. Reject empty, "." and ".." components
  # and ASCII control bytes. Match names literally without normalization.
}

struct ContainerImage {
  manifest @0 :CID;
  # CIDv1/raw/SHA2-256 of exact selected OCI manifest bytes.
  platform @1 :Text;
  # Canonical platform, initially linux/arm64. No implicit Host default.
  # Resolve one approved profile within this grant. Reject ambiguity.
  # Separate grants may designate different profiles of the same manifest.
  # This is the prepared branch selector. It does not represent an index.
}

struct Executable @0xf936f3348f3397c2 {
  union {
    bytecode  @0 :Data; # Nonempty Wasm component.
    cid       @1 :CID;  # Wasm raw block or UnixFS locator.
    unixfs    @2 :UnixFSPath;
    container @3 :ContainerImage; # Exact prepared branch, as before.
    containerRoot @4 :CID;
    # Portable OCI identity. CIDv1/raw/SHA2-256 of the exact root index
    # or a direct manifest. Never a UnixFS directory CID. Requires Host
    # resolution and authorization before binding. Prepared-only Hosts
    # reject this arm, including for a known manifest.
  }
}

struct ContainerSource @0x9f1d2c3b4a5e6f70 {
  platform @2 :Text;
  # Omit on pull. Only the target Host selects the platform. A nonempty
  # legacy value must match the Host selection or the request fails.
  union {
    registry @0 :Text;
    # Ordinary registry reference. The Host applies its configured acquisition
    # boundaries; granular registry/repository allowlists are deferred.
    ipfs @1 :CID;
    # One UnixFS directory root containing a standard unpacked OCI layout.
  }
}

struct ContainerAcquisition @0xa1b2c3d4e5f60718 {
  image @0 :ContainerImage;
  # Selected manifest and platform, for inspection and prepared grants.
  reference @1 :Text;
  # Immutable pinned reference for the acquired top-level descriptor bytes.
  # The pin must agree with root. An IPFS layout CID is provenance only.
  downloadedBytes @2 :UInt64;
  reusedBytes @3 :UInt64;
  root @4 :CID;
  # Portable Executable.containerRoot. Equal to image.manifest only for
  # a direct manifest. The Host verifies the selected branch from root.
}

struct PullSource {
  union {
    wasm @0 :Executable; # Only cid or unixfs. Inline bytes need no retrieval.
    container @1 :ContainerSource; # A locator, never an execution identity.
  }
}

struct WasmAcquisition {
  executableCid @0 :CID; # Raw BLAKE3 CID of the verified file bytes.
  sourceFile @1 :CID;    # Original file CID, possibly a UnixFS DAG root.
}

struct Acquisition {
  union {
    wasm @0 :WasmAcquisition;
    container @1 :ContainerAcquisition;
  }
}

struct LoadOutcome @0xed54015cbcac7a9e {
  union {
    invalid @0 :Void;
    loaded :group {
      executableCid @1 :CID;  # Same identity as Executor.executableCid.
      sourceFile @2 :CID;     # Only Wasm cid and unixfs loads.
      resolvedContainer @5 :ContainerImage;
      # Host-selected manifest and platform for container loads. Absent for
      # Wasm. Older providers can omit this for prepared container loads.
    }
    missing @3 :Void;  # Only a verified missing UnixFS path component.
    directory @4 :CID; # No implicit entry point.
  }
}

interface Runtime @0xa7d21406442b16c1 {
  load @0 (executable :Executable) -> (executor :Executor, outcome :LoadOutcome);
  # Keep executor directly pipelineable. Set exactly for loaded. Reject
  # denied, unsupported, unavailable or unverifiable inputs by RPC error.
  # Failure, cancellation or resource exhaustion never produces missing.
  # Resolve only through authorized sources. Verify before returning loaded.
  withLimits @1 (limits :ResourceLimits, scope :ExecutionScope) -> (runtime :Runtime);
  # Absent scope inherits. In a present scope, omitted selections and
  # false flags drop rights. Reject empty results and unauthorized entries.
  # An any selection keeps a restricted parent restricted. No new acquisition.

  pull @2 (source :PullSource) -> (acquisition :Acquisition);
  # Require source authority on this Runtime, including for cache hits.
  # Verify content without compilation, preparation or execution. Return
  # immutable identity and provenance only. Fail by RPC error on denial,
  # unavailable content, directories, malformed input or verification failure.
}

struct Limit {
  union {
    inherit @0 :Void;
    restrictTo @1 :UInt64;
  }
}

struct WasmFuel {
  lifetime @0 :Limit;    # Fuel units per Cell. Zero runs no guest code.
  perInterval @1 :Limit; # Renewable scheduler-interval fuel. Zero invalid.
}

struct NativeCpuRate {
  quotaMicros @0 :UInt64;
  periodMicros @1 :UInt64; # Must equal the issuer's fixed period.
}

struct NativeLimits {
  rate @0 :NativeCpuRate; # Absent inherits. No lifetime CPU promise.
  memoryBytes @1 :Limit;
  pidsMax @2 :Limit;
  nofile @3 :Limit;
  wallMillis @4 :Limit;
}

struct ResourceLimits {
  # Absent pointers inherit. A present field must be supported by the
  # effective grant, even if empty. Validate units, values and period before
  # intersection. Both fields are valid together only on mixed grants.
  wasm @0 :WasmFuel;
  native @1 :NativeLimits;
}

struct CellInstanceId @0xcb57eaaca83bfe86 {
  bytes @0 :Data;
  # Exactly 32 opaque bytes. Copying an ID conveys no authority or ownership.
}

interface Executor @0xe5581b54d7e0a7a9 {
  spawn @0 (args :List(Text), env :List(Text), membrane :Membrane,
            pipeStderr :Bool = false) -> (process :Process, instanceId :CellInstanceId);
  # The grant fixes the executable and execution profile. Only the Host
  # schedules. Ordinary containers reject a Membrane. The Host Wasm backend
  # and direct bootstrap profiles require one. Wrappers can reject caller
  # Membranes and supply their own. Pre-attenuate spawn-only grants and
  # authenticate their designation. Reject unsupported stream requests.
  # Backends support pipeStderr. Drain concurrently when requested. A
  # successful spawn returns the owning Process and a separate instanceId.
  # Retain Process through completion. No detach. Empty container argv uses
  # the pinned image command. Piped Wasm spawn waits for instantiation.

  executableCid @1 () -> (cid :CID);
  # Wasm uses CIDv1/raw/BLAKE3-256 of the exact component bytes.
  # A containerRoot binding reports the portable OCI root CID. An exact
  # container binding retains ContainerImage.manifest. Derived Executors
  # retain the same public identity. No acquisition or readiness claim.

  withLimits @2 (limits :ResourceLimits, singleUse :Bool = false) -> (executor :Executor);
  # Intersect per-Cell limits. True narrows to one shared dispatch across
  # aliases and descendants. False inherits, including spent authority.
  # Consume immediately before irreversible dispatch. No refund on failure.
  # Keep method guards per capability through delegation and pipelining.
}

# Only register targets from a verified, compatible execution generation.
# A typed capability slot alone proves no such pairing. No inspection grant
# is required for a stream listener.
interface StreamListener @0x8b116e047f8ba81a {
  listen @0 (
    executor :Executor,
    protocol :Text,
    membrane :Membrane
  ) -> ();
  # Each accepted stream receives the registration-time Membrane.
  # Peer input EOF closes only child stdin; delayed output remains deliverable.
  # One fixed 30-second completion grace bounds remaining gateway work after
  # input EOF or child completion with pending output. Admission permits account
  # for gateway connection lifetime, not remote child cleanup acknowledgement.
}

# Pair the execution generation before registration. Identity alone does
# not prove materialization or readiness.
interface HttpListener @0xef46c84a3eeaad13 {
  listen @0 (
    executor :Executor,
    prefix :Text,
    membrane :Membrane
  ) -> ();
  # Each matching request receives the registration-time Membrane.
}

interface StreamDialer {
  dial @0 (peer :Data, protocol :Text) -> (stream :ByteStream);
  # Open a libp2p stream to peer on /ww/0.1.0/stream/{protocol}.
  # Returns a bidirectional ByteStream: read() pulls from the remote,
  # write() pushes to the remote, close() shuts down both directions.
}

interface Process {
  # Owning execution capability. Cloning or transmitting it shares ownership.
  # Releasing one reference leaves execution owned by any remaining Process
  # references. Final ownership loss at the backend requests termination.
  # Requests, responses, pipelines, and wrappers can retain owning references.
  # Final release and kill() do not await asynchronous backend cleanup.
  # Holding only stdin/stdout/stderr/bootstrap capabilities does not own execution;
  # retain a Process when continued execution is required.
  # Detected RPC disconnection releases ownership exported on that connection;
  # failure detection is not instantaneous. Application-created capability cycles
  # can extend execution lifetime. Runtime-created transport cycles have an
  # explicit RPC teardown operation that releases their exported ownership.

  stdin @0 () -> (stream :ByteStream);
  # Writable stream connected to the guest's standard input.

  stdout @1 () -> (stream :ByteStream);
  # Readable stream connected to the guest's standard output.

  stderr @2 () -> (stream :ByteStream);
  # Readable stream connected to the guest's standard error.

  wait @3 () -> (exitCode :Int32);
  # Observe completed backend cleanup and return the exit code. Calls are
  # repeatable and may coexist; cancelling a wait does not consume its result.
  # Losing the backend lifecycle owner before proven cleanup returns an error.
  # A pending dispatched wait observes cleanup without retaining Process ownership.
  # Observation is available while this capability remains usable; it does not
  # promise persistence, stable identity, reconnection, or recovery.

  bootstrap @4 () -> (cap :Capability);
  # Return the capability exported by the guest via system::serve().
  # Errors if the guest didn't export a capability.

  kill @5 () -> ();
  # Request process termination before final ownership loss. The response means
  # the request was accepted; it does not acknowledge completed backend cleanup.
}

interface VatListener {
  serveRaw @0 (cap :Capability, protocol :Text) -> ();
  # Accept incoming Cap'n Proto RPC connections on /ww/0.1.0/vat/{protocol}.
  # Each connection bootstraps with the provided capability. The protocol is a
  # locator only; capability authority comes from the cap, not from the name.
  # This is an explicit raw escape hatch and performs no recipient authentication.

  serveAuthenticated @1 (
    cap :Capability,
    protocol :Text,
    policy :AuthSchema.AuthorityPolicy
  ) -> ();
  # Accept authenticated Cap'n Proto RPC connections. Each inbound libp2p
  # stream receives a fresh, single-use Terminal. The stream remains admitted
  # only after login succeeds before the configured pre-authentication deadline.
}

interface VatClient {
  dial @0 (peer :Data, protocol :Text) -> (cap :Capability);
  # Open a Cap'n Proto RPC connection to peer on /ww/0.1.0/vat/{protocol}.
  # Bootstraps a Cap'n Proto vat over the stream and returns the remote cap.
}

interface ByteStream {
  read @0 (maxBytes :UInt32) -> (data :Data);
  # Read up to maxBytes from the stream. Reads are serialized with reads but
  # may progress concurrently with writes. Empty data reports a zero-byte
  # request, peer EOF, or local close. Local close resolves a pending permitted
  # read as empty data.

  write @1 (data :Data) -> ();
  # Write data to the stream. Writes are serialized with writes but may
  # progress concurrently with reads. Success reports local acceptance, not
  # remote delivery. Local close fails pending and future writes, including
  # empty writes. A cancelled write may have delivered a prefix.

  close @2 () -> ();
  # Close the stream without waiting for pending I/O. Close is idempotent.
  # Further reads return EOF and further writes fail.
}
