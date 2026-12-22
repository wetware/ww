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

    extras :List(Export)
  );
  # Having a Membrane reference is authorization. Every successful graft has
  # a non-empty peerId. A withheld capability is a null capability pointer.
  # Repeated graft calls expose only the authority held by this Membrane.
}

struct UserId @0xbb3b119b4827a34e {
  bytes @0 :Data;
  # Canonical 49-byte ww:user:v1 identity. The ID carries no authority.
}

interface ExecutionOffer @0xe6704a9fea0b147e {
  # Terminal supplies this capability for one authorization attempt.
  # Sealing ends issuance. Calls on pending grants fail immediately.
  # Only login commitment activates grants and binds the decision's UserId.
  # Aborting the attempt permanently invalidates all its grants.
  # Each fuel restriction intersects the corresponding operator ceiling.
  runtime @0 (
    lifetime :FuelLimit,
    perEpoch :FuelLimit
  ) -> (runtime :Runtime);

  executor @1 (
    wasm :Data,
    lifetime :FuelLimit,
    perEpoch :FuelLimit
  ) -> (executor :Executor);
  # The Host checks the supplied bytes against the execution ceiling.
  # The resulting Executor can launch only those bytes.
}

interface AuthPolicy @0xb1322fcb32c13bc1 {
  authorize @0 (verifyingKey :Data, execution :ExecutionOffer) -> (decision :Decision);
  # Terminal sends the 32-byte Ed25519 key from a verified challenge.
  # Only the trusted policy selected for this generation can bind a user.
  # A null execution pointer withholds issuance. Keep the offer private.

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

interface Runtime @0x87384748df10173c {
  # Existing grants retain the original interface ID and bytecode-only ABI.
  load @0 (wasm :Data) -> (executor :Executor);
  # Compile or retrieve cached code and return an Executor bound to the supplied WASM bytes.
}

struct CID {
  bytes @0 :Data;
  # One canonical binary CID, including version, codec and multihash.
  # Preserve the implicit version and codec of CIDv0.
}

struct UnixFSPath {
  root @0 :CID;
  path @1 :Text;
  # Nonempty relative UTF-8 path. Reject empty, "." and ".." components
  # and ASCII control bytes. Match names literally without normalization.
}

struct Executable {
  union {
    bytecode @0 :Data;
    cid      @1 :CID;
    # Raw block or UnixFS object. The codec determines how to read it.
    unixfs   @2 :UnixFSPath;
  }
}

struct LoadOutcome {
  union {
    invalid @0 :Void;
    # An absent or uninitialized result must fail closed.
    loaded :group {
      bytecodeCid @1 :CID;
      # CIDv1/raw/BLAKE3-256 of the exact bytes bound to the Executor.
      sourceFile @2 :CID;
      # Selected file or raw block CID. Absent for supplied bytecode.
    }
    missing @3 :Void;
    # A verified UnixFS directory lacks a requested path component.
    directory @4 :CID;
    # The selected object is a directory. No implicit entry point.
  }
}

interface RuntimeV2 @0xe7befcde172da491 {
  load @0 (executable :Executable) -> (executor :Executor, outcome :LoadOutcome);
  # One method grants all three input forms. Use only provisioned retrieval
  # facilities and enforce resource limits independently of method access.
  # Keep executor directly pipelineable. Set it exactly for loaded.
  # Reject the call on malformed input, denial, unavailable blocks,
  # verification failure, resource exhaustion or compilation failure.
}

struct FuelPolicy {
  union {
    scheduled @0 :Void;
    # Inherit both Executor ceilings. The Store still meters
    # guest work and enforces executor handoffs.

    oneshot @1 :OneshotFuel;
    # Finite lifetime and per-epoch compute allowances. Lifetime exhaustion
    # terminates execution. Epoch exhaustion suspends ongoing work.
  }
}

struct OneshotFuel {
  totalBudget @0 :UInt64;
  # Total cumulative guest-compute authority. 0 permits process preparation,
  # but installs no executable fuel and runs no guest code. Proc::run returns
  # explicit total-authority exhaustion before executable instantiation.

  maxPerEpoch @1 :UInt64;
  # Cumulative epoch allowance and upper bound for the fixed desired quantum.
  # Zero selects 10,000,000. Positive values are capped at 10,000,000.

  minPerEpoch @2 :UInt64;
  # Lower bound for the fixed desired quantum. Zero selects 10,000 before
  # capping the lower bound at the effective maxPerEpoch. Clamp 1,000,000
  # to this range once, before the first grant. Both balances cap every grant.
}

struct FuelLimit {
  union {
    inherit @0 :Void;
    restrictTo @1 :UInt64;
  }
}

struct CellInstanceId @0xcb57eaaca83bfe86 {
  bytes @0 :Data;
  # Exactly 32 opaque bytes. Copying an ID conveys no authority or ownership.
}

interface Executor {
  spawn @0 (
    args :List(Text),
    env :List(Text),
    membrane :Membrane,
    fuelPolicy :FuelPolicy,
    pipeStderr :Bool = false
  ) -> (process :Process, instanceId :CellInstanceId);
  # Older Executors omit instanceId. A successful current spawn always sets it.
  # Spawn one child with the supplied Membrane as its bootstrap capability.
  # Retain the returned owning Process capability for continued execution.
  # Set pipeStderr to route untrusted guest bytes to Process.stderr instead of
  # the Host metadata drain. In this mode spawn waits for executable instantiation
  # before returning Process. The caller must drain the bounded pipe concurrently.
  # There is no detach or daemon mode.

  bytecodeCid @1 () -> (cid :Text, supportsPipedStderr :Bool);
  # Return the canonical CIDv1/raw/BLAKE3-256 identity of this Executor's WASM bytecode.
  # This does not identify a deployment/image root, execution environment, or Process instance.
  # Check supportsPipedStderr before requesting pipeStderr on an unknown Executor.

  withLimits @2 (
    lifetime :FuelLimit,
    perEpoch :FuelLimit
  ) -> (executor :Executor);
  # Derive a repeatable Executor for the same bytecode. Each restriction
  # intersects the corresponding ceiling. An omitted limit inherits it.
  # Zero lifetime permits no execution. Zero perEpoch rejects derivation.
}

interface StreamListener {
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

interface HttpListener {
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
