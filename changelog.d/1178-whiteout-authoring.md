- Add `ww image whiteout`: author one Composer whiteout descriptor with an
  optional payload, validate paths and payload directory reachability before
  storing, retain both DAGs recursively, and print the canonical descriptor
  CID for `ww boot`, `ww image check`, and `ww image materialize` overlays
  ([#1178](https://github.com/wetware/ww/issues/1178)).