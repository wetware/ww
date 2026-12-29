- Harden Composer whiteout regressions: mask the bundled discovery component
  through `ww image check` and restore it on withdrawal, reject a single
  manifest over 64 KiB, pin the canonical empty directory for deletion-only
  sequences, count whiteout layers against the source-operation allowance,
  and retain the receiver closure through GC after import
  ([#1178](https://github.com/wetware/ww/issues/1178)).