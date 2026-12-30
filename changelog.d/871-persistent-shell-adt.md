- Execute checked algebraic phrase plans in the persistent shell: publish
  type declarations, construct sealed persistent tuples and ADTs in private
  WasmGC storage, evaluate ordered patterns, projections and binders, booleans,
  composite module values with generation isolation, bounded exact recursive
  equality through the shared compiler worklist, and bounded display and
  diagnostic limits ([#871](https://github.com/wetware/ww/issues/871)).
- Raise the private storage helper record-arity limit to 8192 so wide tuples
  execute without a separate representation.
- Bound live persistent value graphs by a weighted retained-byte budget checked
  before helper allocation and refunded after final release; index pattern
  binders and cancel large matches between pattern steps; render checked
  function signatures in shell display.
- Distinguish retained-budget storage exhaustion from invalid bodies with
  module-origin diagnostics, rollback and retry tests, and per-member checked
  signatures for recursive group displays and aliases.
