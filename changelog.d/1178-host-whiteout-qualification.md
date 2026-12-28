- Qualify Composer whiteouts against a running Host: masking `/boot/auth.wasm`
  with a whole-root overlay disables user admission for the composed effective
  root without recovering authority from a lower layer, and withdrawing the
  overlay restores admission while the policy blocks stay retrievable by CID;
  masking `/boot/kernel.wasm` fails boot preparation without falling back to
  the installed kernel
  ([#1178](https://github.com/wetware/ww/issues/1178)).