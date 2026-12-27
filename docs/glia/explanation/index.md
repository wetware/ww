# Explanation

Explore how Glia checks a program, what stays local and how one process gets permission to call another.

## Reading a program

- [Types and effects](/docs/explanation/types-and-effects/) · How can Glia tell that a counter might print something just by looking at the function you pass it?
- [Locality and purity](/docs/explanation/locality/) · A validator passes every offline test. Could it still call a peer?

## Working with data

- [Immutable collections](/docs/explanation/versions/) · Why a downloader can explore a second plan while keeping the first one intact.
- [Bytes, text and streams](/docs/explanation/streams/) · What happens when the two bytes of a single letter arrive in different chunks?

## Sharing data across cells

- [Sharing data across cells](/docs/explanation/sharing/) · How can two cells share a collection without sharing memory?
- [When the sender exits](/docs/explanation/retention/) · Who keeps shared data available after the cell that created it exits?

## Talking to peers

- [Capabilities and authority](/docs/explanation/capabilities/) · How a price tracker learns to read bids without gaining access to your wallet.
- [Absence and failure](/docs/explanation/absence/) · A peer replies that a block is missing. Another stays silent. What can you conclude?

## From shell to system

- [Bindings and library versions](/docs/explanation/bindings/) · What keeps a definition working the same way when the library on disk changes?
- [Compilation and execution](/docs/explanation/execution/) · Why a teammate can build a program on your machine yet still need permission to run it.
