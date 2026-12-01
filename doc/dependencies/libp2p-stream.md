# Cell-owned stream withdrawal

Wetware uses the workspace path dependency `vendor/libp2p-stream` for all
consumers of `libp2p-stream`. Each Wetware commit pins the complete dependency
source. To obtain its exact Git tree ID, run
`git rev-parse HEAD:vendor/libp2p-stream`. A clean checkout and the root
`Cargo.lock` suffice to select the patch.

## Provenance

The reviewed dependency revision is
`14f8c83a3af92c42c50c4d8c6714a66c0e0ea35e`, vendor tree
`49c1a1ff55e11a46448d29e5e21b9759d94acbc6`.

The source distribution is the crates.io package `libp2p-stream 0.5.0-alpha`,
archive SHA-256 `f601608210b097bfd4433de5fd262fdfddc89b70ebdb00fb7f2f10c2f5ffb677`.
The package's `.cargo_vcs_info.json` identifies upstream commit
`7171dce2f90c05ba7892d4ba926abb1881db27c7`, path `protocols/stream`.
The vendored directory includes the normalized package manifest, original
manifest, upstream tests and MIT license. The root lockfile supplies resolved
dependencies. [Upstream source](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/protocols/stream)

To inspect local source changes, verify the registry archive checksum, extract
the archive and compare its `src/` directory with `vendor/libp2p-stream/src/`.
The Wetware adapter in `crates/rpc/src/vat_dial.rs` opts Cell-owned VAT opens
into withdrawal. Ordinary callers use `Control::open_stream`. The Swarm remains
the locked registry dependency `libp2p-swarm 0.48.0`.

The patch replaces the outbound message queue with a removable FIFO. It uses
`linked-hash-map 0.5.6`, already present in the base lockfile. Preconnection
queues transfer to the selected handler by reference. The same FIFO serves
ordinary and withdrawable opens. A withdrawal group serializes its seal and each
request's registration with handler claim. Queue shutdown disposes unclaimed
requests. The Swarm retains any upgrade that the handler has already emitted.

## Maintenance

Keep the native withdrawal receipt, handler claim, and lost-channel error
classification under review together. A claimed upgrade belongs to the Swarm.
Handler destruction cannot certify that upgrade's termination. Wetware needs a
native result, plus local disposal and worker join, before releasing the charge.
Review the error provenance again on each dependency update.

Replace the path dependency when upstream supports equivalent request identity,
pre-claim removal, and terminal evidence. Qualify queue and shutdown races,
P3 kill and trap, sibling progress, process capacity, and ordinary admission
cost against the candidate revision. See the [outbound lifecycle](../outbound-rpc-lifecycle.md).
