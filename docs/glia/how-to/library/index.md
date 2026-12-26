# Check which library you used

If a name works in one session and fails in another, compare the inputs to the two checks.

1. Record the command path or shell session, selected profile and toolchain generation for each check.
2. Compare the library inventory identities. The same compiler executable can accompany different source inventories.
3. In the installed generation’s read-only source view, locate the module listed by the inventory and inspect the matching `.glia` declaration. Check whether the member is public and whether your profile supplies it in the prelude.
4. Repeat the check in a fresh session with the same profile and generation as the command. Keep the original session open until you have compared the results.

A file with the same name in your project does not replace an authenticated standard module. If the inventory is incomplete, repair the installation as a unit. See [module resolution](/docs/reference/api/#which-source-does-an-import-use).

The exact source-view command and inventory display depend on the packaging interface. This procedure names the information to compare.
