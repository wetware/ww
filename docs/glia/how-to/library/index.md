# Check which library you used

If a name works in one session and fails in another, compare the inputs to the two checks.

1. Record the effective FHS root and the CID of its `lib/glia/stdlib` directory for each check.
2. Inspect `lib/glia/stdlib/<Module>.glia` in that directory. Check the declaration of the member you use. Ordinary module declarations are private by default. For example, `Math::twice` requires `pub let twice` in `Math.glia`.
3. Repeat the check in a fresh session with the same effective FHS. The compiler and shell use the same library when they use the same effective FHS.

The Host `/version` endpoint reports `kernel_effective_root`. Using the local Kubo node, resolve the ordinary directory path, for example `ipfs dag resolve /ipfs/<kernel_effective_root>/lib/glia/stdlib`, to inspect its effective directory CID. That CID identifies the selected library and changes when an overlay replaces the directory.

An ordinary overlay at `lib/glia/stdlib` is intended to change the selected library. Remove the overlay and restart with the unmodified effective FHS to recover the original library. Present execution boundary: command lowering does not yet lower calls to linked source-module exports, and scalar shell evaluation does not yet admit qualified imported calls; both report existing unsupported or inconsistent diagnostics. Once those integration limits are removed, a compiled component carries the library code it uses and does not need the source library at runtime. Importing a module confers no authority. See [module resolution](/docs/reference/api/#which-source-does-an-import-use).
