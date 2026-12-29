# Key Management

## Design decisions

### Ed25519 node keys

wetware uses **Ed25519** for node identity. The decision separates two
concerns that were previously conflated:

1. **Node identity (Ed25519)** — the `PeerId` derived from the Ed25519 public
   key identifies the node on the p2p network and is used for Terminal
   challenge-response and default IPNS publication. The canonical default IPNS
   name is the Base36 CIDv1 form of the same `PeerId`.

2. **Operator identity (secp256k1)** — the Stem contract owner key. This is
   the key that calls `setHead()` to update the Atom head/revision. This source
   revision is distinct from the Host's local deployment epoch. Nodes read
   authoritative state through HTTP polling and use `HeadUpdated` events through
   `AtomIndexer` for advisory preparation; they never transact.

**Why the split:** The original "one key, two roles" design gave every node
an EVM address it never used. Nodes don't transact on-chain. Only the cluster
operator does. Tying node identity to secp256k1 for a speculative future use
case (agentic wallets, on-chain metering) is premature. If nodes ever need
on-chain identity, the binding can be solved separately via a registry
contract, signed attestation, or ERC-4337 Account Abstraction with Ed25519
verification.

**Implementation:** PR #289 completed the migration. `k256`/`sha3` dropped from
the host binary; `ed25519-dalek` added. `ethereum_address()` removed. Terminal
challenge-response auth uses `try_into_ed25519()`. Guest auth
(`crates/guest/auth`) was already algorithm-agnostic and required no changes.

### Key storage

Keys are stored as **base58btc** (Bitcoin alphabet, ~44 characters for 32 bytes)
in a plain text file. Hex-encoded keys are not accepted. The default location
is `~/.ww/identity`.

Rationale:
- Denser than hex (44 vs 64 chars), no ambiguous characters (no 0/O/I/l).
- Native to the IPFS ecosystem (same alphabet as CIDv0 and libp2p Peer IDs).
- Key files belong on encrypted volumes or in a secrets manager at the
  infrastructure level, not wrapped in application-level encryption that just
  moves the password storage problem.
- The installed daemon reads `~/.ww/identity` through `--identity`. Its default
  image root is `~/.ww/fhs`, so the identity file does not enter the imported
  image DAG. An explicit image path can still expose any key inside that path.

`ww keygen --output` writes a mode-`0600` temporary file, syncs it, installs
it without replacing an existing path, and syncs the parent directory.
Durable raw IPNS records use a separate atomic replacement helper.
An interrupted write therefore does not truncate the canonical identity file.

### Default IPNS identity

`~/.ww/identity` intentionally serves two host-owned roles:

```text
Ed25519 private key
  ├─ libp2p host Peer ID
  └─ default IPNS signer and name
```

### Host profiles and login credentials

Native CLI Host selection is documented in [the CLI reference](cli.md#host-selection-and-profiles).
A profile at `~/.ww/hosts/<name>` maps a name to a trusted Host `peer_id`, with
optional explicit `address` hints and an optional `credential` key path.
Without `credential`, the login credential remains `~/.ww/identity`. Host
profiles and their `~/.ww`/`~/.ww/hosts` directories reject symlinks,
non-regular files, unexpected ownership, and group/world writes; credential
key files retain the existing `ww::keys::load` validation and must be created
or protected with `ww keygen`/permissions. The Host identity and login
credential selection are independent, while the default personal installation
continues to use one `~/.ww/identity` key for both.

Identity rotation changes both the Peer ID and the default IPNS name.
Installation and software updates never rewrite `~/.ww/etc/ns/ww`. Fresh
installation does not create that namespace. Publication requires an explicit
namespace configuration with the Host's own name and bootstrap target.
The running daemon signs records locally and sends only raw signed records to
Kubo HTTP Routing V1. Wetware no longer creates or uses a Kubo `"ww"` signing
key for default publication.

Signed publisher state lives at
`~/.ww/ipns/publish/<canonical-base36-name>.record`. Signed follower watermarks
live under `~/.ww/ipns/follow/`. Both directories remain outside
`~/.ww/fhs/`. Wetware assumes one running process per `~/.ww` state directory.
The local state is trusted against rollback; malicious filesystem rollback and
multiprocess coordination are out of scope.

### Identity resolution

`ww boot` resolves the node identity in this order (first match wins):

1. `--identity PATH` — explicit path to a key file
2. `$WW_IDENTITY` — environment variable pointing to a key file
3. `~/.ww/identity` — default path (when `HOME` is set)
4. Ephemeral — only when `--insecure-ephemeral` is set

Each time the host resolves the identity it logs the source at `INFO` level
so the active source is always visible in the log output.

The ephemeral fallback is for local development and testing. It changes the
node Peer ID and derived IPNS name on every restart. Use a persistent key for
any deployment that other nodes need to remember across restarts.

For daemon/service mode, pass identity through the same host flags/env:
`--identity PATH` or `WW_IDENTITY=PATH`.

## Usage

```sh
# Save to an absent file; an existing file is never replaced
ww keygen --output ~/.ww/identity

# Run with a persistent identity
ww boot --identity ~/.ww/identity ./images/my-app
```

On Unix, if the identity file has group or other permissions, correct the mode
in place and retry the original command. This preserves the Peer ID.

```sh
chmod 600 ~/.ww/identity
```

For a custom identity path, use that path in the `chmod` command.
