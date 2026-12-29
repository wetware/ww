- Enable default-on stock LAN discovery: include `/boot/discovery.wasm` in the
  stock FHS, add `--discover <ADDR|off>` with precedence over `WW_DISCOVER` and
  default `228.8.8.8:8822`, preserve explicit opt-out across Host and PID0, and
  honor effective FHS composition including replacement and whiteout removal
  ([#1043](https://github.com/wetware/ww/issues/1043)).
