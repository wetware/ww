- Add the shared read-only Glia module lookup over the effective FHS standard
  library directory: list validated module names through ordinary Cell
  directory enumeration and return checked public exports with existing
  resolver/checker diagnostics, without evaluation, initializer execution,
  session mutation or a second inventory ([#1256](https://github.com/wetware/ww/issues/1256),
  [#1121](https://github.com/wetware/ww/issues/1121)).
