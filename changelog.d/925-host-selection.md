- Add native CLI Host selection independent of login credentials: `--host`
  profiles under `~/.ww/hosts`, bare PeerIDs resolved through Kubo
  `routing/findpeer`, explicit multiaddrs with terminal `/p2p`, optional
  profile credential selection, profile file/directory safety checks, and
  two-user CLI qualification while preserving zero-config personal Host
  behavior
  ([#925](https://github.com/wetware/ww/issues/925),
  [#926](https://github.com/wetware/ww/issues/926),
  [#1151](https://github.com/wetware/ww/issues/1151)).
