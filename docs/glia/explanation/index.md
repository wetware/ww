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

## Why keep the old version?

Imagine Jo goes offline while you’re deciding where to get B. You can draw up a second plan without Jo, compare it with the first and keep either one. There’s no need to undo a series of edits.

Persistent collections make this practical by sharing unchanged structure. A list with a new first item can reuse the previous list as its tail. Two versions of a map can share the parts untouched by an update. Keeping old versions alive also keeps the data they still refer to.

There’s a limit to what a snapshot tells you. Yesterday’s list of peers can tell you who advertised B yesterday. It can’t tell you who will answer today. And keeping a reference in a collection doesn’t freeze the service at the other end.

That’s why you can replay a plan against a local inventory and get the same answer, while sending the very same requests twice can give you two different outcomes.

[Compare three cache versions in Learn Glia.](/docs/tutorials/files/#keep-both-versions)
