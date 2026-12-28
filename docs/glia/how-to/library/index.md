# Check which library you used

If a name works in one session and fails in another, compare the inputs to the two checks.

1. Record the effective FHS root and the CID of its `lib/glia/stdlib` directory for each check.
2. Inspect `lib/glia/stdlib/<Module>.glia` in that directory. Check the declaration, its visibility and the exported member.
3. Repeat the check in a fresh session with the same effective FHS. The compiler and shell use the same library when they use the same effective FHS.

An ordinary overlay at `lib/glia/stdlib` is intended to change the selected library. Remove the overlay and restart with the unmodified effective FHS to recover the original library. A compiled component carries the library code it uses and does not need the source library at runtime. Importing a module confers no authority. See [module resolution](/docs/reference/api/#which-source-does-an-import-use).
