# Oracle -- Gas Price Feed

A gas-price guest with typed vat RPC and HTTP/WAGI execution modes.

## What it demonstrates

- default export of the `PriceOracle` capability with no CGI request or command arguments
- WAGI dispatch when the CGI environment contains `REQUEST_METHOD`
- outbound requests through the typed `network.http.dialer` field
- pure service-name routing-key derivation
- Announcer-only provider mode and Finder-only consumer mode
- cache and JSON response behavior

## Build

```sh
rustup toolchain install nightly-2026-08-30 --component rust-src
make oracle
```

The build produces `examples/oracle/bin/oracle.wasm`.

## Runtime composition status

The repository keeps the Rust guest and its direct unit and RPC tests. The Rust
PID0 installs only `/status`; no oracle route or DHT service composition is
currently shipped.

## Tests

```sh
cargo test --manifest-path examples/oracle/Cargo.toml
```

## Files

- `oracle.capnp`: PriceOracle schema
- `src/lib.rs`: guest implementation
- `Makefile`: WASM build and test targets
