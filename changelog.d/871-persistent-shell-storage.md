- Retain persistent shell values in a private statically composed WasmGC root
  table, with generation-checked handles, pre-start payload reservation and
  release after the last visible member or alias is displaced
  ([#871](https://github.com/wetware/ww/issues/871)).
