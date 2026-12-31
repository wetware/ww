- Complete checked Glia module exports after `::` with public type names and
  non-opaque constructors, hide private types and opaque constructors, and
  report provider I/O failures as incomplete completion answers.
- Indent Glia shell continuation lines automatically, including after
  incomplete single-line input, with shared Cell and editor behavior. Advance
  the shell protocol to version 3 so mixed peers report incompatibility
  ([#1256](https://github.com/wetware/ww/issues/1256)).
