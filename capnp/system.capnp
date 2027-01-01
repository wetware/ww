# Wetware transport and process interfaces.

@0xbf5147b78c0e6a2f;

using AuthSchema = import "auth.capnp";
using RoutingSchema = import "routing.capnp";
using HttpSchema = import "http.capnp";

# A single canonical binary CID. Preserve implicit version and codec for
# CIDv0 locators. Reject nonminimal encodings and trailing bytes.
using CID = Data;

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
    commandPath :List(CommandDirectory),
    containerStore :ContainerStore
    # Ordered immutable UnixFS directory CIDs disclosed by this Membrane.
    # At most 128 entries, each CIDv0 or CIDv1 DAG-PB with SHA2-256.
    # Empty by default. Disclosure grants no execution or retrieval authority.
    # `containerStore` is independent of Runtime and executable selections.
    # Possession authorizes acquisition of any supported image within the Host's
    # configured acquisition boundaries, attributed to the bound UserId. It grants
    # no preparation or execution authority. A null capability withholds acquisition.
    # Owning Runtime or an Executor does not imply this capability; existing
    # prepared execution does not require it.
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
  wasm       @0 :WasmSelection;
  containers @1 :ContainerSelection;
  # ExecutionScope is an issuance and attenuation descriptor, not a capability.
  # It selects executable identities for Runtime issuance from AuthPolicy and
  # for Runtime.withLimits attenuation of an existing Runtime. AuthPolicy
  # receives availableRuntime as an upper-bound template; the effective
  # allowlists stay in the private ExecutionIssuer. Possessing a scope grants
  # nothing. Container acquisition is the independent ContainerStore
  # capability and is never authorized by this descriptor.
  #
  # Each flag can retain only the source rights of this particular grant.
  # Authorize provider access, cache hits, directories and missing edges
  # independently of final execution. Unknown file identity needs authorized
  # traversal or a verified mapping. Recheck final identity before compilation,
  # cache publication and handoff. No general retrieval or registry access.
  acquireWasm @2 :Bool = false;
  # Retired acquisition flag. Keep ordinal @3 and Bool wire shape so existing
  # messages decode. New senders must leave it false; true is rejected.
  retiredAcquireContainers @3 :Bool = false;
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

  containerStore @2 () -> (store :ContainerStore);
  # Stage one independent image-acquisition capability. Calls perform no
  # network or image resolution during login and remain inert until commit.
  # Refuses when the Host withholds container acquisition. Commit binds the
  # UserId used to attribute acquisition operations. Owning or issuing Runtime
  # or an Executor never implies ContainerStore authority.
}

interface AuthPolicy @0xdbcaf24c23d226b9 {
  authorize @0 (verifyingKey :Data, execution :ExecutionIssuer,
                availableRuntime :ExecutionScope,
                applications :List(Export),
                availableContainerStore :Bool = false) -> (decision :Decision);
  # The policy selects named application capabilities for its session.
  # An absent list offers nothing. Grants stay inert until login commits.
  # availableRuntime is an ExecutionScope issuance and attenuation template.
  # Supply any per eligible backend and the permitted acquireWasm flag; never
  # serialize only lists. Keep the effective allowlists in the issuer. Omit
  # the template when Runtime issuance is withheld, including direct-only
  # registration. availableContainerStore independently offers ContainerStore
  # issuance through the same private issuer; Runtime and ContainerStore may
  # be granted separately. The policy decides which capabilities to request
  # and return in the authenticated session Membrane.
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
  # Neither the index nor configuration digest identifies the executable.
}

struct ContainerSource @0x9f1d2c3b4a5e6f70 {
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
  # Exact selected executable identity and explicit platform.
  reference @1 :Text;
  # Immutable pinned reference for the acquired top-level descriptor bytes.
  # Distribution provenance only; image.manifest remains the executable identity.
  downloadedBytes @2 :UInt64;
  reusedBytes @3 :UInt64;
}

interface ContainerStore @0xb2c3d4e5f6071829 {
  acquire @0 (source :ContainerSource, platform :Text)
    -> (acquisition :ContainerAcquisition);
  # Acquire and verify any supported image within the Host's configured
  # acquisition boundaries into its shared content-deduplicated OCI cache.
  # Registry tags resolve under the Host's trusted endpoint/default-registry
  # configuration; IPFS roots select the unique requested platform and retrieve
  # only its dependencies. Granular registry/repository restrictions are deferred.
  # Preserve exact compressed layer blobs. Reject malformed, altered or incomplete
  # layouts without publishing a selectable index entry. Acquisition operations
  # are attributed to the bound UserId.
  #
  # Acquisition is separate from preparation and execution. This capability
  # grants no execution, preparation, profile or Runtime authority. Existing
  # prepared execution stays available without ContainerStore possession.
}

struct Executable @0xf936f3348f3397c2 {
  union {
    bytecode  @0 :Data; # Nonempty Wasm component.
    cid       @1 :CID;  # Wasm raw block or UnixFS locator.
    unixfs    @2 :UnixFSPath;
    container @3 :ContainerImage;
  }
}

struct LoadOutcome @0xed54015cbcac7a9e {
  union {
    invalid @0 :Void;
    loaded :group {
      executableCid @1 :CID;  # Same identity as Executor.executableCid.
      sourceFile @2 :CID;     # Only Wasm cid and unixfs loads.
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
  # Containers use ContainerImage.manifest. No acquisition or readiness claim.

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
