# Capabilities and authority

## What does a name give you?

`IO::write_byte` names an operation. It doesn’t choose the file, terminal or pipe that receives the byte. The caller supplies the output stream when it starts the command.

A module import solves a different problem. It lets the compiler resolve a declaration. You can inspect the code of a downloader, import its pure planning functions and run those functions with no connection to a peer.

Even a peer’s name is only data. A reference to its service is what lets you make a call. Keeping these distinctions visible is one reason the same library code can be useful in a shell, a local test and a process running on somebody else’s machine.

## Which store can it use?

A capability is a reference that gives its holder permission to invoke the operations it exposes. An effect telling you a remote call is possible grants no access to either peer.

In this example A has the block and B doesn’t. A reader for B lets you learn that B has no copy. To ask A for the bytes, you need a reference to A. Neither reader lets you write. Try each case in the [capability exercise](/#grants).

## Who makes the next call?

A price tracker and an auction’s bid feed have never met. Your app can call both. When you give the tracker a reference to the feed, you’re making an introduction.

The next request goes from the tracker to the feed. Your app doesn’t have to poll the feed, forward the answer or stay in the middle of every later request. The tracker can use the operations exposed by the reference while it remains valid.

You still hold your copy. And the tracker has learned nothing about how to ask your wallet to sign a bid. That would take another introduction.

[Watch the introduction](/#authority). The new arrow is the important one. It shows a call the tracker can now make for itself.
