# Effects and capabilities

Two peers expose the same operation for reading a block. Your downloader holds a read-only reference to peer A. Only peer B has the block.

## What can a call do?

A function’s result type tells you what kind of value it returns. Its inferred effects describe what may happen along the way. A lookup that can contact a peer has a different effect from a lookup that reads only a resident value.

That distinction survives an extra layer of code. If a helper calls a lookup supplied as an argument, the effects of that call contribute to the helper’s effects. Passing a function around does not by itself run it.

## Which store can it use?

A capability is a reference that gives its holder permission to invoke the operations it exposes. An effect telling you a remote call is possible grants no access to either peer.

The downloader can ask A and learn that the block is missing. To ask B it needs a reference that reaches B. Neither read-only reference lets it write. Try each case in the [capability exercise](/#grants).

## Can I borrow your compiler?

The same distinction applies to the [compiler-sharing demonstration](/#closing). A teammate can be given a reference to a compilation service that accepts source and returns a component. Running that component on the provider’s machine takes a separate grant.

In that scenario the provider sees the submitted source. The local browser exercises on this site never send your input to a remote compiler.
