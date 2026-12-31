- Harden Apple silicon Native Cell asset packaging and distribution:
  control the guest build environment, verify the fixed newc member metadata,
  padding and embedded init, supervisor, adapter and store pins against
  `initramfs.json`, reject observer images before packaging, validate the
  private store directory and archive before boot, close inherited
  non-CLOEXEC launcher descriptors, and require exact Alpine and multi-ID Rust
  ownership, set-ID and hard-link evidence in qualification
  ([#1378](https://github.com/wetware/ww/issues/1378),
  [#1381](https://github.com/wetware/ww/issues/1381),
  [#1383](https://github.com/wetware/ww/issues/1383)).
