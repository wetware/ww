- Add consent-gated Kubo setup to the Python-free preview installer: reuse
  compatible local Kubo or an explicit `IPFS_API` endpoint without requiring a
  local CLI in API mode, offer Homebrew or supported pacman installation when
  Kubo is missing, offer initialization and daemon startup, require explicit
  confirmation or per-action environment authorization in unattended runs, and
  keep incompatible versions and unsupported environments on actionable manual
  instructions
  ([#1024](https://github.com/wetware/ww/issues/1024),
  [#933](https://github.com/wetware/ww/issues/933),
  [#1085](https://github.com/wetware/ww/issues/1085)).
