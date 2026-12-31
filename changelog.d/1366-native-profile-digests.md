- Remove mandatory `kernel_sha256` and `policy_sha256` digest pinning from native
  operator profiles; the effective FHS selects the trusted kernel and authorization
  policy, and operators requiring immutable versions pin FHS inputs
  ([#1366](https://github.com/wetware/ww/issues/1366)).
