- Execute checked algebraic phrase plans in the persistent shell: publish
  type declarations, construct sealed persistent tuples and ADTs in private
  WasmGC storage, evaluate ordered patterns, projections and binders, booleans,
  composite module values with generation isolation, bounded exact recursive
  equality through the shared compiler worklist, and bounded display and
  diagnostic limits ([#871](https://github.com/wetware/ww/issues/871)).
- Raise the private storage helper record-arity limit to 8192 so wide tuples
  execute without a separate representation.
