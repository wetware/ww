- Adopt stock libp2p SmartDial for discovery and ordinary dials, replace
  `CandidateSink` transport nominations with a bounded single-peer candidate
  list and fresh interface/type IDs, remove the custom interface-scoped TCP
  transport, and qualify restored Connect/stream-failure/relay+DCUtR
  regressions plus multi-Host silent UDP loss, immediate failure, identity
  mismatch, retirement/cancellation, fan-out, pending socket and handshake
  lifetime evidence; accept ordinary OS routing and stock pending-dial
  cancellation limits while withdrawing strict outbound interface confinement
  as an R3 requirement
  ([#1043](https://github.com/wetware/ww/issues/1043),
  [#1338](https://github.com/wetware/ww/issues/1338)).
