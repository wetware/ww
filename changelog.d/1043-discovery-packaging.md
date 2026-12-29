- Add inactive production discovery packaging and activation preparation:
  an opt-in `std/discovery/fhs-sources.json` manifest and `fhs-discovery`
  staging target for `/boot/discovery.wasm`, shared signed-inventory path
  constants and component validation, optional `--sources` producer
  validation, PID0 endpoint default and `off` opt-out resolution, broad-membrane
  confinement tests, and reproducible clean-target component construction
  checks. Stock FHS inclusion and activation are delivered in the subsequent
  stock discovery activation change ([#1043](https://github.com/wetware/ww/issues/1043)).
