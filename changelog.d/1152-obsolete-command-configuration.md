- Retire the obsolete command-configuration checks: `ww run`, `ww auth`, `ww stat`
  and `ww boot` no longer detect or reject `WW_EXECUTOR_FD`, the retired
  `WW_COMMAND_RECIPIENT`, `WW_COMMAND_IMAGE`, `WW_COMMAND_HOST` and
  `WW_COMMAND_IDENTITY` settings, the legacy `command-host`,
  `command-recipient` and `command-identity` files, or `welcome-grant.json`;
  existing files stay untouched and carry no authority
  ([#1152](https://github.com/wetware/ww/issues/1152)).